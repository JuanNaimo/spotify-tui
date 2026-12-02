use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::tungstenite::Message;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemInfo {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub artist_uri: String,
    pub album: String,
    pub album_uri: String,
    pub duration_ms: u32,
    pub cover_url: String,
}

impl ItemInfo {
    fn parse(item: &Value) -> Option<Self> {
        if !item.is_object() {
            return None;
        }
        let dec = &item["decorations"];
        Some(Self {
            uri: item["uri"].as_str().unwrap_or("").to_string(),
            title: entity_name(item).unwrap_or_default(),
            artist: decoration(dec, "creators", "")
                .and_then(Value::as_array)
                .map(|cs| cs.iter().filter_map(entity_name).collect::<Vec<_>>().join(", "))
                .unwrap_or_default(),
            artist_uri: decoration(dec, "creators", "")
                .and_then(Value::as_array)
                .and_then(|cs| cs.iter().find_map(entity_uri))
                .unwrap_or_default(),
            album: decoration(dec, "parent", "entity").and_then(entity_name).unwrap_or_default(),
            album_uri: decoration(dec, "parent", "entity").and_then(entity_uri).unwrap_or_default(),
            duration_ms: decoration(dec, "playback", "duration_ms").and_then(Value::as_u64).unwrap_or(0) as u32,
            cover_url: decoration(dec, "visual_identity", "cover")
                .and_then(Value::as_array)
                .and_then(|covers| pick_cover(covers))
                .unwrap_or_default(),
        })
    }
}

fn pick_cover(covers: &[Value]) -> Option<String> {
    let url_of = |size: &str| {
        covers
            .iter()
            .find(|c| c["size"].as_str() == Some(size))
            .and_then(|c| c["url"].as_str())
    };
    url_of("default")
        .or_else(|| url_of("large"))
        .or_else(|| url_of("small"))
        .or_else(|| covers.first().and_then(|c| c["url"].as_str()))
        .map(str::to_string)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SoloistState {
    pub connected: bool,
    pub logged_in: bool,
    pub is_active: bool,
    pub status: String,
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub artist_uri: String,
    pub album: String,
    pub album_uri: String,
    pub cover_url: String,
    pub duration_ms: u32,
    pub shuffle: bool,
    pub repeat: String,
    pub upcoming: Vec<ItemInfo>,
    pub has_previous: Option<bool>,
    pub position_ms: f64,
    pub position_ts: u64,
    pub speed: f64,
    pub volume: Option<u32>,
    pub error: Option<String>,
}

impl SoloistState {
    pub fn position_now(&self) -> u32 {
        let mut pos = self.position_ms;
        if self.position_ts > 0 {
            pos += now_ms().saturating_sub(self.position_ts) as f64 * self.speed;
        }
        if self.duration_ms > 0 {
            pos = pos.min(self.duration_ms as f64);
        }
        pos.max(0.0) as u32
    }

    fn apply(&mut self, msg: &Value) -> bool {
        let mut need_state = false;
        match msg["type"].as_str().unwrap_or("") {
            "auth_state" => {
                let logged_in = msg["logged_in"].as_bool().unwrap_or(false);
                need_state = logged_in && !self.logged_in;
                self.logged_in = logged_in;
                if let Some(a) = msg["is_active"].as_bool() {
                    self.is_active = a;
                }
            }
            "playback_state" => {
                self.logged_in = true;
                if let Some(s) = msg["status"].as_str() {
                    self.status = s.to_string();
                }
                if let Some(a) = msg["is_active"].as_bool() {
                    self.is_active = a;
                }
                if let Some(v) = msg["volume"].as_u64() {
                    self.volume = Some(v.min(100) as u32);
                }
                self.apply_item(&msg["item"]);
                self.apply_position(&msg["position"]);
                self.apply_options(&msg["options"]);
            }
            "options_changed" => self.apply_options(&msg["options"]),
            "queue_changed" => {
                self.has_previous = msg["previous"].as_array().map(|items| {
                    items.iter().any(|e| {
                        let uri = e["item"]["uri"].as_str().unwrap_or("");
                        !uri.is_empty() && !uri.starts_with("spotify:meta:")
                    })
                });
                self.upcoming = msg["upcoming"]
                    .as_array()
                    .map(|items| items.iter().filter_map(|e| ItemInfo::parse(&e["item"])).collect())
                    .unwrap_or_default();
            }
            "track_changed" => self.apply_item(&msg["item"]),
            "playback_changed" => {
                if let Some(s) = msg["status"].as_str() {
                    self.status = s.to_string();
                }
            }
            "volume_changed" => {
                if let Some(v) = msg["volume"].as_u64() {
                    self.volume = Some(v.min(100) as u32);
                }
            }
            "device_changed" => {
                if let Some(a) = msg["is_active"].as_bool() {
                    self.is_active = a;
                }
            }
            "position_sync" => self.apply_position(&msg["position"]),
            "error" => {
                let m = msg["message"].as_str().unwrap_or("error desconocido");
                log::warn!("Soloist: {}", m);
                self.error = Some(format!("Soloist: {}", m));
            }
            _ => {}
        }
        need_state
    }

    fn apply_item(&mut self, item: &Value) {
        let Some(info) = ItemInfo::parse(item) else { return };
        self.uri = info.uri;
        self.title = info.title;
        self.artist = info.artist;
        self.artist_uri = info.artist_uri;
        self.album = info.album;
        self.album_uri = info.album_uri;
        self.duration_ms = info.duration_ms;
        self.cover_url = info.cover_url;
    }

    fn apply_options(&mut self, options: &Value) {
        if let Some(sh) = options["shuffle"].as_bool() {
            self.shuffle = sh;
        }
        if let Some(r) = options["repeat"].as_str() {
            self.repeat = r.to_string();
        }
    }

    fn apply_position(&mut self, pos: &Value) {
        if let Some(p) = pos["position_ms"].as_f64() {
            self.position_ms = p;
            self.position_ts = pos["timestamp_ms"].as_u64().unwrap_or_else(now_ms);
            self.speed = pos["speed"].as_f64().unwrap_or(0.0);
        }
    }
}

fn decoration<'a>(dec: &'a Value, group: &str, field: &str) -> Option<&'a Value> {
    let flat = if field.is_empty() { group.to_string() } else { format!("{}.{}", group, field) };
    if let Some(v) = dec.get(&flat) {
        return Some(v);
    }
    let g = dec.get(group)?;
    if field.is_empty() {
        Some(g)
    } else {
        g.get(field)
    }
}

fn entity_uri(c: &Value) -> Option<String> {
    c.get("entity")
        .and_then(|e| e.get("uri"))
        .or_else(|| c.get("uri"))
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
}

fn entity_name(c: &Value) -> Option<String> {
    if let Some(s) = c.as_str() {
        return Some(s.to_string());
    }
    if let Some(e) = c.get("entity") {
        if let Some(n) = entity_name(e) {
            return Some(n);
        }
    }
    c.get("name")
        .or_else(|| decoration(&c["decorations"], "identity", "name"))
        .or_else(|| decoration(c, "identity", "name"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn command(name: &str) -> Value {
    json!({ "type": "command", "command": name })
}

pub struct Soloist {
    child: Child,
    tx: UnboundedSender<Value>,
    state: Arc<Mutex<SoloistState>>,
    device_name: String,
}

impl Soloist {
    pub fn spawn(bin: &str, api_key: Option<&str>, device_name: &str, config_dir: &Path, initial_volume: u32) -> Result<Self> {
        let data_dir = config_dir.join("soloist");
        std::fs::create_dir_all(&data_dir)?;
        let port_file = data_dir.join("ws.port");
        let _ = std::fs::remove_file(&port_file);
        let log = std::fs::File::create(config_dir.join("soloist.log"))?;

        let mut cmd = Command::new(bin);
        cmd.arg("--device-name")
            .arg(device_name)
            .arg("--data-dir")
            .arg(&data_dir)
            .arg("--ws")
            .arg("127.0.0.1:0")
            .arg("--initial-volume")
            .arg(initial_volume.min(100).to_string())
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        if let Some(key) = api_key {
            cmd.arg("--api-key").arg(key);
        }
        let child = cmd.spawn().with_context(|| format!("no se pudo ejecutar Soloist ('{}')", bin))?;
        log::info!("Soloist iniciado (pid {})", child.id());

        let state = Arc::new(Mutex::new(SoloistState::default()));
        let (tx, rx) = unbounded_channel();
        let st = state.clone();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    st.lock().unwrap().error = Some(format!("Soloist: {}", e));
                    return;
                }
            };
            rt.block_on(run(port_file, rx, st));
        });

        Ok(Self { child, tx, state, device_name: device_name.to_string() })
    }

    pub fn state(&self) -> SoloistState {
        self.state.lock().unwrap().clone()
    }

    pub fn check_process(&mut self) {
        if let Ok(Some(status)) = self.child.try_wait() {
            let msg = match status.code() {
                Some(10) => "Soloist: el build venció, bajá uno nuevo".to_string(),
                Some(c) => format!("Soloist terminó con código {} (ver soloist.log)", c),
                None => "Soloist terminó (ver soloist.log)".to_string(),
            };
            let mut st = self.state.lock().unwrap();
            if st.error.as_deref() != Some(msg.as_str()) {
                log::error!("{}", msg);
                st.error = Some(msg);
                st.connected = false;
            }
        }
    }

    pub fn notice(&self) -> Option<String> {
        let st = self.state.lock().unwrap();
        if st.connected && !st.logged_in {
            return Some(self.pairing_hint());
        }
        if let Some(e) = &st.error {
            return Some(e.clone());
        }
        if !st.connected {
            return Some("Iniciando Soloist...".to_string());
        }
        None
    }

    pub fn pairing_hint(&self) -> String {
        format!("Soloist sin emparejar: elegí '{}' en Spotify Connect desde la app del celular", self.device_name)
    }

    pub fn ready(&self) -> Result<()> {
        let st = self.state.lock().unwrap();
        if !st.connected {
            anyhow::bail!("{}", st.error.clone().unwrap_or_else(|| "Soloist todavía está iniciando".to_string()));
        }
        if !st.logged_in {
            anyhow::bail!("{}", self.pairing_hint());
        }
        Ok(())
    }

    fn send(&self, msg: Value) {
        self.state.lock().unwrap().error = None;
        let _ = self.tx.send(msg);
    }

    pub fn play(&self, uri: Option<&str>) {
        let mut msg = command("play");
        if let Some(u) = uri {
            msg["uri"] = json!(u);
        }
        self.send(msg);
    }

    pub fn pause(&self) {
        self.send(command("pause"));
    }

    pub fn add_to_queue(&self, uri: &str) {
        let mut msg = command("add_to_queue");
        msg["uri"] = json!(uri);
        self.send(msg);
    }

    pub fn request_queue(&self) {
        let mut msg = command("get_queue");
        msg["limit"] = json!(0);
        self.send(msg);
    }

    pub fn skip_next(&self) {
        self.send(command("skip_next"));
    }

    pub fn skip_prev(&self) {
        self.send(command("skip_prev"));
    }

    pub fn set_shuffle(&self, enabled: bool) {
        let mut msg = command("set_shuffle");
        msg["enabled"] = json!(enabled);
        self.send(msg);
    }

    pub fn set_repeat(&self, mode: &str) {
        let mut ctx = command("set_repeat_context");
        ctx["enabled"] = json!(mode == "context");
        let mut track = command("set_repeat_track");
        track["enabled"] = json!(mode == "track");
        if mode == "track" {
            self.send(ctx);
            self.send(track);
        } else {
            self.send(track);
            self.send(ctx);
        }
    }

    pub fn seek(&self, position_ms: u32) {
        let mut msg = command("seek");
        msg["position_ms"] = json!(position_ms);
        self.send(msg);
    }

    pub fn set_volume(&self, pct: u32) {
        if self.ready().is_err() {
            return;
        }
        let mut msg = command("set_volume");
        msg["volume"] = json!(pct.min(100));
        self.send(msg);
        self.state.lock().unwrap().volume = Some(pct.min(100));
    }
}

impl Drop for Soloist {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(self.child.id().to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn wait_port(port_file: &Path) -> Option<u16> {
    let start = Instant::now();
    while start.elapsed() < STARTUP_TIMEOUT {
        if let Ok(s) = tokio::fs::read_to_string(port_file).await {
            if let Ok(p) = s.trim().parse::<u16>() {
                return Some(p);
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    None
}

async fn run(port_file: PathBuf, mut rx: UnboundedReceiver<Value>, state: Arc<Mutex<SoloistState>>) {
    let set_error = |msg: String| {
        log::error!("{}", msg);
        let mut st = state.lock().unwrap();
        st.connected = false;
        st.error = Some(msg);
    };

    let Some(port) = wait_port(&port_file).await else {
        set_error("Soloist no abrió el WebSocket (ver soloist.log)".to_string());
        return;
    };
    let url = format!("ws://127.0.0.1:{}", port);
    loop {
        let Some(ws) = connect(&url).await else {
            set_error(format!("no se pudo conectar a Soloist en {}", url));
            if !idle_until_retry(&mut rx, Duration::from_secs(2)).await {
                return;
            }
            continue;
        };
        log::info!("Soloist: conectado a {}", url);
        {
            let mut st = state.lock().unwrap();
            st.connected = true;
            st.error = None;
        }
        if !session(ws, &mut rx, &state).await {
            return;
        }
        state.lock().unwrap().logged_in = false;
        set_error("se cortó la conexión con Soloist, reconectando...".to_string());
        if !idle_until_retry(&mut rx, Duration::from_secs(1)).await {
            return;
        }
    }
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(url: &str) -> Option<Ws> {
    for _ in 0..10 {
        match tokio_tungstenite::connect_async(url).await {
            Ok((s, _)) => return Some(s),
            Err(e) => {
                log::debug!("Soloist: reintentando conexión a {}: {}", url, e);
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
    None
}

async fn idle_until_retry(rx: &mut UnboundedReceiver<Value>, wait: Duration) -> bool {
    let deadline = tokio::time::sleep(wait);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => return true,
            cmd = rx.recv() => {
                if cmd.is_none() {
                    return false;
                }
            }
        }
    }
}

async fn session(ws: Ws, rx: &mut UnboundedReceiver<Value>, state: &Arc<Mutex<SoloistState>>) -> bool {
    let (mut sink, mut stream) = ws.split();
    let _ = sink.send(Message::Text(command("get_auth_state").to_string().into())).await;
    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return false };
                log::debug!("Soloist <- {}", cmd);
                if sink.send(Message::Text(cmd.to_string().into())).await.is_err() {
                    return true;
                }
            }
            msg = stream.next() => match msg {
                Some(Ok(Message::Text(text))) => {
                    log::debug!("Soloist -> {}", text.as_str().chars().take(1500).collect::<String>());
                    let need_state = match serde_json::from_str::<Value>(text.as_str()) {
                        Ok(v) => state.lock().unwrap().apply(&v),
                        Err(e) => {
                            log::warn!("Soloist: mensaje inválido: {}", e);
                            false
                        }
                    };
                    if need_state {
                        let _ = sink.send(Message::Text(command("get_state").to_string().into())).await;
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return true,
                Some(Ok(_)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_playback_state_with_nested_decorations() {
        let mut st = SoloistState::default();
        let need = st.apply(&json!({
            "type": "auth_state", "logged_in": true, "is_active": false, "device_name": "x"
        }));
        assert!(need);
        st.apply(&json!({
            "type": "playback_state",
            "status": "playing",
            "volume": 70,
            "is_active": true,
            "item": {
                "uri": "spotify:track:abc",
                "entity_type": "track",
                "decorations": {
                    "identity": { "name": "Song" },
                    "creators": [{ "decorations": { "identity": { "name": "A" } } }, "B"],
                    "playback": { "duration_ms": 1000 }
                }
            },
            "position": { "position_ms": 500, "timestamp_ms": 1, "speed": 0.0 }
        }));
        assert_eq!(st.status, "playing");
        assert_eq!(st.uri, "spotify:track:abc");
        assert_eq!(st.title, "Song");
        assert_eq!(st.artist, "A, B");
        assert_eq!(st.duration_ms, 1000);
        assert_eq!(st.volume, Some(70));
        assert_eq!(st.cover_url, "");
        assert_eq!(st.position_now(), 500);
    }

    #[test]
    fn applies_flat_decoration_keys() {
        let mut st = SoloistState::default();
        st.apply(&json!({
            "type": "track_changed",
            "item": {
                "uri": "spotify:track:x",
                "decorations": {
                    "identity.name": "Flat",
                    "creators": [{ "identity.name": "C" }],
                    "playback.duration_ms": 2000
                }
            }
        }));
        assert_eq!(st.title, "Flat");
        assert_eq!(st.artist, "C");
        assert_eq!(st.duration_ms, 2000);
    }

    #[test]
    fn parses_cover_album_options_and_queue() {
        let mut st = SoloistState::default();
        st.apply(&json!({
            "type": "playback_state",
            "status": "paused",
            "item": {
                "uri": "spotify:track:t",
                "decorations": {
                    "identity": { "name": "T" },
                    "visual_identity": { "cover": [
                        { "url": "https://s", "size": "small" },
                        { "url": "https://d", "size": "default" }
                    ] },
                    "parent": { "entity": { "uri": "spotify:album:a", "decorations": { "identity": { "name": "Album" } } } }
                }
            },
            "options": { "shuffle": true, "repeat": "context" }
        }));
        assert_eq!(st.cover_url, "https://d");
        assert_eq!(st.album, "Album");
        assert!(st.shuffle);
        assert_eq!(st.repeat, "context");

        st.apply(&json!({
            "type": "queue_changed",
            "previous": [],
            "upcoming": [{ "uid": "1", "source": "context", "item": {
                "uri": "spotify:track:n", "decorations": { "identity": { "name": "Next" } }
            } }]
        }));
        assert_eq!(st.upcoming.len(), 1);
        assert_eq!(st.upcoming[0].title, "Next");
        assert_eq!(st.has_previous, Some(false));

        st.apply(&json!({
            "type": "queue_changed",
            "previous": [{ "uid": "p", "source": "context", "item": { "uri": "spotify:meta:node_rules_placeholder" } }],
            "upcoming": []
        }));
        assert_eq!(st.has_previous, Some(false));
        st.apply(&json!({
            "type": "queue_changed",
            "previous": [{ "uid": "p", "source": "context", "item": { "uri": "spotify:track:prev" } }],
            "upcoming": []
        }));
        assert_eq!(st.has_previous, Some(true));
    }

    #[test]
    fn parses_entity_wrapped_creators_and_parent() {
        let mut st = SoloistState::default();
        st.apply(&json!({
            "type": "track_changed",
            "item": {
                "uri": "spotify:track:t",
                "decorations": {
                    "identity": { "name": "T" },
                    "creators": [{ "entity": { "uri": "spotify:artist:a", "entity_type": "artist",
                        "decorations": { "identity": { "name": "Los del Fuego" } } } }],
                    "parent": { "entity": { "uri": "spotify:album:b", "entity_type": "album",
                        "decorations": { "identity": { "name": "Disco" } } } }
                }
            }
        }));
        assert_eq!(st.artist, "Los del Fuego");
        assert_eq!(st.artist_uri, "spotify:artist:a");
        assert_eq!(st.album, "Disco");
        assert_eq!(st.album_uri, "spotify:album:b");
    }

    #[test]
    fn position_advances_with_speed_and_clamps() {
        let st = SoloistState {
            duration_ms: 10_000,
            position_ms: 9_000.0,
            position_ts: now_ms() - 5_000,
            speed: 1.0,
            ..Default::default()
        };
        assert_eq!(st.position_now(), 10_000);
    }

    #[test]
    fn error_event_sets_error() {
        let mut st = SoloistState::default();
        st.apply(&json!({ "type": "error", "message": "command requires authentication" }));
        assert_eq!(st.error.as_deref(), Some("Soloist: command requires authentication"));
    }
}

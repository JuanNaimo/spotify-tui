use crate::config::Config;
use crate::soloist::Soloist;
use anyhow::Result;
use librespot::core::authentication::Credentials;
use librespot::core::cache::Cache;
use librespot::core::config::SessionConfig;
use librespot::core::session::Session;
use librespot::core::spotify_uri::SpotifyUri;

/// Estado actual del jugador
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlayerState {
    Stopped,
    Playing,
    Paused,
}

/// Metadata de la pista actual
#[derive(Debug, Clone, Default)]
pub struct TrackInfo {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: u32,
    pub album: String,
    pub cover_url: String,
    pub artist_uri: String,
    pub album_uri: String,
}

/// El jugador principal que maneja Soloist
pub struct PlayerManager {
    state: PlayerState,
    current_track: Option<TrackInfo>,
    /// Cola local: (uri, título, artista, duración)
    queue: Vec<TrackInfo>,
    queue_pos: usize,
    volume: u32,
    config: Config,
    /// Sesión de librespot (para pedir tokens de la Web API)
    session: Option<Session>,
    soloist: Option<Soloist>,
    expected_uri: Option<String>,
    seen_expected: bool,
    last_position: u32,
    queued_ahead: usize,
    backend_error: Option<String>,
    cache_dir: Option<std::path::PathBuf>,
    reconnect_rx: Option<std::sync::mpsc::Receiver<Result<Session>>>,
    next_session_check: std::time::Instant,
}

impl PlayerManager {
    /// Crear nuevo PlayerManager
    pub fn new(config: &Config) -> Result<Self> {
        Ok(Self {
            state: PlayerState::Stopped,
            current_track: None,
            queue: Vec::new(),
            queue_pos: 0,
            volume: config.initial_volume.min(100),
            config: config.clone(),
            session: None,
            soloist: None,
            expected_uri: None,
            seen_expected: false,
            last_position: 0,
            queued_ahead: 0,
            backend_error: None,
            cache_dir: None,
            reconnect_rx: None,
            next_session_check: std::time::Instant::now(),
        })
    }

    /// Iniciar sesión con credenciales
    pub fn login(&mut self, credentials: Credentials, cache_dir: &std::path::Path) -> Result<()> {
        // Mismo layout de cache que auth.rs para que vean los mismos tokens
        let cache = make_cache(cache_dir)?;
        self.cache_dir = Some(cache_dir.to_path_buf());

        let session_config = SessionConfig {
            // Mismo device_id que el anuncio de Spotify Connect (login.rs)
            device_id: crate::login::device_id(&self.config.device_name),
            ..SessionConfig::default()
        };
        let (session_tx, session_rx) = std::sync::mpsc::channel::<Result<Session>>();

        // Crear un hilo dedicado con su propio runtime que vive mientras el proceso
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = session_tx.send(Err(anyhow::anyhow!(format!("Failed to build runtime: {}", e))));
                    return;
                }
            };

            let result = rt.block_on(async move {
                let session = Session::new(session_config, Some(cache));
                // store_credentials=true para persistir tokens reusables (no la contraseña)
                session.connect(credentials, true).await?;
                Ok(session)
            });

            let ok = result.is_ok();
            let _ = session_tx.send(result);
            if !ok {
                return;
            }

            // Seguir corriendo el runtime: la sesión de librespot lanza sus tareas
            // (keepalive, mercury, búsquedas de la Web API) sobre este runtime y un
            // runtime current_thread solo avanza dentro de block_on.
            rt.block_on(std::future::pending::<()>());
        });

        // Esperar el resultado del hilo
        let session = session_rx.recv()??;
        self.session = Some(session);

        let bin = self.config.soloist_bin.clone().unwrap_or_else(|| "soloist".to_string());
        let key = self.config.soloist_api_key.as_deref().map(str::trim).filter(|k| !k.is_empty());
        match Soloist::spawn(&bin, key, &self.config.device_name, cache_dir, self.volume) {
            Ok(s) => self.soloist = Some(s),
            Err(e) => {
                log::error!("Soloist: {:#}", e);
                self.backend_error = Some(format!("Sin audio: {:#}", e));
            }
        }
        Ok(())
    }

    /// Sesión de librespot activa (clonable, comparte estado)
    pub fn session(&self) -> Option<Session> {
        self.session.clone()
    }

    /// Reemplazar la cola y reproducir la pista `pos`
    pub fn play_queue(&mut self, tracks: Vec<TrackInfo>, pos: usize) -> Result<()> {
        self.set_queue(tracks);
        self.play_from_queue(pos)
    }

    pub fn play_context(&mut self, uri: &str) -> Result<()> {
        let s = self.soloist()?;
        SpotifyUri::from_uri(uri).map_err(|e| anyhow::anyhow!("URI inválido: {}", e))?;
        s.ready()?;
        s.play(Some(uri));
        self.queue.clear();
        self.queue_pos = 0;
        self.expected_uri = None;
        self.seen_expected = false;
        self.state = PlayerState::Playing;
        Ok(())
    }

    fn uri_of(&self, info: &TrackInfo) -> Result<SpotifyUri> {
        SpotifyUri::from_uri(&info.uri).map_err(|e| anyhow::anyhow!("URI inválido: {}", e))
    }

    /// Reproducir una pista por URI, con metadata opcional conocida
    pub fn play_uri(&mut self, uri: &str, title: Option<String>, artist: Option<String>, duration_ms: u32) -> Result<()> {
        self.set_queue(vec![TrackInfo {
            uri: uri.to_string(),
            title: title.unwrap_or_default(),
            artist: artist.unwrap_or_default(),
            duration_ms,
            ..Default::default()
        }]);
        self.play_from_queue(0)
    }

    /// Poner cola local para next/prev
    pub fn set_queue(&mut self, tracks: Vec<TrackInfo>) {
        self.queue = tracks;
        self.queue_pos = 0;
        self.queued_ahead = 0;
    }

    fn play_from_queue(&mut self, pos: usize) -> Result<()> {
        let info = self.queue.get(pos).cloned().ok_or_else(|| anyhow::anyhow!("Fin de la cola"))?;
        self.uri_of(&info)?;
        let soloist = self.soloist()?;
        soloist.ready()?;
        soloist.play(Some(&info.uri));
        if pos == self.queue_pos + 1 {
            self.queued_ahead = self.queued_ahead.saturating_sub(1);
        } else if pos != self.queue_pos {
            self.queued_ahead = 0;
        }
        self.expected_uri = Some(info.uri.clone());
        self.seen_expected = false;
        self.last_position = 0;
        self.queue_pos = pos;
        self.state = PlayerState::Playing;
        self.current_track = Some(info);
        Ok(())
    }

    /// Reproducir/Reanudar
    pub fn play(&mut self) -> Result<()> {
        let s = self.soloist()?;
        s.ready()?;
        s.play(None);
        self.state = PlayerState::Playing;
        Ok(())
    }

    /// Pausar
    pub fn pause(&mut self) -> Result<()> {
        let s = self.soloist()?;
        s.ready()?;
        s.pause();
        self.state = PlayerState::Paused;
        Ok(())
    }

    /// Pausa/Reanuda (toggle)
    pub fn toggle_playback(&mut self) -> Result<()> {
        match self.state {
            PlayerState::Playing => self.pause()?,
            _ => self.play()?,
        }
        Ok(())
    }

    /// Pista siguiente
    pub fn next(&mut self) -> Result<()> {
        if self.expected_uri.is_none() || self.queue_pos + 1 >= self.queue.len() {
            let s = self.soloist()?;
            s.ready()?;
            s.skip_next();
            return Ok(());
        }
        self.play_from_queue(self.queue_pos + 1)
    }

    /// Pista anterior
    pub fn prev(&mut self) -> Result<Option<String>> {
        const FIRST: &str = "Es el primer tema de la lista: no hay anterior";
        let s = self.soloist()?;
        s.ready()?;
        if self.position() > 3000 {
            s.seek(0);
            return Ok(Some("Desde el principio · p de nuevo para el anterior".to_string()));
        }
        if !self.local_queue_active() {
            if s.state().has_previous == Some(false) {
                s.seek(0);
                return Ok(Some(FIRST.to_string()));
            }
            s.skip_prev();
            return Ok(None);
        }
        if self.queue_pos > 0 {
            self.play_from_queue(self.queue_pos - 1)?;
            Ok(None)
        } else {
            s.seek(0);
            Ok(Some(FIRST.to_string()))
        }
    }

    /// Volumen en escala 0-100
    pub fn set_volume_pct(&mut self, pct: u32) -> Result<()> {
        let pct = pct.min(100);
        let s = self.soloist()?;
        s.ready()?;
        s.set_volume(pct);
        self.volume = pct;
        Ok(())
    }

    /// Buscar (seek) en la pista (ms)
    pub fn seek(&mut self, position_ms: u32) -> Result<()> {
        let s = self.soloist()?;
        s.ready()?;
        s.seek(position_ms);
        Ok(())
    }

    /// Procesar eventos pendientes del player (llamar en el loop de la TUI)
    pub fn poll_events(&mut self) {
        self.check_session();
        self.poll_soloist();
    }

    fn poll_soloist(&mut self) {
        let Some(soloist) = self.soloist.as_mut() else { return };
        soloist.check_process();
        let st = soloist.state();

        self.state = match st.status.as_str() {
            "playing" | "buffering" => PlayerState::Playing,
            "paused" => PlayerState::Paused,
            "idle" => PlayerState::Stopped,
            _ => self.state,
        };
        if let Some(v) = st.volume {
            self.volume = v.min(100);
        }
        let stale = self.expected_uri.as_deref().is_some_and(|e| !self.seen_expected && st.uri != e);
        if !st.uri.is_empty() && !stale {
            let track = self.current_track.get_or_insert_with(TrackInfo::default);
            if track.uri != st.uri || !st.title.is_empty() {
                track.uri = st.uri.clone();
                track.title = st.title.clone();
                track.artist = st.artist.clone();
                track.album = st.album.clone();
                track.artist_uri = st.artist_uri.clone();
                track.album_uri = st.album_uri.clone();
                track.cover_url = st.cover_url.clone();
                track.duration_ms = st.duration_ms;
            }
        }

        let Some(expected) = self.expected_uri.clone() else { return };
        if st.uri == expected && st.status != "idle" {
            let pos = st.position_now();
            if self.seen_expected && finished_in_place(&st.status, pos, self.last_position, self.current_duration_hint()) {
                self.seen_expected = false;
                if self.queue_pos + 1 < self.queue.len() {
                    let _ = self.play_from_queue(self.queue_pos + 1);
                } else {
                    self.expected_uri = None;
                }
                return;
            }
            self.seen_expected = true;
            self.last_position = pos;
            if st.duration_ms > 0 {
                if let Some(t) = self.queue.get_mut(self.queue_pos) {
                    t.duration_ms = st.duration_ms;
                }
            }
        } else if self.seen_expected && (st.uri != expected || st.status == "idle") {
            self.seen_expected = false;
            let ended = st.status == "idle" || self.last_position + 5000 >= self.current_duration_hint();
            if ended && self.queue_pos + 1 < self.queue.len() {
                let _ = self.play_from_queue(self.queue_pos + 1);
            } else {
                self.expected_uri = None;
            }
        }
    }

    fn check_session(&mut self) {
        if let Some(rx) = &self.reconnect_rx {
            match rx.try_recv() {
                Ok(Ok(session)) => {
                    log::info!("sesión de Spotify reconectada");
                    self.session = Some(session);
                    self.reconnect_rx = None;
                }
                Ok(Err(e)) => {
                    log::warn!("no se pudo reconectar la sesión: {}", e);
                    self.reconnect_rx = None;
                    self.next_session_check = std::time::Instant::now() + std::time::Duration::from_secs(30);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.reconnect_rx = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            return;
        }
        let now = std::time::Instant::now();
        if now < self.next_session_check {
            return;
        }
        self.next_session_check = now + std::time::Duration::from_secs(5);
        if !self.session.as_ref().is_some_and(|s| s.is_invalid()) {
            return;
        }
        let Some(dir) = self.cache_dir.clone() else { return };
        let Some(credentials) = make_cache(&dir).ok().and_then(|c| c.credentials()) else {
            log::warn!("sesión inválida y sin credenciales guardadas para reconectar");
            return;
        };
        log::warn!("la sesión de Spotify se cayó, reconectando...");
        let session_config = SessionConfig {
            device_id: crate::login::device_id(&self.config.device_name),
            ..SessionConfig::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Err(e.into()));
                    return;
                }
            };
            let result = rt.block_on(async move {
                let cache = make_cache(&dir)?;
                let session = Session::new(session_config, Some(cache));
                session.connect(credentials, true).await?;
                Ok(session)
            });
            let ok = result.is_ok();
            let _ = tx.send(result);
            if ok {
                rt.block_on(std::future::pending::<()>());
            }
        });
        self.reconnect_rx = Some(rx);
    }

    fn current_duration_hint(&self) -> u32 {
        self.queue.get(self.queue_pos).map(|t| t.duration_ms).filter(|d| *d > 0).unwrap_or(u32::MAX - 10_000)
    }

    pub fn uses_soloist(&self) -> bool {
        self.soloist.is_some()
    }

    pub fn shuffle(&self) -> bool {
        self.soloist.as_ref().map(|s| s.state().shuffle).unwrap_or(false)
    }

    pub fn repeat(&self) -> String {
        self.soloist
            .as_ref()
            .map(|s| s.state().repeat)
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "off".to_string())
    }

    pub fn toggle_shuffle(&mut self) -> Result<()> {
        let s = self.soloist()?;
        s.ready()?;
        s.set_shuffle(!s.state().shuffle);
        Ok(())
    }

    pub fn cycle_repeat(&mut self) -> Result<()> {
        let next = match self.repeat().as_str() {
            "off" => "context",
            "context" => "track",
            _ => "off",
        };
        let s = self.soloist()?;
        s.ready()?;
        s.set_repeat(next);
        Ok(())
    }

    pub fn upcoming(&self, limit: usize) -> Vec<TrackInfo> {
        if self.local_queue_active() {
            return self.queue.iter().skip(self.queue_pos + 1).take(limit).cloned().collect();
        }
        self.soloist
            .as_ref()
            .map(|s| {
                s.state()
                    .upcoming
                    .into_iter()
                    .take(limit)
                    .map(|i| TrackInfo {
                        uri: i.uri,
                        title: i.title,
                        artist: i.artist,
                        duration_ms: i.duration_ms,
                        album: i.album,
                        cover_url: i.cover_url,
                        artist_uri: i.artist_uri,
                        album_uri: i.album_uri,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn debug_set_local_queue(&mut self, tracks: Vec<TrackInfo>, pos: usize) {
        self.expected_uri = tracks.get(pos).map(|t| t.uri.clone());
        self.queue = tracks;
        self.queue_pos = pos;
        self.queued_ahead = 0;
    }

    fn local_queue_active(&self) -> bool {
        self.expected_uri.is_some() && !self.queue.is_empty()
    }

    pub fn add_to_queue(&mut self, track: TrackInfo) -> Result<()> {
        if self.local_queue_active() {
            let at = (self.queue_pos + 1 + self.queued_ahead).min(self.queue.len());
            self.queue.insert(at, track);
            self.queued_ahead += 1;
            return Ok(());
        }
        let s = self.soloist()?;
        if !track.uri.starts_with("spotify:track:") {
            anyhow::bail!("solo se pueden encolar temas");
        }
        s.ready()?;
        s.add_to_queue(&track.uri);
        Ok(())
    }

    pub fn request_queue(&self) {
        if let Some(s) = &self.soloist {
            if s.ready().is_ok() {
                s.request_queue();
            }
        }
    }

    pub fn queue_view(&self) -> Vec<TrackInfo> {
        self.upcoming(usize::MAX)
    }

    pub fn jump_to_queue(&mut self, index: usize) -> Result<()> {
        if self.local_queue_active() {
            return self.play_from_queue(self.queue_pos + 1 + index);
        }
        let s = self.soloist()?;
        s.ready()?;
        for _ in 0..=index {
            s.skip_next();
        }
        Ok(())
    }

    pub fn backend_notice(&self) -> Option<String> {
        if let Some(e) = &self.backend_error {
            return Some(e.clone());
        }
        self.soloist.as_ref().and_then(|s| s.notice())
    }

    fn soloist(&self) -> Result<&Soloist> {
        self.soloist.as_ref().ok_or_else(|| match &self.backend_error {
            Some(e) => anyhow::anyhow!("{}", e),
            None => anyhow::anyhow!("Soloist no está corriendo"),
        })
    }

    /// Obtener estado actual
    pub fn state(&self) -> PlayerState {
        self.state
    }

    /// Obtener volumen actual (0-100)
    pub fn volume_pct(&self) -> u32 {
        self.volume
    }

    /// Posición actual en ms: estimada a partir de eventos recibidos
    pub fn position(&self) -> u32 {
        self.soloist.as_ref().map(|s| s.state().position_now()).unwrap_or(0)
    }

    /// Obtener información de la pista actual
    pub fn current_track(&self) -> Option<&TrackInfo> {
        self.current_track.as_ref()
    }
}

fn make_cache(dir: &std::path::Path) -> Result<Cache> {
    Ok(Cache::new(Some(dir.join("cache")), Some(dir.join("credentials")), None, None)?)
}

fn finished_in_place(status: &str, pos: u32, last_position: u32, duration: u32) -> bool {
    status == "paused" && pos < 1000 && last_position.saturating_add(5000) >= duration
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_player_manager_creation() {
        let config = crate::config::Config::default();
        assert!(PlayerManager::new(&config).is_ok());
    }

    #[test]
    fn test_player_state_default() {
        let config = crate::config::Config::default();
        let player = PlayerManager::new(&config).unwrap();
        assert_eq!(player.state(), PlayerState::Stopped);
    }

    #[test]
    fn backend_error_is_reported_instead_of_generic_message() {
        let config = crate::config::Config::default();
        let mut player = PlayerManager::new(&config).unwrap();
        player.backend_error = Some("Sin audio: no se pudo ejecutar Soloist ('soloist')".to_string());
        assert_eq!(player.backend_notice().as_deref(), Some("Sin audio: no se pudo ejecutar Soloist ('soloist')"));
        let err = player.play().unwrap_err().to_string();
        assert!(err.starts_with("Sin audio"), "{}", err);
    }

    #[test]
    fn detects_track_that_ended_in_place() {
        assert!(finished_in_place("paused", 0, 232_106, 234_000));
        assert!(!finished_in_place("paused", 120_000, 120_000, 234_000));
        assert!(!finished_in_place("paused", 0, 100_000, 234_000));
        assert!(!finished_in_place("playing", 0, 232_106, 234_000));
    }

    #[test]
    fn new_queue_forgets_previously_enqueued_offset() {
        let config = crate::config::Config::default();
        let mut player = PlayerManager::new(&config).unwrap();
        let t = |n: &str| TrackInfo { uri: format!("spotify:track:{}", n), title: n.into(), ..Default::default() };
        player.debug_set_local_queue(vec![t("a"), t("b")], 0);
        player.add_to_queue(t("x")).unwrap();
        player.add_to_queue(t("y")).unwrap();
        assert_eq!(player.queued_ahead, 2);
        player.set_queue(vec![t("c"), t("d"), t("e")]);
        player.expected_uri = Some("spotify:track:c".into());
        player.add_to_queue(t("z")).unwrap();
        let titles: Vec<String> = player.queue_view().into_iter().map(|t| t.title).collect();
        assert_eq!(titles, vec!["z", "d", "e"]);
    }

    #[test]
    fn test_volume_bounds() {
        let config = crate::config::Config::default();
        let mut player = PlayerManager::new(&config).unwrap();

        assert_eq!(player.volume_pct(), 50);
        assert!(player.set_volume_pct(0).is_err());
        assert_eq!(player.volume_pct(), 50);

        let loud = crate::config::Config { initial_volume: 150, ..Default::default() };
        assert_eq!(PlayerManager::new(&loud).unwrap().volume_pct(), 100);
    }
}

use crate::config::Config;
use crate::player::PlayerManager;
use crate::api::{AlbumHit, ArtistHit, ArtistPage, ArtistResult, SearchResult, SearchResults, ShowHit, SpotifyClient, TrackHit};
use anyhow::Result;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use crate::login::{self, OAuthRequest};
use librespot::core::authentication::Credentials;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use ratatui::prelude::{Constraint, Layout, Modifier, Style, Terminal, backend::CrosstermBackend, Rect};
use ratatui::widgets::{Block, Borders, Paragraph, Tabs, Gauge, List, ListItem, ListState};
use ratatui::Frame;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use crate::pixelart::{self, PixelArt, PixelArtWidget};
use crate::gamepad::{self, PadEvent};
use crate::lyrics::{self, LyricsResult};
use crate::library::{self, PlaylistSummary, PlaylistsResult, RadioResult, TrackList, TrackListResult};
use std::collections::HashMap;

/// Guard para modo raw que restaura la terminal en caídas
pub struct RawModeGuard {
    terminal_restored: bool,
}

impl RawModeGuard {
    pub fn new() -> Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)?;
        Ok(RawModeGuard { terminal_restored: false })
    }

    pub fn disable(&mut self) -> Result<()> {
        if !self.terminal_restored {
            execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture)?;
            terminal::disable_raw_mode()?;
            self.terminal_restored = true;
        }
        Ok(())
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if !self.terminal_restored {
            let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
            let _ = terminal::disable_raw_mode();
        }
    }
}

/// Modo de la TUI: Login o Main
#[derive(Debug, Clone, PartialEq, Copy)]
pub enum TuiMode {
    Login,
    Main,
}

/// Estado de la UI
#[derive(Debug, Clone, PartialEq, Eq, Hash, Copy)]
pub enum Tab {
    Search,
    Playlists,
    Liked,
    Queue,
    NowPlaying,
}

/// Elemento de lista para UI
#[derive(Debug, Clone)]
pub struct ListItemData {
    pub id: String,
    pub title: String,
    pub subtitle: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Header(String),
    Track(TrackHit),
    Album(AlbumHit),
    Artist(ArtistHit),
    Playlist(PlaylistSummary),
    Show(ShowHit),
    QueueItem { index: usize, track: TrackHit },
    PlayContext { uri: String, label: String },
}

#[derive(Debug, Clone, Default)]
struct View {
    entries: Vec<Entry>,
    title: String,
    back: Vec<(Vec<Entry>, usize, String)>,
    cursor: usize,
}

impl Entry {
    fn selectable(&self) -> bool {
        !matches!(self, Entry::Header(_))
    }
}

const MAX_ARTISTS: usize = 3;
const STATUS_TTL: Duration = Duration::from_secs(6);
const PAD_REPEAT_DELAY: Duration = Duration::from_millis(350);
const PAD_REPEAT: Duration = Duration::from_millis(110);
const MAX_ALBUMS: usize = 5;
const MAX_SHOWS: usize = 3;
const MAX_EPISODES: usize = 5;

fn search_entries(r: SearchResults) -> Vec<Entry> {
    let mut out = Vec::new();
    if !r.artists.is_empty() {
        out.push(Entry::Header("Artistas".into()));
        out.extend(r.artists.into_iter().take(MAX_ARTISTS).map(Entry::Artist));
    }
    if !r.albums.is_empty() {
        out.push(Entry::Header("Álbumes".into()));
        out.extend(r.albums.into_iter().take(MAX_ALBUMS).map(Entry::Album));
    }
    if !r.tracks.is_empty() {
        out.push(Entry::Header("Temas".into()));
        out.extend(r.tracks.into_iter().map(Entry::Track));
    }
    if !r.shows.is_empty() {
        out.push(Entry::Header("Podcasts".into()));
        out.extend(r.shows.into_iter().take(MAX_SHOWS).map(Entry::Show));
    }
    if !r.episodes.is_empty() {
        out.push(Entry::Header("Episodios".into()));
        out.extend(r.episodes.into_iter().take(MAX_EPISODES).map(Entry::Track));
    }
    out
}

fn track_hit(t: &crate::player::TrackInfo) -> TrackHit {
    TrackHit { uri: t.uri.clone(), name: t.title.clone(), artists: t.artist.clone(), duration_ms: t.duration_ms }
}

fn queue_entries(tracks: &[crate::player::TrackInfo]) -> Vec<Entry> {
    tracks.iter().enumerate().map(|(index, t)| Entry::QueueItem { index, track: track_hit(t) }).collect()
}

fn artist_entries(page: ArtistPage) -> Vec<Entry> {
    let mut out = vec![Entry::PlayContext {
        uri: page.artist.uri.clone(),
        label: format!("Reproducir {}", page.artist.name),
    }];
    if !page.top_tracks.is_empty() {
        out.push(Entry::Header("Populares".into()));
        out.extend(page.top_tracks.into_iter().map(Entry::Track));
    }
    if !page.albums.is_empty() {
        out.push(Entry::Header("Álbumes y singles".into()));
        out.extend(page.albums.into_iter().map(Entry::Album));
    }
    out
}

fn playlist_entries(list: Vec<PlaylistSummary>) -> Vec<Entry> {
    list.into_iter().map(Entry::Playlist).collect()
}

fn tracklist_entries(list: TrackList) -> Vec<Entry> {
    let mut out = vec![Entry::PlayContext { uri: list.uri, label: format!("Reproducir {}", list.name) }];
    if !list.tracks.is_empty() {
        out.push(Entry::Header(format!("Temas ({})", list.tracks.len())));
        out.extend(list.tracks.into_iter().map(Entry::Track));
    }
    out
}

fn v_first_selectable(entries: &[Entry]) -> usize {
    entries.iter().position(Entry::selectable).unwrap_or(0)
}

fn fmt_duration(ms: u32) -> String {
    format!("{}:{:02}", ms / 60_000, (ms / 1000) % 60)
}

/// La estructura principal de la UI
pub struct Tui {
    config: Config,
    player: Option<PlayerManager>,
    api: SpotifyClient,
    current_tab: Tab,
    items: Vec<ListItemData>,
    cursor: usize,
    search_input: String,
    show_help: bool,
    last_resize: Option<Instant>,
    /// Flag para modo de búsqueda (ingreso de texto vs comando)
    searching: bool,
    /// Mensaje de estado para mostrar en el footer
    status: Option<String>,
    /// Channel for receiving login results
    login_rx: Option<std::sync::mpsc::Receiver<std::result::Result<PlayerManager, anyhow::Error>>>,
    /// Modo actual de la TUI
    mode: TuiMode,
    /// Directorio de configuración (para login en thread)
    config_dir: PathBuf,
    /// Credenciales que llegan de Spotify Connect o de OAuth
    creds_rx: Option<mpsc::Receiver<std::result::Result<Credentials, String>>>,
    creds_tx: Option<mpsc::Sender<std::result::Result<Credentials, String>>>,
    /// Corta los hilos de login (discovery / servidor OAuth)
    login_cancel: Arc<AtomicBool>,
    /// URL de OAuth en curso (se muestra por si no se abre el navegador)
    oauth_url: Option<String>,
    /// Whether login is in progress
    login_in_progress: bool,
    /// Búsqueda en curso (resultado de la Web API)
    search_rx: Option<mpsc::Receiver<SearchResult>>,
    entries: Vec<Entry>,
    entries_title: String,
    entries_back: Vec<(Vec<Entry>, usize, String)>,
    artist_rx: Option<mpsc::Receiver<ArtistResult>>,
    parked: HashMap<Tab, View>,
    playlists_rx: Option<mpsc::Receiver<PlaylistsResult>>,
    tracklist_rx: Option<(Tab, mpsc::Receiver<TrackListResult>)>,
    radio_rx: Option<mpsc::Receiver<RadioResult>>,
    status_seen: Option<String>,
    status_since: Instant,
    /// Teclado en pantalla (muOS, sin teclado físico)
    osk: bool,
    osk_row: usize,
    osk_col: usize,
    cover: Option<PixelArt>,
    show_lyrics: bool,
    lyrics: Option<LyricsResult>,
    lyrics_uri: String,
    lyrics_rx: Option<mpsc::Receiver<(String, LyricsResult)>>,
    lyrics_scroll: usize,
    cover_url: String,
    cover_failed: bool,
    config_error: Option<String>,
    cover_rx: Option<mpsc::Receiver<(String, std::result::Result<image::DynamicImage, String>)>>,
    liked_rx: Option<mpsc::Receiver<TrackListResult>>,
    pending_credentials: Option<Credentials>,
    ascii: bool,
    pad_rx: Option<mpsc::Receiver<PadEvent>>,
    pad_held: Option<(KeyCode, Instant)>,
}

pub static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Filas de letras del teclado en pantalla; debajo va la fila de acciones
const OSK_ROWS: [&str; 4] = ["abcdefghij", "klmnopqrst", "uvwxyzñ012", "3456789.-'"];
const OSK_ACTIONS: [(OskKey, &str); 4] = [
    (OskKey::Space, "Espacio"),
    (OskKey::Backspace, "Borrar"),
    (OskKey::Search, "Buscar"),
    (OskKey::Close, "Salir"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum OskKey {
    Char(char),
    Space,
    Backspace,
    Search,
    Close,
}

fn osk_row_len(row: usize) -> usize {
    OSK_ROWS.get(row).map(|r| r.chars().count()).unwrap_or(OSK_ACTIONS.len())
}

fn osk_key_at(row: usize, col: usize) -> OskKey {
    match OSK_ROWS.get(row) {
        Some(r) => OskKey::Char(r.chars().nth(col).unwrap_or(' ')),
        None => OSK_ACTIONS[col.min(OSK_ACTIONS.len() - 1)].0,
    }
}

/// Teclado en pantalla: SPOTY_OSK=1/0 lo fuerza; si no, se activa solo en muOS
fn ascii_enabled() -> bool {
    match std::env::var("SPOTY_ASCII") {
        Ok(v) => matches!(v.trim(), "1" | "true" | "yes"),
        Err(_) => std::path::Path::new("/opt/muos").exists(),
    }
}

fn ascii_char(c: char) -> char {
    match c {
        ' '..='~' => c,
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
        'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' => 'A',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'É' | 'È' | 'Ê' | 'Ë' => 'E',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'Í' | 'Ì' | 'Î' | 'Ï' => 'I',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' => 'o',
        'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' => 'O',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'Ú' | 'Ù' | 'Û' | 'Ü' => 'U',
        'ñ' => 'n',
        'Ñ' => 'N',
        'ç' => 'c',
        'Ç' => 'C',
        'ý' | 'ÿ' => 'y',
        '¿' => '?',
        '¡' => '!',
        '·' | '•' => '.',
        '«' => '<',
        '»' => '>',
        '\u{a0}' => ' ',
        '─' | '━' | '═' | '╌' | '┄' | '—' | '–' | '‐' | '−' => '-',
        '│' | '┃' | '║' | '╎' | '┆' => '|',
        '\u{2500}'..='\u{257f}' => '+',
        '█' | '▉' | '▊' | '▋' | '▌' | '▍' | '▎' | '▏' | '▐' | '▀' | '▄' | '▓' | '▒' => '#',
        '░' => '.',
        '♪' | '♫' => '~',
        '★' | '☆' => '*',
        '◉' | '◎' | '●' | '○' => 'o',
        '≡' => '=',
        '▶' | '►' | '→' | '›' => '>',
        '◀' | '◄' | '←' | '‹' => '<',
        '↑' => '^',
        '↓' => 'v',
        '⏸' => '"',
        '⏹' | '■' => '#',
        '…' => '.',
        '“' | '”' | '„' => '"',
        '‘' | '’' => '\'',
        _ => '?',
    }
}

fn asciify(buf: &mut ratatui::buffer::Buffer) {
    for cell in buf.content.iter_mut() {
        let sym = cell.symbol();
        if sym.is_ascii() {
            continue;
        }
        let Some(c) = sym.chars().next() else { continue };
        cell.set_symbol(&ascii_char(c).to_string());
    }
}

fn osk_enabled() -> bool {
    match std::env::var("SPOTY_OSK") {
        Ok(v) => matches!(v.trim(), "1" | "true" | "yes"),
        Err(_) => std::path::Path::new("/opt/muos").exists(),
    }
}

impl Tui {
    /// Crear nueva TUI
    /// Si player es Some, el login ya se hizo y se inicia en Main mode
    /// Si player es None, se inicia en Login mode (login pending)
    pub fn new(config: &Config, player: Option<PlayerManager>, api: SpotifyClient, config_dir: PathBuf) -> Self {
        let mode = if player.is_some() { TuiMode::Main } else { TuiMode::Login };
        Self {
            config: config.clone(),
            player,
            api,
            current_tab: Tab::NowPlaying,
            items: Vec::new(),
            cursor: 0,
            search_input: String::new(),
            show_help: false,
            last_resize: None,
            searching: false,
            status: None,
            mode: mode,
            config_dir,
            creds_rx: None,
            creds_tx: None,
            login_cancel: Arc::new(AtomicBool::new(false)),
            oauth_url: None,
            login_in_progress: false,
            login_rx: None,
            search_rx: None,
            entries: Vec::new(),
            entries_title: "Resultados".to_string(),
            entries_back: Vec::new(),
            artist_rx: None,
            parked: HashMap::new(),
            playlists_rx: None,
            tracklist_rx: None,
            radio_rx: None,
            status_seen: None,
            status_since: Instant::now(),
            osk: osk_enabled(),
            osk_row: 0,
            osk_col: 0,
            cover: None,
            show_lyrics: false,
            lyrics: None,
            lyrics_uri: String::new(),
            lyrics_rx: None,
            lyrics_scroll: 0,
            cover_url: String::new(),
            cover_failed: false,
            config_error: None,
            cover_rx: None,
            liked_rx: None,
            pending_credentials: None,
            ascii: ascii_enabled(),
            pad_rx: None,
            pad_held: None,
        }
    }

    pub fn set_config_error(&mut self, msg: String) {
        self.config_error = Some(msg);
    }

    fn footer_status(&self) -> Option<&str> {
        self.status.as_deref().or(self.config_error.as_deref())
    }

    pub fn login_with(&mut self, credentials: Credentials) {
        self.pending_credentials = Some(credentials);
    }

    /// Arrancar Spotify Connect en segundo plano y dejar listo el canal de
    /// credenciales (OAuth se suma bajo demanda con Enter).
    fn start_login_listeners(&mut self) {
        self.login_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.login_cancel = cancel.clone();
        self.oauth_url = None;

        let (tx, rx) = mpsc::channel();
        self.creds_rx = Some(rx);
        self.creds_tx = Some(tx.clone());

        let name = self.config.device_name.clone();
        std::thread::spawn(move || {
            let r = login::discovery_login(&name, cancel).map_err(|e| format!("Spotify Connect: {}", e));
            let _ = tx.send(r);
        });
    }

    /// Iniciar login por navegador (OAuth)
    fn start_oauth(&mut self) -> Result<()> {
        let Some(tx) = self.creds_tx.clone() else { return Ok(()) };
        if self.oauth_url.is_some() {
            return Ok(()); // ya en curso
        }
        let req = OAuthRequest::new()?;
        req.open_browser();
        self.oauth_url = Some(req.auth_url.clone());
        self.status = Some("Esperando autorización en el navegador...".to_string());
        let cancel = self.login_cancel.clone();
        std::thread::spawn(move || {
            let r = req.wait_for_credentials(cancel).map_err(|e| format!("Navegador: {}", e));
            let _ = tx.send(r);
        });
        Ok(())
    }

    /// Con credenciales obtenidas, abrir la sesión de librespot en un hilo
    fn start_session(&mut self, credentials: Credentials) {
        self.login_cancel.store(true, Ordering::Relaxed);
        self.creds_rx = None;
        self.creds_tx = None;
        self.oauth_url = None;

        let (tx, rx) = mpsc::channel::<std::result::Result<PlayerManager, anyhow::Error>>();
        self.login_rx = Some(rx);
        self.status = Some("Conectando...".to_string());
        self.login_in_progress = true;

        let config_dir = self.config_dir.clone();
        let config = self.config.clone();
        std::thread::spawn(move || {
            let result = PlayerManager::new(&config).and_then(|mut player| {
                player.login(credentials, &config_dir)?;
                Ok(player)
            });
            match &result {
                Ok(_) => log::info!("Login exitoso"),
                Err(e) => log::error!("Login fallido: {}", e),
            }
            let _ = tx.send(result);
        });
    }

    /// Ejecutar el bucle principal de la UI
    pub fn run(&mut self) -> Result<()> {
        // Crear guard que restaura la terminal en salida
        let _guard = RawModeGuard::new()?;

        let out: Box<dyn io::Write> = if self.ascii {
            Box::new(crate::ansi::AnsiDowngrade::new(io::stdout()))
        } else {
            Box::new(io::stdout())
        };
        let backend = CrosstermBackend::new(out);
        let mut terminal = if self.ascii {
            let (w, h) = terminal::size()?;
            Terminal::with_options(
                backend,
                ratatui::TerminalOptions { viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, w, h.saturating_sub(1))) },
            )?
        } else {
            Terminal::new(backend)?
        };

        // Limpiar pantalla
        terminal.clear()?;

        if let Some(path) = gamepad::device_path() {
            let (tx, rx) = mpsc::channel();
            gamepad::spawn(path, tx);
            self.pad_rx = Some(rx);
        }
        let tick_rate = Duration::from_millis(if self.pad_rx.is_some() { 40 } else { 100 });

        if self.mode == TuiMode::Login {
            match self.pending_credentials.take() {
                Some(credentials) => self.start_session(credentials),
                None => self.start_login_listeners(),
            }
        }

        loop {
            // Renderizar
            let ascii = self.ascii;
            terminal.draw(|f| {
                self.draw(f);
                if ascii {
                    asciify(f.buffer_mut());
                }
            })?;

            // Verificar eventos (única lectura, sin descartar nada)
            if SHUTDOWN.load(Ordering::Relaxed) {
                break;
            }
            if event::poll(tick_rate)? {
                let ev = event::read()?;
                match ev {
                    Event::Key(key) => match self.handle_key(key) {
                        Ok(should_exit) => {
                            if should_exit {
                                break;
                            }
                        }
                        Err(e) => {
                            self.status = Some(format!("Error: {}", e));
                        }
                    },
                    Event::Resize(width, height) => {
                        self.last_resize = Some(Instant::now());
                        let rows = if self.ascii { height.saturating_sub(1) } else { height };
                        let _ = terminal.resize(Rect::new(0, 0, width, rows));
                    }
                    _ => {}
                }
            }

            if self.poll_gamepad() {
                break;
            }

            // Credenciales de Spotify Connect / OAuth
            if let Some(rx) = &self.creds_rx {
                if let Ok(result) = rx.try_recv() {
                    match result {
                        Ok(creds) => self.start_session(creds),
                        Err(e) => {
                            log::warn!("{}", e);
                            if !self.login_cancel.load(Ordering::Relaxed) {
                                if e.starts_with("Navegador") {
                                    self.oauth_url = None; // permitir reintentar con Enter
                                }
                                self.status = Some(e);
                            }
                        }
                    }
                }
            }

            // Consumir el resultado del login en segundo plano
            if let Some(rx) = &mut self.login_rx {
                if let Ok(result) = rx.try_recv() {
                    self.login_rx = None;
                    match result {
                        Ok(mut player) => {
                            self.login_in_progress = false;
                            let vol = (self.config.initial_volume.min(100) * 655) as u16;
                            let _ = player.set_volume(vol);
                            self.player = Some(player);
                            self.mode = TuiMode::Main;
                            self.status = Some("Conectado".to_string());
                        }
                        Err(e) => {
                            self.login_in_progress = false;
                            self.start_login_listeners();
                            self.status = Some(format!("Error de login: {}", e));
                        }
                    }
                }
            }

            // Resultado de la búsqueda en segundo plano
            let polled = self.search_rx.as_ref().map(|rx| rx.try_recv());
            match polled {
                Some(Ok(result)) => {
                    self.search_rx = None;
                    self.apply_search_result(result);
                }
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.search_rx = None;
                    self.status = Some("La búsqueda se interrumpió.".to_string());
                }
                _ => {}
            }

            if let Some(rx) = &self.playlists_rx {
                match rx.try_recv() {
                    Ok(result) => {
                        self.playlists_rx = None;
                        self.apply_playlists_result(result);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => self.playlists_rx = None,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            if let Some((tab, rx)) = &self.tracklist_rx {
                let tab = *tab;
                match rx.try_recv() {
                    Ok(result) => {
                        self.tracklist_rx = None;
                        self.apply_tracklist_result(tab, result);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => self.tracklist_rx = None,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }

            if let Some(rx) = &self.liked_rx {
                match rx.try_recv() {
                    Ok(result) => {
                        self.liked_rx = None;
                        self.apply_tracklist_result(Tab::Liked, result);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => self.liked_rx = None,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }

            if let Some(rx) = &self.radio_rx {
                match rx.try_recv() {
                    Ok(result) => {
                        self.radio_rx = None;
                        self.apply_radio_result(result);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => self.radio_rx = None,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            self.update_queue_view();
            self.expire_status();

            if let Some(rx) = &self.artist_rx {
                match rx.try_recv() {
                    Ok(result) => {
                        self.artist_rx = None;
                        self.apply_artist_result(result);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.artist_rx = None;
                        self.status = Some("Se interrumpió la carga del artista.".to_string());
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }

            // Actualizar progreso de la pista
            self.update_player_state();
            self.update_cover();
            self.update_lyrics();
        }

        // Cortar hilos de login que sigan esperando
        self.login_cancel.store(true, Ordering::Relaxed);

        // La terminal se restaura automáticamente al salir del scope
        Ok(())
    }

    /// Dibujar la UI
    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();

        // Si estamos en modo Login, usar draw_login en lugar del layout normal
        if self.mode == TuiMode::Login {
            self.draw_login(frame);
            return;
        }

        let controls = self.controls_hint();
        let width = area.width.max(1) as usize;
        let controls_rows = controls.chars().count().div_ceil(width).clamp(1, 3) as u16;
        let status_rows = u16::from(self.footer_status().is_some());

        // Layout principal
        let chunks = Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(0),
                Constraint::Length(status_rows),
                Constraint::Length(controls_rows),
            ].as_ref())
            .split(area);

        // Barra de pestañas
        let tabs = Tabs::default()
            .titles(
                ["Buscar", "Playlists", "Liked", "Cola", "Now Playing"]
                    .iter()
                    .enumerate()
                    .map(|(i, t)| if self.ascii && i == self.current_tab as usize { format!("[{}]", t) } else { t.to_string() })
                    .collect::<Vec<_>>(),
            )
            .select(self.current_tab.clone() as usize)
            .style(Style::default().fg(ratatui::prelude::Color::Cyan))
            .highlight_style(Style::default()
                .fg(ratatui::prelude::Color::White)
                .add_modifier(Modifier::BOLD));

        frame.render_widget(tabs, chunks[0]);

        // Contenido principal
        match self.current_tab {
            Tab::Search => self.draw_search(frame, chunks[1]),
            Tab::Playlists | Tab::Liked | Tab::Queue => self.render_entries(frame, chunks[1]),
            Tab::NowPlaying => self.draw_now_playing(frame, chunks[1]),
        }

        // Mostrar ayuda si está activa
        if self.show_help {
            self.draw_help(frame);
        }

        // Footer con estado
        if let Some(status) = self.footer_status() {
            let status_widget = Paragraph::new(status)
                .style(Style::default().fg(ratatui::prelude::Color::Yellow));
            frame.render_widget(status_widget, chunks[2]);
        }
        let controls_line = if self.ascii {
            let key = Style::default().fg(ratatui::prelude::Color::LightGreen).add_modifier(Modifier::BOLD);
            let dim = Style::default().fg(ratatui::prelude::Color::DarkGray);
            let mut spans = Vec::new();
            for (i, part) in controls.split(" · ").enumerate() {
                if i > 0 {
                    spans.push(ratatui::text::Span::styled(" | ", dim));
                }
                let (k, rest) = part.split_once(' ').unwrap_or((part, ""));
                spans.push(ratatui::text::Span::styled(k.to_string(), key));
                spans.push(ratatui::text::Span::styled(format!(" {}", rest), dim));
            }
            ratatui::text::Line::from(spans)
        } else {
            ratatui::text::Line::raw(controls)
        };
        let controls_widget = Paragraph::new(controls_line)
            .wrap(ratatui::widgets::Wrap { trim: true })
            .style(Style::default().fg(ratatui::prelude::Color::DarkGray));
        frame.render_widget(controls_widget, chunks[3]);
    }

    fn controls_hint(&self) -> &'static str {
        if self.osk {
            "X pausa · L1/R1 ant/sig · ←/→ L2/R2 vol · A reproducir/letra · Y buscar · Select pestaña · Start salir"
        } else {
            "Espacio pausa · n siguiente · p anterior · </> ±10s · ←/→ vol · z aleatorio · r repetir · l letra · e radio · c encolar · a/d ir a artista/álbum · Enter elegir · s buscar · Tab pestaña · ? ayuda · q salir"
        }
    }

    /// Dibujar pantalla de login
    fn draw_login(&self, frame: &mut Frame) {
        use ratatui::prelude::Color;
        use ratatui::widgets::Wrap;

        let area = frame.area();
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" SPOTIFY LOGIN ")
            .title_style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let bold = Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD);
        let normal = Style::default().fg(Color::White);
        let dim = Style::default().fg(Color::Gray);

        let mut lines: Vec<ratatui::text::Line> = Vec::new();
        if self.login_in_progress {
            lines.push(ratatui::text::Line::styled("Conectando con Spotify...", bold));
        } else {
            lines.push(ratatui::text::Line::styled("Opción 1 · Spotify Connect", bold));
            lines.push(ratatui::text::Line::styled(
                format!("Abrí Spotify en el celu (misma Wi-Fi) → Dispositivos → elegí \"{}\".", self.config.device_name),
                normal,
            ));
            lines.push(ratatui::text::Line::raw(""));
            lines.push(ratatui::text::Line::styled("Opción 2 · Navegador", bold));
            match &self.oauth_url {
                None => lines.push(ratatui::text::Line::styled("Enter: abrir el navegador para iniciar sesión.", normal)),
                Some(url) => {
                    lines.push(ratatui::text::Line::styled("Si no se abrió solo, entrá a esta URL en esta máquina:", normal));
                    lines.push(ratatui::text::Line::styled(url.clone(), dim));
                }
            }
        }
        lines.push(ratatui::text::Line::raw(""));
        if let Some(status) = self.footer_status() {
            lines.push(ratatui::text::Line::styled(status.to_string(), Style::default().fg(Color::Red)));
            lines.push(ratatui::text::Line::raw(""));
        }
        lines.push(ratatui::text::Line::styled("Esc/q: salir", dim));

        let p = Paragraph::new(lines).wrap(Wrap { trim: false });
        frame.render_widget(p, inner);
    }

    /// Dibujar pantalla de búsqueda
    fn draw_search(&self, frame: &mut Frame, area: ratatui::prelude::Rect) {
        use ratatui::prelude::Color;
        use ratatui::text::{Line, Span};

        let show_osk = self.osk && self.searching;
        let osk_height = (OSK_ROWS.len() + 1 + 2) as u16;
        let chunks = Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(0),
                Constraint::Length(if show_osk { osk_height } else { 0 }),
            ])
            .split(area);

        // Input de búsqueda
        let hint = if self.search_rx.is_some() {
            " buscando...".to_string()
        } else if self.searching {
            String::new()
        } else if self.osk {
            "  (Y para escribir)".to_string()
        } else {
            "  (s o / para escribir)".to_string()
        };
        let cursor = if self.searching { "_" } else { "" };
        let input_widget = Paragraph::new(format!("{}{}{}", self.search_input, cursor, hint))
            .block(Block::default().borders(Borders::ALL).title("Buscar"))
            .style(Style::default().fg(Color::Yellow));
        frame.render_widget(input_widget, chunks[0]);

        self.render_entries(frame, chunks[1]);

        if !show_osk {
            return;
        }

        // Teclado en pantalla
        let normal = Style::default().fg(Color::White);
        let selected = if self.ascii {
            Style::default().fg(Color::LightGreen).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)
        };
        let is_sel = |row: usize, col: usize| row == self.osk_row && col == self.osk_col;
        let style_for = |row: usize, col: usize| if is_sel(row, col) { selected } else { normal };
        let key = |row: usize, col: usize, text: &str| {
            if self.ascii && is_sel(row, col) { format!("[{}]", text) } else { format!(" {} ", text) }
        };
        let mut lines: Vec<Line> = OSK_ROWS
            .iter()
            .enumerate()
            .map(|(r, chars)| {
                Line::from(chars.chars().enumerate().map(|(c, ch)| Span::styled(key(r, c, &ch.to_string()), style_for(r, c))).collect::<Vec<_>>())
            })
            .collect();
        let action_row = OSK_ROWS.len();
        lines.push(Line::from(
            OSK_ACTIONS
                .iter()
                .enumerate()
                .flat_map(|(c, (_, label))| [Span::styled(key(action_row, c, label), style_for(action_row, c)), Span::raw(" ")])
                .collect::<Vec<_>>(),
        ));
        let osk = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title("A: tecla  B: borrar  X: espacio  Y: buscar"),
        );
        frame.render_widget(osk, chunks[2]);
    }

    fn render_entries(&self, frame: &mut Frame, area: Rect) {
        use ratatui::prelude::Color;
        use ratatui::text::{Line, Span};

        let dim = Style::default().fg(Color::DarkGray);
        let items: Vec<ListItem> = self.entries.iter()
            .map(|e| match e {
                Entry::Header(h) => ListItem::new(Line::from(Span::styled(
                    format!("── {} ", h),
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                ))),
                Entry::Track(t) => ListItem::new(Line::from(vec![
                    Span::raw("  ♪ "),
                    Span::raw(t.name.clone()),
                    Span::styled(format!(" — {}", t.artists), dim),
                    Span::styled(format!("  {}", fmt_duration(t.duration_ms)), dim),
                ])),
                Entry::Album(a) => {
                    let mut extra = String::new();
                    if !a.year.is_empty() {
                        extra.push_str(&format!(" ({})", a.year));
                    }
                    if a.total_tracks > 0 {
                        extra.push_str(&format!(" · {} temas", a.total_tracks));
                    }
                    ListItem::new(Line::from(vec![
                        Span::styled("  ◉ ", Style::default().fg(Color::Magenta)),
                        Span::raw(a.name.clone()),
                        Span::styled(format!(" — {}{}", a.artists, extra), dim),
                    ]))
                }
                Entry::Artist(a) => ListItem::new(Line::from(vec![
                    Span::styled("  ★ ", Style::default().fg(Color::Cyan)),
                    Span::styled(a.name.clone(), Style::default().add_modifier(Modifier::BOLD)),
                    Span::styled(if a.genres.is_empty() { String::new() } else { format!("  {}", a.genres) }, dim),
                ])),
                Entry::Playlist(p) => {
                    let mut extra = format!(" — {} temas", p.length);
                    if !p.owner.is_empty() {
                        extra.push_str(&format!(" · de {}", p.owner));
                    }
                    ListItem::new(Line::from(vec![
                        Span::styled("  ≡ ", Style::default().fg(Color::Green)),
                        Span::raw(p.name.clone()),
                        Span::styled(extra, dim),
                    ]))
                }
                Entry::Show(sh) => ListItem::new(Line::from(vec![
                    Span::styled("  ◎ ", Style::default().fg(Color::LightRed)),
                    Span::raw(sh.name.clone()),
                    Span::styled(if sh.publisher.is_empty() { String::new() } else { format!(" — {}", sh.publisher) }, dim),
                ])),
                Entry::QueueItem { index, track } => ListItem::new(Line::from(vec![
                    Span::styled(format!("{:>3}. ", index + 1), dim),
                    Span::raw(track.name.clone()),
                    Span::styled(format!(" — {}", track.artists), dim),
                    Span::styled(if track.duration_ms > 0 { format!("  {}", fmt_duration(track.duration_ms)) } else { String::new() }, dim),
                ])),
                Entry::PlayContext { label, .. } => ListItem::new(Line::from(Span::styled(
                    format!("  ▶ {}", label),
                    Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
                ))),
            })
            .collect();
        let mut list_state = ListState::default();
        if !self.entries.is_empty() {
            list_state.select(Some(self.cursor));
        }
        let base = if !self.entries_title.is_empty() {
            self.entries_title.clone()
        } else {
            match self.current_tab {
                Tab::Playlists => "Playlists".to_string(),
                Tab::Liked => "Liked Songs".to_string(),
                Tab::Queue => "Cola · Enter salta a ese tema".to_string(),
                _ => "Resultados".to_string(),
            }
        };
        let title = if self.entries_back.is_empty() {
            base
        } else {
            format!("{}  ({} volver)", base, if self.osk { "B" } else { "Esc" })
        };
        if self.entries.is_empty() {
            let loading = self.tracklist_rx.as_ref().is_some_and(|(t, _)| *t == self.current_tab)
                || (self.current_tab == Tab::Playlists && self.playlists_rx.is_some())
                || (self.current_tab == Tab::Liked && self.liked_rx.is_some());
            let text = if loading {
                "Cargando..."
            } else {
                match self.current_tab {
                    Tab::Search => "",
                    Tab::Queue => "La cola está vacía.",
                    _ => "Vacío",
                }
            };
            let widget = Paragraph::new(text)
                .style(Style::default().fg(Color::DarkGray))
                .block(Block::default().borders(Borders::ALL).title(title));
            frame.render_widget(widget, area);
            return;
        }
        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title(title))
            .highlight_style(if self.ascii {
                Style::default().fg(Color::LightGreen).add_modifier(Modifier::BOLD)
            } else {
                Style::default().add_modifier(Modifier::REVERSED)
            })
            .highlight_symbol(if self.ascii { ">" } else { "" });
        frame.render_stateful_widget(list, area, &mut list_state);
    }

    /// Dibujar Now Playing
    fn draw_now_playing(&mut self, frame: &mut Frame, area: ratatui::prelude::Rect) {
        use ratatui::prelude::Color;
        use ratatui::text::{Line, Span};

        let key = if self.osk { "A" } else { "l" };
        let button = if self.show_lyrics { format!(" [{}] Ocultar letra ", key) } else { format!(" [{}] Letra ", key) };
        let block = Block::default()
            .borders(Borders::ALL)
            .title("Now Playing")
            .title_top(Line::from(Span::styled(button, Style::default().fg(Color::Black).bg(Color::Cyan))).right_aligned());
        let full = block.inner(area);
        frame.render_widget(block, area);

        let (inner, lyrics_area) = if self.show_lyrics {
            let halves = Layout::default()
                .direction(ratatui::layout::Direction::Horizontal)
                .constraints([Constraint::Percentage(55), Constraint::Percentage(45)].as_ref())
                .split(full);
            (halves[0], Some(halves[1]))
        } else {
            (full, None)
        };
        if let Some(lyrics_area) = lyrics_area {
            self.draw_lyrics(frame, lyrics_area);
        }

        let Some(player) = self.player.as_ref() else { return };
        let track = player.current_track().cloned();

        let cover_cols = if inner.width >= 50 && inner.height >= 8 {
            (inner.height.saturating_mul(2)).min(inner.width / 2)
        } else {
            0
        };
        let cols = Layout::default()
            .direction(ratatui::layout::Direction::Horizontal)
            .constraints([Constraint::Length(cover_cols), Constraint::Min(0)].as_ref())
            .split(inner);

        if cover_cols > 0 {
            let cover_area = Rect { height: (cover_cols / 2).min(cols[0].height), ..cols[0] };
            if let (Some(cover), Some((n, scale))) = (self.cover.as_mut(), pixelart::layout(cover_area)) {
                frame.render_widget(PixelArtWidget { pixels: cover.grid(n), n, scale, ascii: self.ascii }, cover_area);
            } else {
                let placeholder = match track.as_ref() {
                    Some(t) if !t.cover_url.is_empty() && self.cover_failed => "Sin portada",
                    Some(t) if !t.cover_url.is_empty() => "Cargando portada...",
                    _ => "♪",
                };
                let widget = Paragraph::new(placeholder)
                    .alignment(ratatui::layout::Alignment::Center)
                    .block(Block::default().borders(Borders::ALL))
                    .style(Style::default().fg(Color::DarkGray));
                frame.render_widget(widget, cover_area);
            }
        }

        let right = Rect {
            x: cols[1].x + if cover_cols > 0 { 2 } else { 0 },
            width: cols[1].width.saturating_sub(if cover_cols > 0 { 2 } else { 0 }),
            ..cols[1]
        };
        let rows = Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints([
                Constraint::Length(4),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(0),
            ].as_ref())
            .split(right);

        let Some(track) = track else {
            let widget = Paragraph::new(" No hay nada sonando.\n Buscá un tema con s o elegí este dispositivo desde la app.")
                .style(Style::default().fg(Color::Gray));
            frame.render_widget(widget, right);
            self.draw_notice(frame, rows[6]);
            return;
        };

        let title = if track.title.is_empty() { track.uri.clone() } else { track.title.clone() };
        let mut info = vec![
            Line::from(Span::styled(
                title,
                Style::default().fg(if self.ascii { Color::White } else { Color::Cyan }).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(track.artist.clone(), Style::default().fg(if self.ascii { Color::Cyan } else { Color::White }))),
        ];
        if !track.album.is_empty() {
            info.push(Line::from(Span::styled(track.album.clone(), Style::default().fg(Color::DarkGray))));
        }
        frame.render_widget(Paragraph::new(info).wrap(ratatui::widgets::Wrap { trim: true }), rows[0]);

        let position = player.position();
        let duration = track.duration_ms;
        let ratio = if duration > 0 { (position as f64 / duration as f64).clamp(0.0, 1.0) } else { 0.0 };
        let fmt = |ms: u32| format!("{}:{:02}", ms / 60_000, (ms / 1000) % 60);
        let label = format!("{} / {}", fmt(position), fmt(duration));
        if self.ascii {
            let width = (rows[1].width as usize).saturating_sub(label.len() + 3);
            let filled = ((ratio * width as f64).round() as usize).min(width);
            let done = if filled == 0 { String::new() } else { format!("{}>", "=".repeat(filled - 1)) };
            let bar = Line::from(vec![
                Span::raw("["),
                Span::styled(done, Style::default().fg(Color::LightGreen).add_modifier(Modifier::BOLD)),
                Span::styled("-".repeat(width - filled), Style::default().fg(Color::DarkGray)),
                Span::raw("] "),
                Span::styled(label, Style::default().fg(Color::White)),
            ]);
            frame.render_widget(Paragraph::new(bar), rows[1]);
        } else {
            let gauge = Gauge::default()
                .ratio(ratio)
                .label(label)
                .gauge_style(Style::default().fg(Color::Green).bg(Color::Black));
            frame.render_widget(gauge, rows[1]);
        }

        let state = match player.state() {
            crate::player::PlayerState::Playing => "▶ Reproduciendo",
            crate::player::PlayerState::Paused => "⏸ En pausa",
            crate::player::PlayerState::Stopped => "⏹ Detenido",
        };
        let mut status = format!("{}   Vol {}%", state, player.volume_pct());
        if player.uses_soloist() {
            let repeat = match player.repeat().as_str() {
                "context" => "todo",
                "track" => "tema",
                _ => "no",
            };
            status.push_str(&format!("   Aleatorio {}   Repetir {}", if player.shuffle() { "sí" } else { "no" }, repeat));
        }
        frame.render_widget(Paragraph::new(status).style(Style::default().fg(Color::Magenta)), rows[3]);

        let upcoming = player.upcoming(5);
        let mut lines: Vec<Line> = Vec::new();
        if let Some(notice) = player.backend_notice() {
            lines.push(Line::from(Span::styled(notice, Style::default().fg(Color::Yellow))));
            lines.push(Line::from(""));
        }
        if !upcoming.is_empty() {
            lines.push(Line::from(Span::styled("A continuación", Style::default().add_modifier(Modifier::BOLD))));
            for t in upcoming {
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::raw(t.title),
                    Span::styled(format!(" — {}", t.artist), Style::default().fg(Color::DarkGray)),
                ]));
            }
        }
        frame.render_widget(Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }), rows[6]);
    }

    fn draw_lyrics(&self, frame: &mut Frame, area: Rect) {
        use ratatui::prelude::Color;
        use ratatui::text::{Line, Span};

        let provider = match &self.lyrics {
            Some(Ok(Some(l))) if !l.provider.is_empty() => format!(" Letra · {} ", l.provider),
            _ => " Letra ".to_string(),
        };
        let block = Block::default().borders(Borders::ALL).title(provider);
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let message = |text: &str| Paragraph::new(text.to_string()).style(Style::default().fg(Color::DarkGray)).wrap(ratatui::widgets::Wrap { trim: true });
        let lyrics = match &self.lyrics {
            None if self.lyrics_rx.is_some() => return frame.render_widget(message("Cargando letra..."), inner),
            None => return frame.render_widget(message("No hay tema sonando."), inner),
            Some(Err(e)) => return frame.render_widget(message(&format!("No se pudo cargar la letra: {}", e)), inner),
            Some(Ok(None)) => return frame.render_widget(message("No hay letra para este tema."), inner),
            Some(Ok(Some(l))) => l,
        };

        let position = self.player.as_ref().map(|p| p.position()).unwrap_or(0);
        let current = lyrics.current_line(position);
        let lines: Vec<Line> = lyrics
            .lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let mut text = if l.text.is_empty() { "♪".to_string() } else { l.text.clone() };
                if self.ascii {
                    text = format!("{}{}", if current == Some(i) { "> " } else { "  " }, text);
                }
                let style = match current {
                    Some(c) if i == c => Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    Some(c) if i < c => Style::default().fg(Color::DarkGray),
                    _ => Style::default().fg(Color::Gray),
                };
                Line::from(Span::styled(text, style))
            })
            .collect();

        let offset = if lyrics.synced {
            current.unwrap_or(0).saturating_sub(inner.height as usize / 3)
        } else {
            self.lyrics_scroll.min(lyrics.lines.len().saturating_sub(1))
        };
        let widget = Paragraph::new(lines).scroll((offset as u16, 0));
        frame.render_widget(widget, inner);
    }

    fn toggle_lyrics(&mut self) {
        self.show_lyrics = !self.show_lyrics;
        if self.show_lyrics {
            self.switch_tab(Tab::NowPlaying);
            self.show_help = false;
        }
    }

    fn update_lyrics(&mut self) {
        if !self.show_lyrics {
            return;
        }
        let uri = self
            .player
            .as_ref()
            .and_then(|p| p.current_track())
            .map(|t| t.uri.clone())
            .unwrap_or_default();
        if uri != self.lyrics_uri {
            self.lyrics_uri = uri.clone();
            self.lyrics = None;
            self.lyrics_rx = None;
            self.lyrics_scroll = 0;
            let session = self.player.as_ref().and_then(|p| p.session());
            if let (false, Some(session)) = (uri.is_empty(), session) {
                let (tx, rx) = mpsc::channel();
                lyrics::spawn_fetch(session, uri, tx);
                self.lyrics_rx = Some(rx);
            }
        }

        let Some(rx) = &self.lyrics_rx else { return };
        match rx.try_recv() {
            Ok((uri, result)) => {
                self.lyrics_rx = None;
                if uri == self.lyrics_uri {
                    self.lyrics = Some(result);
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.lyrics_rx = None;
                self.lyrics = Some(Err("se interrumpió la descarga".to_string()));
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn draw_notice(&self, frame: &mut Frame, area: Rect) {
        if let Some(notice) = self.player.as_ref().and_then(|p| p.backend_notice()) {
            let widget = Paragraph::new(notice)
                .wrap(ratatui::widgets::Wrap { trim: true })
                .style(Style::default().fg(ratatui::prelude::Color::Yellow));
            frame.render_widget(widget, area);
        }
    }

    /// Dibujar ayuda
    fn draw_help(&self, frame: &mut Frame) {
        let area = frame.area();
        let help_text = [
            " Controles:",
            "  ↑/j     : Mover arriba",
            "  ↓/k     : Mover abajo",
            "  Enter   : Seleccionar/Reproducir",
            "  Space   : Play/Pause",
            "  n/p     : Siguiente/Anterior",
            "  s o /   : Buscar",
            "  ←/→ +/- : Volumen",
            "  Tab     : Cambiar pestaña",
            "  < >     : -10s / +10s",
            "  z       : Aleatorio",
            "  r       : Repetir (no/todo/tema)",
            "  l       : Mostrar/ocultar letra",
            "  e       : Radio del tema/artista/álbum",
            "  c       : Agregar tema a la cola",
            "  a / d   : Ir al artista / álbum que suena",
            "  ?       : Ayuda",
            "  q       : Salir",
        ];

        let items: Vec<ListItem> = help_text.iter()
            .map(|&t| ListItem::new(t))
            .collect();

        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title("Ayuda"));

        let help_area = Rect::new(
            area.width / 4,
            area.height / 4,
            area.width / 2,
            area.height / 2,
        );

        frame.render_widget(list, help_area);
    }

    /// Ajustar el cursor al rango válido de la lista
    pub fn clamp_cursor(&mut self) {
        let len = self.list_len();
        if len == 0 {
            self.cursor = 0;
        } else if self.cursor >= len {
            self.cursor = len - 1;
        }
    }

    fn list_len(&self) -> usize {
        if self.current_tab == Tab::NowPlaying { self.items.len() } else { self.entries.len() }
    }

    fn move_cursor(&mut self, down: bool) {
        let len = self.list_len();
        if len == 0 {
            return;
        }
        let mut i = self.cursor;
        loop {
            let next = if down { i + 1 } else { i.wrapping_sub(1) };
            if next >= len {
                return;
            }
            i = next;
            if self.current_tab == Tab::NowPlaying || self.entries[i].selectable() {
                self.cursor = i;
                return;
            }
        }
    }

    /// Manejar teclado en modo Login
    fn handle_login_key(&mut self, key: crossterm::event::KeyEvent) -> Result<bool> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(true);
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Ok(true),
            KeyCode::Enter if !self.login_in_progress => {
                self.start_oauth()?;
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    /// Manejar teclado
    fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> Result<bool> {
        self.clamp_cursor();
        // Ctrl+C -> salir
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(true);
        }

        // Si estamos en modo Login, manejar input de login
        if self.mode == TuiMode::Login {
            return self.handle_login_key(key);
        }

        // Escribiendo una búsqueda
        if self.current_tab == Tab::Search && self.searching {
            return self.handle_search_input(key);
        }

        match key.code {
            KeyCode::Char('q') => return Ok(true),
            KeyCode::Esc if self.show_help => self.show_help = false,
            KeyCode::Esc if self.current_tab != Tab::NowPlaying => self.go_back(),
            KeyCode::Char('?') => self.show_help = !self.show_help,
            KeyCode::Char('s') | KeyCode::Char('/') => self.start_search_input(),
            KeyCode::Char('j') | KeyCode::Down if self.current_tab == Tab::NowPlaying && self.show_lyrics => {
                let max = match &self.lyrics {
                    Some(Ok(Some(l))) => l.lines.len().saturating_sub(1),
                    _ => 0,
                };
                self.lyrics_scroll = (self.lyrics_scroll + 1).min(max);
            }
            KeyCode::Char('k') | KeyCode::Up if self.current_tab == Tab::NowPlaying && self.show_lyrics => {
                self.lyrics_scroll = self.lyrics_scroll.saturating_sub(1);
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_cursor(true),
            KeyCode::Char('k') | KeyCode::Up => self.move_cursor(false),
            KeyCode::Char(' ') => self.player_mut()?.toggle_playback()?,
            KeyCode::Char('n') => self.player_mut()?.next()?,
            KeyCode::Char('z') => self.player_mut()?.toggle_shuffle()?,
            KeyCode::Char('e') => self.start_radio()?,
            KeyCode::Char('c') => self.enqueue_selected()?,
            KeyCode::Char('a') => self.go_to_current(false)?,
            KeyCode::Char('d') => self.go_to_current(true)?,
            KeyCode::Char('l') => self.toggle_lyrics(),
            KeyCode::Enter if self.current_tab == Tab::NowPlaying => self.toggle_lyrics(),
            KeyCode::Char('r') => self.player_mut()?.cycle_repeat()?,
            KeyCode::Char('p') => {
                if let Some(msg) = self.player_mut()?.prev()? {
                    self.status = Some(msg);
                }
            }
            KeyCode::Char('+') | KeyCode::Char('=') | KeyCode::Right => {
                let p = self.player_mut()?;
                let vol = p.volume_pct();
                p.set_volume_pct(vol + 5)?;
            }
            KeyCode::Char('-') | KeyCode::Left => {
                let p = self.player_mut()?;
                let vol = p.volume_pct();
                p.set_volume_pct(vol.saturating_sub(5))?;
            }
            KeyCode::Char('<') => {
                let p = self.player_mut()?;
                let pos = p.position().saturating_sub(10_000);
                p.seek(pos)?;
            }
            KeyCode::Char('>') => {
                let p = self.player_mut()?;
                let pos = p.position().saturating_add(10_000);
                p.seek(pos)?;
            }
            KeyCode::Enter => self.select_item()?,
            KeyCode::Tab => self.next_tab(),
            _ => {}
        }


        Ok(false)
    }

    /// Cambiar a la siguiente pestaña
    fn next_tab(&mut self) {
        let next = match self.current_tab {
            Tab::Search => Tab::Playlists,
            Tab::Playlists => Tab::Liked,
            Tab::Liked => Tab::Queue,
            Tab::Queue => Tab::NowPlaying,
            Tab::NowPlaying => Tab::Search,
        };
        self.switch_tab(next);
        self.searching = false;
    }

    fn switch_tab(&mut self, tab: Tab) {
        if tab == self.current_tab {
            return;
        }
        let current = self.take_view();
        self.parked.insert(self.current_tab, current);
        self.current_tab = tab;
        let view = self.parked.remove(&tab).unwrap_or_default();
        self.put_view(view);
        if self.current_tab == Tab::Queue {
            if let Some(p) = &self.player {
                p.request_queue();
            }
        }
        if self.entries.is_empty() {
            self.load_tab();
        }
    }

    fn take_view(&mut self) -> View {
        View {
            entries: std::mem::take(&mut self.entries),
            title: std::mem::take(&mut self.entries_title),
            back: std::mem::take(&mut self.entries_back),
            cursor: self.cursor,
        }
    }

    fn put_view(&mut self, view: View) {
        self.entries = view.entries;
        self.entries_title = view.title;
        self.entries_back = view.back;
        self.cursor = view.cursor;
    }

    fn with_view<R>(&mut self, tab: Tab, f: impl FnOnce(&mut View) -> R) -> R {
        if tab == self.current_tab {
            let mut view = self.take_view();
            let r = f(&mut view);
            self.put_view(view);
            r
        } else {
            f(self.parked.entry(tab).or_default())
        }
    }

    fn load_tab(&mut self) {
        let Some(session) = self.player.as_ref().and_then(|p| p.session()) else { return };
        match self.current_tab {
            Tab::Playlists if self.playlists_rx.is_none() => {
                let (tx, rx) = mpsc::channel();
                library::spawn_playlists(session, tx);
                self.playlists_rx = Some(rx);
            }
            Tab::Liked if self.liked_rx.is_none() => {
                let (tx, rx) = mpsc::channel();
                library::spawn_liked(session, tx);
                self.liked_rx = Some(rx);
            }
            _ => {}
        }
    }

    fn apply_playlists_result(&mut self, result: PlaylistsResult) {
        match result {
            Ok(list) => {
                let n = list.len();
                self.with_view(Tab::Playlists, |v| {
                    v.entries = playlist_entries(list);
                    v.title = format!("Playlists ({})", n);
                    v.back.clear();
                    v.cursor = 0;
                });
            }
            Err(e) => {
                log::warn!("no se pudieron cargar las playlists: {}", e);
                self.status = Some(format!("Error al cargar playlists: {}", e));
            }
        }
    }

    fn apply_tracklist_result(&mut self, tab: Tab, result: TrackListResult) {
        match result {
            Ok(list) => {
                let name = list.name.clone();
                let is_root = tab == Tab::Liked && list.uri.ends_with(":collection");
                let entries = tracklist_entries(list);
                self.with_view(tab, |v| {
                    if is_root {
                        v.entries = entries;
                        v.back.clear();
                        v.title = name.clone();
                    } else {
                        let previous = std::mem::replace(&mut v.entries, entries);
                        let title = std::mem::replace(&mut v.title, name.clone());
                        v.back.push((previous, v.cursor, title));
                    }
                    v.cursor = 0;
                });
            }
            Err(e) => {
                log::warn!("no se pudo cargar la lista: {}", e);
                self.status = Some(format!("Error al cargar la lista: {}", e));
            }
        }
    }

    /// Seleccionar elemento actual
    fn select_item(&mut self) -> Result<()> {
        self.clamp_cursor();
        if self.current_tab != Tab::NowPlaying {
            return self.select_entry();
        }
        if self.items.is_empty() {
            self.status = Some("Lista vacía. Busca algo primero.".to_string());
            return Ok(());
        }

        let item = &self.items[self.cursor];

        // Reproducir la pista seleccionada
        if !item.id.is_empty() {
            let title = item.title.clone();
            let artist = item.subtitle.clone();
            self.player.as_mut().unwrap().play_uri(&item.id, Some(title), Some(artist), 0)?;
        }

        Ok(())
    }

    fn select_entry(&mut self) -> Result<()> {
        let Some(entry) = self.entries.get(self.cursor).cloned() else {
            self.status = Some("Lista vacía. Buscá algo primero.".to_string());
            return Ok(());
        };
        match entry {
            Entry::Header(_) => {}
            Entry::Track(_) => {
                let tracks: Vec<(usize, &TrackHit)> = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| if let Entry::Track(t) = e { Some((i, t)) } else { None })
                    .collect();
                let pos = tracks.iter().position(|(i, _)| *i == self.cursor).unwrap_or(0);
                let queue: Vec<crate::player::TrackInfo> = tracks
                    .iter()
                    .map(|(_, h)| crate::player::TrackInfo {
                        uri: h.uri.clone(),
                        title: h.name.clone(),
                        artist: h.artists.clone(),
                        duration_ms: h.duration_ms,
                        ..Default::default()
                    })
                    .collect();
                let label = format!("▶ {} - {}", queue[pos].title, queue[pos].artist);
                self.player_mut()?.play_queue(queue, pos)?;
                self.status = Some(label);
            }
            Entry::Album(a) => {
                let label = format!("{} - {}", a.name, a.artists);
                self.open_context(a.uri, a.name, label)?;
            }
            Entry::Show(sh) => {
                let name = sh.name.clone();
                self.open_context(sh.uri, sh.name, name)?;
            }
            Entry::QueueItem { index, track } => {
                self.player_mut()?.jump_to_queue(index)?;
                self.status = Some(format!("▶ {} - {}", track.name, track.artists));
            }
            Entry::PlayContext { uri, label } => {
                self.player_mut()?.play_context(&uri)?;
                self.status = Some(format!("▶ {}", label));
            }
            Entry::Playlist(p) => {
                let session = self
                    .player
                    .as_ref()
                    .and_then(|pl| pl.session())
                    .ok_or_else(|| anyhow::anyhow!("sin sesión de Spotify"))?;
                let (tx, rx) = mpsc::channel();
                self.status = Some(format!("Cargando {}...", p.name));
                library::spawn_playlist(session, p, tx);
                self.tracklist_rx = Some((self.current_tab, rx));
            }
            Entry::Artist(a) => self.open_artist(a)?,
        }
        Ok(())
    }

    fn session(&self) -> Result<librespot::core::session::Session> {
        self.player
            .as_ref()
            .and_then(|p| p.session())
            .ok_or_else(|| anyhow::anyhow!("sin sesión de Spotify"))
    }

    fn open_context(&mut self, uri: String, name: String, label: String) -> Result<()> {
        let session = self.session()?;
        let (tx, rx) = mpsc::channel();
        self.status = Some(format!("Cargando {}...", label));
        library::spawn_context(session, uri, name, tx);
        self.tracklist_rx = Some((self.current_tab, rx));
        Ok(())
    }

    fn open_artist(&mut self, artist: ArtistHit) -> Result<()> {
        let session = self.player.as_ref().and_then(|p| p.session());
        let (tx, rx) = mpsc::channel();
        self.status = Some(format!("Cargando {}...", artist.name));
        self.api.spawn_artist(session, artist, tx)?;
        self.artist_rx = Some(rx);
        Ok(())
    }

    fn selected_seed(&self) -> Option<(String, String)> {
        if self.current_tab == Tab::NowPlaying {
            let t = self.player.as_ref()?.current_track()?;
            return Some((t.uri.clone(), t.title.clone()));
        }
        match self.entries.get(self.cursor)? {
            Entry::Track(t) | Entry::QueueItem { track: t, .. } => Some((t.uri.clone(), t.name.clone())),
            Entry::Artist(a) => Some((a.uri.clone(), a.name.clone())),
            Entry::Album(a) => Some((a.uri.clone(), a.name.clone())),
            _ => None,
        }
    }

    fn start_radio(&mut self) -> Result<()> {
        let Some((uri, name)) = self.selected_seed() else {
            self.status = Some("Elegí un tema, artista o álbum para armar la radio.".to_string());
            return Ok(());
        };
        if uri.starts_with("spotify:episode:") {
            self.status = Some("No hay radio para episodios de podcast.".to_string());
            return Ok(());
        }
        let session = self.session()?;
        let (tx, rx) = mpsc::channel();
        library::spawn_radio(session, uri, name.clone(), tx);
        self.radio_rx = Some(rx);
        self.status = Some(format!("Armando la radio de {}...", name));
        Ok(())
    }

    fn apply_radio_result(&mut self, result: RadioResult) {
        match result {
            Ok((uri, name)) => {
                let played = self.player_mut().and_then(|p| p.play_context(&uri));
                self.status = Some(match played {
                    Ok(()) => format!("Radio de {}", name),
                    Err(e) => format!("Error: {}", e),
                });
            }
            Err(e) => {
                log::warn!("radio: {}", e);
                self.status = Some(format!("No se pudo armar la radio: {}", e));
            }
        }
    }

    fn enqueue_selected(&mut self) -> Result<()> {
        let track = match self.entries.get(self.cursor) {
            Some(Entry::Track(t)) if self.current_tab != Tab::NowPlaying => t.clone(),
            _ => {
                self.status = Some("Elegí un tema de una lista para agregarlo a la cola.".to_string());
                return Ok(());
            }
        };
        let info = crate::player::TrackInfo {
            uri: track.uri.clone(),
            title: track.name.clone(),
            artist: track.artists.clone(),
            duration_ms: track.duration_ms,
            ..Default::default()
        };
        self.player_mut()?.add_to_queue(info)?;
        self.status = Some(format!("En cola: {} - {}", track.name, track.artists));
        Ok(())
    }

    fn go_to_current(&mut self, album: bool) -> Result<()> {
        let Some(t) = self.player.as_ref().and_then(|p| p.current_track()).cloned() else {
            self.status = Some("No hay nada sonando.".to_string());
            return Ok(());
        };
        let (uri, name) = if album { (t.album_uri, t.album) } else { (t.artist_uri, t.artist) };
        if uri.is_empty() {
            self.status = Some(format!("Spotify todavía no informó el {} de este tema.", if album { "álbum" } else { "artista" }));
            return Ok(());
        }
        self.switch_tab(Tab::Search);
        self.searching = false;
        if album {
            let label = name.clone();
            self.open_context(uri, name, label)
        } else {
            let id = uri.trim_start_matches("spotify:artist:").to_string();
            let main = name.split(", ").next().unwrap_or(&name).to_string();
            self.open_artist(ArtistHit { uri, id, name: main, genres: String::new() })
        }
    }

    fn poll_gamepad(&mut self) -> bool {
        let mut keys = Vec::new();
        if let Some(rx) = &self.pad_rx {
            for ev in rx.try_iter() {
                match ev {
                    PadEvent::Press(k) => {
                        keys.push(k);
                        if matches!(k, KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right) {
                            self.pad_held = Some((k, Instant::now() + PAD_REPEAT_DELAY));
                        }
                    }
                    PadEvent::Release(k) => {
                        if self.pad_held.is_some_and(|(h, _)| h == k) {
                            self.pad_held = None;
                        }
                    }
                }
            }
        }
        if let Some((k, at)) = self.pad_held {
            if Instant::now() >= at {
                keys.push(k);
                self.pad_held = Some((k, Instant::now() + PAD_REPEAT));
            }
        }
        for k in keys {
            match self.handle_key(crossterm::event::KeyEvent::new(k, KeyModifiers::NONE)) {
                Ok(true) => return true,
                Ok(false) => {}
                Err(e) => self.status = Some(format!("Error: {}", e)),
            }
        }
        false
    }

    fn expire_status(&mut self) {
        if self.status != self.status_seen {
            self.status_seen = self.status.clone();
            self.status_since = Instant::now();
        } else if self.status.is_some() && self.status_since.elapsed() >= STATUS_TTL && !self.busy() {
            self.status = None;
            self.status_seen = None;
        }
    }

    fn busy(&self) -> bool {
        self.search_rx.is_some()
            || self.artist_rx.is_some()
            || self.radio_rx.is_some()
            || self.playlists_rx.is_some()
            || self.tracklist_rx.is_some()
            || self.liked_rx.is_some()
            || self.login_in_progress
    }

    fn update_queue_view(&mut self) {
        if self.current_tab != Tab::Queue {
            return;
        }
        let Some(player) = self.player.as_ref() else { return };
        let entries = queue_entries(&player.queue_view());
        if entries != self.entries {
            self.entries = entries;
            self.clamp_cursor();
        }
    }

    fn apply_artist_result(&mut self, result: ArtistResult) {
        match result {
            Ok(page) => {
                let name = page.artist.name.clone();
                let entries = artist_entries(page);
                self.with_view(Tab::Search, |v| {
                    let previous = std::mem::replace(&mut v.entries, entries);
                    let title = std::mem::replace(&mut v.title, name.clone());
                    v.back.push((previous, v.cursor, title));
                    v.cursor = 0;
                });
                self.status = Some(format!("{} · {} para reproducir", name, if self.osk { "A" } else { "Enter" }));
            }
            Err(e) => {
                log::warn!("no se pudo cargar el artista: {}", e);
                self.status = Some(format!("Error al cargar el artista: {}", e));
            }
        }
    }

    fn go_back(&mut self) {
        if let Some((entries, cursor, title)) = self.entries_back.pop() {
            self.entries = entries;
            self.cursor = cursor;
            self.entries_title = title;
            self.status = None;
        }
    }

    /// Lanzar la búsqueda real en segundo plano (el resultado llega por `search_rx`)
    fn search_tracks(&mut self) -> Result<()> {
        let query = self.search_input.trim().to_string();
        if query.is_empty() {
            self.status = Some("Texto de búsqueda vacío.".to_string());
            return Ok(());
        }
        let session = self.player.as_ref().and_then(|p| p.session());
        let (tx, rx) = mpsc::channel();
        self.api.spawn_search(session, query.clone(), tx)?;
        self.search_rx = Some(rx);
        self.status = Some(format!("Buscando '{}'...", query));
        Ok(())
    }

    /// Volcar el resultado de una búsqueda en la lista
    fn apply_search_result(&mut self, result: SearchResult) {
        match result {
            Ok(results) => {
                self.status = Some(if results.is_empty() {
                    format!("Sin resultados para '{}'", self.search_input.trim())
                } else {
                    format!(
                        "{} temas · {} álbumes · {} artistas · {} para elegir",
                        results.tracks.len(),
                        results.albums.len().min(MAX_ALBUMS),
                        results.artists.len().min(MAX_ARTISTS),
                        if self.osk { "A" } else { "Enter" }
                    )
                });
                let entries = search_entries(results);
                let title = format!("Resultados: {}", self.search_input.trim());
                self.with_view(Tab::Search, |v| {
                    v.cursor = v_first_selectable(&entries);
                    v.entries = entries;
                    v.title = title;
                    v.back.clear();
                });
            }
            Err(e) => {
                log::warn!("búsqueda fallida: {}", e);
                self.status = Some(format!("Error de búsqueda: {}", e));
            }
        }
    }

    fn player_mut(&mut self) -> Result<&mut PlayerManager> {
        self.player.as_mut().ok_or_else(|| anyhow::anyhow!("sin sesión de Spotify"))
    }

    fn start_search_input(&mut self) {
        self.switch_tab(Tab::Search);
        self.searching = true;
        self.show_help = false;
        self.osk_row = 0;
        self.osk_col = 0;
    }

    fn submit_search(&mut self) -> Result<()> {
        if self.search_input.trim().is_empty() {
            self.status = Some("Escribí algo para buscar.".to_string());
            return Ok(());
        }
        self.searching = false;
        self.search_tracks()
    }

    /// Teclas mientras se escribe la búsqueda
    fn handle_search_input(&mut self, key: crossterm::event::KeyEvent) -> Result<bool> {
        if self.osk {
            return self.handle_osk_key(key);
        }
        match key.code {
            KeyCode::Enter => self.submit_search()?,
            KeyCode::Esc => self.searching = false,
            KeyCode::Backspace => {
                self.search_input.pop();
            }
            KeyCode::Char(c) if !c.is_control() => self.search_input.push(c),
            _ => {}
        }
        Ok(false)
    }

    /// Teclas con el teclado en pantalla (muOS: el joystick llega como flechas/teclas)
    fn handle_osk_key(&mut self, key: crossterm::event::KeyEvent) -> Result<bool> {
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                let rows = OSK_ROWS.len() + 1;
                let old_len = osk_row_len(self.osk_row);
                self.osk_row = if key.code == KeyCode::Up {
                    (self.osk_row + rows - 1) % rows
                } else {
                    (self.osk_row + 1) % rows
                };
                self.osk_col = self.osk_col * osk_row_len(self.osk_row) / old_len;
            }
            KeyCode::Left => {
                let len = osk_row_len(self.osk_row);
                self.osk_col = (self.osk_col + len - 1) % len;
            }
            KeyCode::Right => {
                self.osk_col = (self.osk_col + 1) % osk_row_len(self.osk_row);
            }
            KeyCode::Enter => match osk_key_at(self.osk_row, self.osk_col) {
                OskKey::Char(c) => self.search_input.push(c),
                OskKey::Space => self.search_input.push(' '),
                OskKey::Backspace => {
                    self.search_input.pop();
                }
                OskKey::Search => self.submit_search()?,
                OskKey::Close => self.searching = false,
            },
            // B: borra; con el texto vacío cierra el teclado
            KeyCode::Esc | KeyCode::Backspace => {
                if self.search_input.pop().is_none() {
                    self.searching = false;
                }
            }
            KeyCode::Char(' ') => self.search_input.push(' '), // X
            KeyCode::Char('s') => self.submit_search()?,      // Y
            KeyCode::Char('q') => return Ok(true),             // Start
            _ => {}
        }
        Ok(false)
    }


    fn update_cover(&mut self) {
        let wanted = self
            .player
            .as_ref()
            .and_then(|p| p.current_track())
            .map(|t| t.cover_url.clone())
            .unwrap_or_default();
        if wanted != self.cover_url {
            self.cover_url = wanted.clone();
            self.cover_failed = false;
            self.cover = None;
            self.cover_rx = None;
            if !wanted.is_empty() {
                let (tx, rx) = mpsc::channel();
                self.cover_rx = Some(rx);
                std::thread::spawn(move || {
                    let r = fetch_cover(&wanted).map_err(|e| e.to_string());
                    let _ = tx.send((wanted, r));
                });
            }
        }

        let Some(rx) = &self.cover_rx else { return };
        let (url, result) = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.cover_rx = None;
                self.cover_failed = true;
                return;
            }
        };
        self.cover_rx = None;
        if url != self.cover_url {
            return;
        }
        match result {
            Ok(img) => self.cover = Some(PixelArt::new(img)),
            Err(e) => {
                log::warn!("no se pudo bajar la portada: {}", e);
                self.cover_failed = true;
            }
        }
    }

    /// Actualizar estado del jugador
    fn update_player_state(&mut self) {
        // Llamar a poll_events para procesar eventos del player
        if let Some(ref mut player) = self.player {
            player.poll_events();
        }
    }

}

fn fetch_cover(url: &str) -> Result<image::DynamicImage> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let bytes = rt.block_on(async {
        let resp = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?
            .get(url)
            .send()
            .await?
            .error_for_status()?;
        Ok::<_, anyhow::Error>(resp.bytes().await?)
    })?;
    Ok(image::load_from_memory(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tui_creation() {
        let config = Config::default();
        let player = crate::player::PlayerManager::new(&config).unwrap();
        let api = crate::api::SpotifyClient::new(&config);
        let tui = Tui::new(&config, Some(player), api, std::path::PathBuf::from("/tmp/spoty-test"));

        assert_eq!(tui.current_tab, Tab::NowPlaying);
        assert_eq!(tui.cursor, 0);
        assert_eq!(tui.searching, false);
        assert_eq!(tui.status, None);
    }

    #[test]
    fn test_tab_ordering() {
        let config = Config::default();
        let player = crate::player::PlayerManager::new(&config).unwrap();
        let api = crate::api::SpotifyClient::new(&config);
        let mut tui = Tui::new(&config, Some(player), api, std::path::PathBuf::from("/tmp/spoty-test"));

        assert_eq!(tui.current_tab, Tab::NowPlaying);
        tui.next_tab();
        assert_eq!(tui.current_tab, Tab::Search);
        tui.next_tab();
        assert_eq!(tui.current_tab, Tab::Playlists);
        tui.next_tab();
        assert_eq!(tui.current_tab, Tab::Liked);
        tui.next_tab();
        assert_eq!(tui.current_tab, Tab::Queue);
        tui.next_tab();
        assert_eq!(tui.current_tab, Tab::NowPlaying);
    }

    #[test]
    fn test_cursor_clamping() {
        let config = Config::default();
        let player = crate::player::PlayerManager::new(&config).unwrap();
        let api = crate::api::SpotifyClient::new(&config);
        let mut tui = Tui::new(&config, Some(player), api, std::path::PathBuf::from("/tmp/spoty-test"));

        // Lista vacía
        tui.cursor = 5;
        tui.items.clear();
        assert_eq!(tui.cursor, 5);

        // Añadir items
        tui.items.push(ListItemData {
            id: "1".to_string(),
            title: "Item 1".to_string(),
            subtitle: "Sub 1".to_string(),
        });
        tui.items.push(ListItemData {
            id: "2".to_string(),
            title: "Item 2".to_string(),
            subtitle: "Sub 2".to_string(),
        });

        // Cursor clamped al final
        tui.cursor = 100;
        tui.clamp_cursor();
        assert_eq!(tui.cursor, 1);
    }

    #[test]
    fn test_search_input_state() {
        let config = Config::default();
        let player = crate::player::PlayerManager::new(&config).unwrap();
        let api = crate::api::SpotifyClient::new(&config);
        let mut tui = Tui::new(&config, Some(player), api, std::path::PathBuf::from("/tmp/spoty-test"));

        // Comienzo en modo no searching
        assert_eq!(tui.searching, false);

        // Simular entrada de texto
        tui.search_input.push('t');
        tui.search_input.push('e');
        tui.search_input.push('s');
        tui.search_input.push('t');

        assert_eq!(tui.search_input, "test");
    }

    #[test]
    fn asciify_replaces_glyphs_and_accents() {
        let area = Rect::new(0, 0, 12, 1);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        buf.set_string(0, 0, "┌─♪ Ñandú▶★", Style::default());
        asciify(&mut buf);
        let text: String = buf.content.iter().map(|c| c.symbol()).collect();
        assert_eq!(text, "+-~ Nandu>* ");
    }

    fn osk_tui() -> Tui {
        let config = Config::default();
        let player = crate::player::PlayerManager::new(&config).unwrap();
        let api = crate::api::SpotifyClient::new(&config);
        let mut tui = Tui::new(&config, Some(player), api, std::path::PathBuf::from("/tmp/spoty-test"));
        tui.osk = true;
        tui.start_search_input();
        tui
    }

    fn press(tui: &mut Tui, code: KeyCode) -> bool {
        tui.handle_key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE)).unwrap()
    }

    #[test]
    fn osk_types_moves_and_erases() {
        let mut tui = osk_tui();
        assert_eq!(tui.current_tab, Tab::Search);
        press(&mut tui, KeyCode::Enter); // 'a'
        press(&mut tui, KeyCode::Right);
        press(&mut tui, KeyCode::Enter); // 'b'
        press(&mut tui, KeyCode::Left);
        press(&mut tui, KeyCode::Left); // wrap a 'j'
        press(&mut tui, KeyCode::Enter);
        press(&mut tui, KeyCode::Char(' '));
        assert_eq!(tui.search_input, "abj ");
        // B borra, y con texto vacío cierra el teclado
        for _ in 0..4 {
            press(&mut tui, KeyCode::Esc);
        }
        assert!(tui.searching);
        press(&mut tui, KeyCode::Esc);
        assert!(!tui.searching);
    }

    #[test]
    fn osk_action_row_maps_columns() {
        let mut tui = osk_tui();
        tui.osk_col = 9;
        press(&mut tui, KeyCode::Up); // fila de acciones, columna escalada
        assert_eq!(tui.osk_row, OSK_ROWS.len());
        assert_eq!(osk_key_at(tui.osk_row, tui.osk_col), OskKey::Close);
        press(&mut tui, KeyCode::Down); // vuelve a la primera fila
        assert_eq!(tui.osk_row, 0);
        assert_eq!(tui.osk_col, 7);
        // Salir desde el teclado
        tui.osk_row = OSK_ROWS.len();
        tui.osk_col = 3;
        press(&mut tui, KeyCode::Enter);
        assert!(!tui.searching);
    }

    #[test]
    fn osk_ignores_mapped_letters_and_empty_search() {
        let mut tui = osk_tui();
        press(&mut tui, KeyCode::Char('n'));
        press(&mut tui, KeyCode::Char('s')); // Y con texto vacío no busca
        assert_eq!(tui.search_input, "");
        assert!(tui.searching);
        assert!(tui.search_rx.is_none());
    }

    #[test]
    fn search_result_fills_list() {
        let mut tui = osk_tui();
        tui.apply_search_result(Ok(SearchResults {
            tracks: vec![TrackHit {
                uri: "spotify:track:x".into(),
                name: "Tema".into(),
                artists: "Banda".into(),
                duration_ms: 1,
            }],
            ..Default::default()
        }));
        assert_eq!(tui.entries.len(), 2);
        assert_eq!(tui.cursor, 1);
        assert!(matches!(&tui.entries[1], Entry::Track(t) if t.uri == "spotify:track:x"));
        tui.apply_search_result(Err("boom".into()));
        assert!(tui.status.as_deref().unwrap().contains("boom"));
    }

    fn artist(name: &str) -> ArtistHit {
        ArtistHit { uri: format!("spotify:artist:{}", name), id: name.into(), name: name.into(), genres: String::new() }
    }

    fn album(name: &str) -> AlbumHit {
        AlbumHit { uri: format!("spotify:album:{}", name), name: name.into(), artists: "B".into(), year: "2000".into(), total_tracks: 10 }
    }

    #[test]
    fn search_groups_sections_and_cursor_skips_headers() {
        let mut tui = osk_tui();
        tui.searching = false;
        tui.apply_search_result(Ok(SearchResults {
            tracks: vec![],
            albums: (0..7).map(|i| album(&i.to_string())).collect(),
            artists: vec![artist("a"), artist("b")],
            ..Default::default()
        }));
        assert_eq!(tui.entries[0], Entry::Header("Artistas".into()));
        assert_eq!(tui.entries.len(), 1 + 2 + 1 + MAX_ALBUMS);
        assert_eq!(tui.cursor, 1);
        tui.move_cursor(true);
        assert_eq!(tui.cursor, 2);
        tui.move_cursor(true);
        assert_eq!(tui.cursor, 4);
        tui.move_cursor(false);
        assert_eq!(tui.cursor, 2);
        tui.cursor = 1;
        tui.move_cursor(false);
        assert_eq!(tui.cursor, 1);
    }

    #[test]
    fn artist_page_pushes_and_back_restores() {
        let mut tui = osk_tui();
        tui.searching = false;
        tui.apply_search_result(Ok(SearchResults { artists: vec![artist("a")], ..Default::default() }));
        let before = tui.entries.clone();
        tui.apply_artist_result(Ok(ArtistPage { artist: artist("a"), top_tracks: vec![], albums: vec![album("x")] }));
        assert!(matches!(&tui.entries[0], Entry::PlayContext { uri, .. } if uri == "spotify:artist:a"));
        assert_eq!(tui.entries_title, "a");
        press(&mut tui, KeyCode::Esc);
        assert_eq!(tui.entries, before);
        assert!(tui.entries_back.is_empty());
    }

    fn summary(name: &str) -> PlaylistSummary {
        PlaylistSummary { uri: format!("spotify:playlist:{}", name), name: name.into(), length: 3, owner: String::new() }
    }

    #[test]
    fn tabs_keep_their_own_lists() {
        let mut tui = osk_tui();
        tui.searching = false;
        tui.apply_search_result(Ok(SearchResults { artists: vec![artist("a")], ..Default::default() }));
        tui.apply_playlists_result(Ok(vec![summary("p1"), summary("p2")]));
        assert_eq!(tui.current_tab, Tab::Search);
        assert_eq!(tui.entries.len(), 2);
        tui.next_tab();
        assert_eq!(tui.current_tab, Tab::Playlists);
        assert_eq!(tui.entries_title, "Playlists (2)");
        assert!(matches!(&tui.entries[1], Entry::Playlist(p) if p.name == "p2"));
        tui.move_cursor(true);
        assert_eq!(tui.cursor, 1);
        tui.next_tab();
        tui.next_tab();
        tui.next_tab();
        tui.next_tab();
        assert_eq!(tui.current_tab, Tab::Search);
        assert!(matches!(&tui.entries[1], Entry::Artist(_)));
        tui.next_tab();
        assert_eq!(tui.cursor, 1);
    }

    #[test]
    fn playlist_tracks_push_page_and_liked_replaces_root() {
        let mut tui = osk_tui();
        tui.searching = false;
        tui.switch_tab(Tab::Playlists);
        tui.apply_playlists_result(Ok(vec![summary("p1")]));
        let track = TrackHit { uri: "spotify:track:t".into(), name: "T".into(), artists: "B".into(), duration_ms: 1 };
        tui.apply_tracklist_result(Tab::Playlists, Ok(TrackList { uri: "spotify:playlist:p1".into(), name: "p1".into(), tracks: vec![track.clone()] }));
        assert_eq!(tui.entries_title, "p1");
        assert!(matches!(&tui.entries[0], Entry::PlayContext { uri, .. } if uri == "spotify:playlist:p1"));
        assert_eq!(tui.entries[1], Entry::Header("Temas (1)".into()));
        press(&mut tui, KeyCode::Esc);
        assert_eq!(tui.entries_title, "Playlists (1)");

        tui.apply_tracklist_result(Tab::Liked, Ok(TrackList { uri: "spotify:user:u:collection".into(), name: "Liked Songs".into(), tracks: vec![track] }));
        assert_eq!(tui.entries_title, "Playlists (1)");
        tui.switch_tab(Tab::Liked);
        assert_eq!(tui.entries_title, "Liked Songs");
        assert!(tui.entries_back.is_empty());
        assert_eq!(tui.entries.len(), 3);
    }

    #[test]
    fn search_adds_podcast_sections() {
        let mut tui = osk_tui();
        tui.searching = false;
        let ep = TrackHit { uri: "spotify:episode:e".into(), name: "Ep".into(), artists: "2026-01-01".into(), duration_ms: 1 };
        tui.apply_search_result(Ok(SearchResults {
            shows: (0..5).map(|i| ShowHit { uri: format!("spotify:show:{}", i), name: "P".into(), publisher: String::new() }).collect(),
            episodes: vec![ep.clone()],
            ..Default::default()
        }));
        assert_eq!(tui.entries[0], Entry::Header("Podcasts".into()));
        assert_eq!(tui.entries.len(), 1 + MAX_SHOWS + 1 + 1);
        assert_eq!(tui.entries.last(), Some(&Entry::Track(ep)));
    }

    #[test]
    fn queue_tab_mirrors_local_queue_and_enqueue_inserts_in_order() {
        let config = Config::default();
        let mut player = crate::player::PlayerManager::new(&config).unwrap();
        let t = |n: &str| crate::player::TrackInfo { uri: format!("spotify:track:{}", n), title: n.into(), ..Default::default() };
        player.debug_set_local_queue(vec![t("a"), t("b"), t("c")], 0);
        player.add_to_queue(t("x")).unwrap();
        player.add_to_queue(t("y")).unwrap();
        let titles: Vec<String> = player.queue_view().into_iter().map(|t| t.title).collect();
        assert_eq!(titles, vec!["x", "y", "b", "c"]);

        let api = crate::api::SpotifyClient::new(&config);
        let mut tui = Tui::new(&config, Some(player), api, std::path::PathBuf::from("/tmp/spoty-test"));
        tui.switch_tab(Tab::Queue);
        tui.update_queue_view();
        assert_eq!(tui.entries.len(), 4);
        assert!(matches!(&tui.entries[0], Entry::QueueItem { index: 0, track } if track.name == "x"));
    }

    #[test]
    fn status_expires_after_ttl() {
        let mut tui = osk_tui();
        tui.status = Some("▶ Motivos - Los del Fuego".into());
        tui.expire_status();
        assert!(tui.status.is_some());
        tui.status_since = Instant::now() - STATUS_TTL;
        tui.expire_status();
        assert!(tui.status.is_none());
        tui.status = Some("otro".into());
        tui.expire_status();
        assert_eq!(tui.status.as_deref(), Some("otro"));
    }
}

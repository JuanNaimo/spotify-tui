use crate::config::Config;
use crate::player::PlayerManager;
use crate::api::{SearchResult, SpotifyClient, TrackHit};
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
#[derive(Debug, Clone, PartialEq, Copy)]
pub enum Tab {
    Search,
    Playlists,
    Liked,
    NowPlaying,
}

/// Elemento de lista para UI
#[derive(Debug, Clone)]
pub struct ListItemData {
    pub id: String,
    pub title: String,
    pub subtitle: String,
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
    /// Resultados de la última búsqueda (para armar la cola)
    search_hits: Vec<TrackHit>,
    /// Teclado en pantalla (muOS, sin teclado físico)
    osk: bool,
    osk_row: usize,
    osk_col: usize,
}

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
            search_hits: Vec::new(),
            osk: osk_enabled(),
            osk_row: 0,
            osk_col: 0,
        }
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

        let backend = CrosstermBackend::new(io::stdout());
        let mut terminal = Terminal::new(backend)?;

        // Limpiar pantalla
        terminal.clear()?;

        let tick_rate = Duration::from_millis(100);

        if self.mode == TuiMode::Login {
            self.start_login_listeners();
        }

        loop {
            // Renderizar
            terminal.draw(|f| self.draw(f))?;

            // Verificar eventos (única lectura, sin descartar nada)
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
                        let _ = terminal.resize(Rect::new(0, 0, width, height));
                    }
                    _ => {}
                }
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

            // Actualizar progreso de la pista
            self.update_player_state();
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

        // Layout principal
        let chunks = Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(0), Constraint::Length(1)].as_ref())
            .split(area);

        // Barra de pestañas
        let tabs = Tabs::default()
            .titles(vec!["Buscar", "Playlists", "Liked", "Now Playing"])
            .select(self.current_tab.clone() as usize)
            .style(Style::default().fg(ratatui::prelude::Color::Cyan))
            .highlight_style(Style::default()
                .fg(ratatui::prelude::Color::White)
                .add_modifier(Modifier::BOLD));

        frame.render_widget(tabs, chunks[0]);

        // Contenido principal
        match self.current_tab {
            Tab::Search => self.draw_search(frame, chunks[1]),
            Tab::Playlists => self.draw_list(frame, chunks[1], "Playlists"),
            Tab::Liked => self.draw_list(frame, chunks[1], "Liked Songs"),
            Tab::NowPlaying => self.draw_now_playing(frame, chunks[1]),
        }

        // Mostrar ayuda si está activa
        if self.show_help {
            self.draw_help(frame);
        }

        // Footer con estado
        let default_hint = if self.osk {
            "Y: buscar | A: reproducir | X: play/pausa | L1/R1: ant/sig | ←/→: vol | Select: pestaña | Start: salir"
        } else {
            "q: salir | s o /: buscar | ?: ayuda | ↑/↓: mover | Enter: reproducir | Espacio: play/pausa | n/p: sig/ant | ←/→ +/-: volumen | Tab: pestaña"
        };
        let status_text = self.status.as_deref().unwrap_or(default_hint);
        let status_widget = Paragraph::new(status_text)
            .style(Style::default().fg(ratatui::prelude::Color::Gray));
        frame.render_widget(status_widget, chunks[2]);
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
        if let Some(ref status) = self.status {
            lines.push(ratatui::text::Line::styled(status.clone(), Style::default().fg(Color::Red)));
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

        // Lista de resultados
        let items: Vec<ListItem> = self.items.iter()
            .map(|item| ListItem::new(format!("{} - {}", item.title, item.subtitle)))
            .collect();
        let mut list_state = ListState::default();
        if !self.items.is_empty() {
            list_state.select(Some(self.cursor));
        }
        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title("Resultados"))
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(list, chunks[1], &mut list_state);

        if !show_osk {
            return;
        }

        // Teclado en pantalla
        let normal = Style::default().fg(Color::White);
        let selected = Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD);
        let style_for = |row: usize, col: usize| if row == self.osk_row && col == self.osk_col { selected } else { normal };
        let mut lines: Vec<Line> = OSK_ROWS
            .iter()
            .enumerate()
            .map(|(r, chars)| {
                Line::from(chars.chars().enumerate().map(|(c, ch)| Span::styled(format!(" {} ", ch), style_for(r, c))).collect::<Vec<_>>())
            })
            .collect();
        let action_row = OSK_ROWS.len();
        lines.push(Line::from(
            OSK_ACTIONS
                .iter()
                .enumerate()
                .flat_map(|(c, (_, label))| [Span::styled(format!(" {} ", label), style_for(action_row, c)), Span::raw(" ")])
                .collect::<Vec<_>>(),
        ));
        let osk = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title("A: tecla  B: borrar  X: espacio  Y: buscar"),
        );
        frame.render_widget(osk, chunks[2]);
    }

    /// Dibujar lista genérica
    fn draw_list(&self, frame: &mut Frame, area: ratatui::prelude::Rect, title: &str) {
        let items: Vec<ListItem> = self.items.iter()
            .map(|item| {
                let line1 = format!("{} - {}", item.title, item.subtitle);
                ListItem::new(line1)
            })
            .collect();

        // Crear ListState para controlar el cursor
        let mut list_state = ListState::default();
        list_state.select(Some(self.cursor));

        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title(title))
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED));

        frame.render_stateful_widget(list, area, &mut list_state);
    }

    /// Dibujar Now Playing
    fn draw_now_playing(&self, frame: &mut Frame, area: ratatui::prelude::Rect) {
        let chunks = Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints([Constraint::Length(6), Constraint::Length(3), Constraint::Min(0)].as_ref())
            .split(area);

        // Información de la pista
        if let Some(track) = self.player.as_ref().and_then(|p| p.current_track()) {
            let info = format!(
                " {}\\n {}",
                track.title, track.artist
            );
            let info_widget = Paragraph::new(info)
                .style(Style::default().fg(ratatui::prelude::Color::Cyan));
            frame.render_widget(info_widget, chunks[0]);

            // Barra de progreso
            let progress = if track.duration_ms > 0 {
                let position = self.player.as_ref().unwrap().position() as i64;
                let duration = track.duration_ms as i64;
                // Clamp ratio a 0.0..=1.0
                if position <= 0 {
                    0.0
                } else if position >= duration {
                    1.0
                } else {
                    position as f64 / duration as f64
                }
            } else {
                0.0
            };

            let gauge = Gauge::default()
                .block(Block::default().title("Progreso"))
                .ratio(progress)
                .style(Style::default().fg(ratatui::prelude::Color::Green));

            frame.render_widget(gauge, chunks[1]);

            // Tiempo
            let elapsed_sec = self.player.as_ref().unwrap().position() / 1000;
            let total_sec = track.duration_ms / 1000;
            let time_widget = Paragraph::new(format!(
                " {:02}:{:02} / {:02}:{:02}",
                elapsed_sec / 60,
                elapsed_sec % 60,
                total_sec / 60,
                total_sec % 60
            ))
            .style(Style::default().fg(ratatui::prelude::Color::Gray));
            frame.render_widget(time_widget, chunks[2]);
        } else {
            let widget = Paragraph::new("No hay pista reproducida")
                .style(Style::default().fg(ratatui::prelude::Color::Gray));
            frame.render_widget(widget, chunks[0]);
        }

        // Controles
        let controls = format!(
            " Estado: {:?} | Volumen: {}% | Posición: {}s",
            self.player.as_ref().unwrap().state(),
            self.player.as_ref().unwrap().volume_pct(),
            self.player.as_ref().unwrap().position() / 1000
        );
        let controls_widget = Paragraph::new(controls)
            .style(Style::default().fg(ratatui::prelude::Color::Magenta));
        frame.render_widget(controls_widget, area);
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
            "  < >     : Seek",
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
        if self.items.is_empty() {
            self.cursor = 0;
        } else if self.cursor >= self.items.len() {
            self.cursor = self.items.len() - 1;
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
            KeyCode::Esc => self.show_help = false,
            KeyCode::Char('?') if self.current_tab == Tab::Search => self.start_search_input(),
            KeyCode::Char('?') => self.show_help = !self.show_help,
            KeyCode::Char('s') | KeyCode::Char('/') => self.start_search_input(),
            KeyCode::Char('j') | KeyCode::Down => {
                self.cursor = self.cursor.saturating_add(1).min(self.items.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.cursor = self.cursor.saturating_sub(1);
            }
            KeyCode::Char(' ') => self.player_mut()?.toggle_playback()?,
            KeyCode::Char('n') => self.player_mut()?.next()?,
            KeyCode::Char('p') => self.player_mut()?.prev()?,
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
                let pos = p.position().saturating_sub(5000);
                p.seek(pos)?;
            }
            KeyCode::Char('>') => {
                let p = self.player_mut()?;
                let pos = p.position().saturating_add(5000);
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
        self.current_tab = match self.current_tab {
            Tab::Search => Tab::Playlists,
            Tab::Playlists => Tab::Liked,
            Tab::Liked => Tab::NowPlaying,
            Tab::NowPlaying => Tab::Search,
        };
        self.cursor = 0;
        self.searching = false;
        self.search_input.clear();
    }

    /// Seleccionar elemento actual
    fn select_item(&mut self) -> Result<()> {
        self.clamp_cursor();
        if self.items.is_empty() {
            self.status = Some("Lista vacía. Busca algo primero.".to_string());
            return Ok(());
        }

        if self.current_tab == Tab::Search && self.search_hits.len() == self.items.len() {
            let pos = self.cursor;
            let queue: Vec<crate::player::TrackInfo> = self
                .search_hits
                .iter()
                .map(|h| crate::player::TrackInfo {
                    uri: h.uri.clone(),
                    title: h.name.clone(),
                    artist: h.artists.clone(),
                    duration_ms: h.duration_ms,
                })
                .collect();
            let label = format!("▶ {} - {}", queue[pos].title, queue[pos].artist);
            self.player_mut()?.play_queue(queue, pos)?;
            self.status = Some(label);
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
            Ok(hits) => {
                self.status = Some(if hits.is_empty() {
                    format!("Sin resultados para '{}'", self.search_input.trim())
                } else {
                    format!("{} resultados · {} para reproducir", hits.len(), if self.osk { "A" } else { "Enter" })
                });
                self.items = hits
                    .iter()
                    .map(|h| ListItemData { id: h.uri.clone(), title: h.name.clone(), subtitle: h.artists.clone() })
                    .collect();
                self.search_hits = hits;
                self.cursor = 0;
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
        self.current_tab = Tab::Search;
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

    /// Teclas con el teclado en pantalla (muOS: el joystick llega como flechas/teclas vía gptokeyb)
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


    /// Actualizar estado del jugador
    fn update_player_state(&mut self) {
        // Llamar a poll_events para procesar eventos del player
        if let Some(ref mut player) = self.player {
            player.poll_events();
        }
    }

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
        tui.apply_search_result(Ok(vec![TrackHit {
            uri: "spotify:track:x".into(),
            name: "Tema".into(),
            artists: "Banda".into(),
            duration_ms: 1,
        }]));
        assert_eq!(tui.items.len(), 1);
        assert_eq!(tui.items[0].id, "spotify:track:x");
        tui.apply_search_result(Err("boom".into()));
        assert!(tui.status.as_deref().unwrap().contains("boom"));
    }
}

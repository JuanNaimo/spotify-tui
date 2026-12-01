use crate::config::Config;
use anyhow::Result;
use librespot::core::authentication::Credentials;
use librespot::core::cache::Cache;
use librespot::core::config::SessionConfig;
use librespot::core::session::Session;
use librespot::core::spotify_uri::SpotifyUri;
use librespot::playback::audio_backend;
use librespot::playback::config::{Bitrate, AudioFormat, PlayerConfig};
use librespot::playback::player::{Player, PlayerEvent, PlayerEventChannel};
use std::io::Write;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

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
}

/// Volumen compartido entre el reproductor y la TUI.
/// El mixer consulta `attenuation_factor()` en cada chunk de audio.
pub struct SharedVolume(Arc<AtomicU16>); // 0..=65535

impl SharedVolume {
    pub fn new(initial: u16) -> Self {
        Self(Arc::new(AtomicU16::new(initial)))
    }
    pub fn set(&self, volume: u16) {
        self.0.store(volume.clamp(0, 65535), Ordering::Relaxed);
    }
    pub fn get(&self) -> u16 {
        self.0.load(Ordering::Relaxed)
    }
    pub fn getter(&self) -> VolumeGetterImpl {
        VolumeGetterImpl(self.0.clone())
    }
}

pub struct VolumeGetterImpl(Arc<AtomicU16>);
impl librespot::playback::mixer::VolumeGetter for VolumeGetterImpl {
    fn attenuation_factor(&self) -> f64 {
        self.0.load(Ordering::Relaxed) as f64 / 65535.0
    }
}

/// El jugador principal que maneja librespot
pub struct PlayerManager {
    connected: bool,
    player: Option<Arc<Player>>,
    event_rx: Option<std::sync::mpsc::Receiver<PlayerEvent>>,
    state: PlayerState,
    current_track: Option<TrackInfo>,
    /// Cola local: (uri, título, artista, duración)
    queue: Vec<TrackInfo>,
    queue_pos: usize,
    volume: SharedVolume,
    config: Config,
    /// Sesión de librespot (para pedir tokens de la Web API)
    session: Option<Session>,
}

impl PlayerManager {
    /// Crear nuevo PlayerManager
    pub fn new(config: &Config) -> Result<Self> {
        Ok(Self {
            connected: false,
            player: None,
            event_rx: None,
            state: PlayerState::Stopped,
            current_track: None,
            queue: Vec::new(),
            queue_pos: 0,
            volume: SharedVolume::new((config.initial_volume.min(100) as u16 * 655) .clamp(0, 65535)),
            config: config.clone(),
            session: None,
        })
    }

    /// Iniciar sesión con credenciales
    pub fn login(&mut self, credentials: Credentials, cache_dir: &std::path::Path) -> Result<()> {
        // Mismo layout de cache que auth.rs para que vean los mismos tokens
        let cache = Cache::new(
            Some(cache_dir.join("cache")),
            Some(cache_dir.join("credentials")),
            None,
            None,
        )?;

        let session_config = SessionConfig {
            // Mismo device_id que el anuncio de Spotify Connect (login.rs)
            device_id: crate::login::device_id(&self.config.device_name),
            ..SessionConfig::default()
        };
        let alsa_device = self.config.alsa_device.clone();
        let player_config = PlayerConfig {
            bitrate: match self.config.bitrate {
                96 => Bitrate::Bitrate96,
                160 => Bitrate::Bitrate160,
                _ => Bitrate::Bitrate320,
            },
            ..Default::default()
        };

        let (player_tx, player_rx) = std::sync::mpsc::channel::<Result<(Arc<Player>, PlayerEventChannel, Session)>>();
        let vol_getter = self.volume.getter();

        // Crear un hilo dedicado con su propio runtime que vive mientras el proceso
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = player_tx.send(Err(anyhow::anyhow!(format!("Failed to build runtime: {}", e))));
                    return;
                }
            };

            let result = rt.block_on(async move {
                let session = Session::new(session_config, Some(cache));
                // store_credentials=true para persistir tokens reusables (no la contraseña)
                session.connect(credentials, true).await?;
                Ok(session)
            });

            let session = match result {
                Ok(s) => s,
                Err(e) => {
                    let _ = player_tx.send(Err(e));
                    return;
                }
            };

            let backend = match audio_backend::find(Some("alsa".to_string())) {
                Some(b) => b,
                None => {
                    let _ = player_tx.send(Err(anyhow::anyhow!("backend ALSA no encontrado")));
                    return;
                }
            };
            let device: Option<String> = Some(alsa_device);

            let player = Player::new(
                player_config,
                session.clone(),
                Box::new(vol_getter),
                move || backend(device, AudioFormat::default()),
            );

            let channel: PlayerEventChannel = player.get_player_event_channel();
            let _ = player_tx.send(Ok((player, channel, session)));

            // Seguir corriendo el runtime: la sesión de librespot lanza sus tareas
            // (keepalive, mercury, búsquedas de la Web API) sobre este runtime y un
            // runtime current_thread solo avanza dentro de block_on.
            rt.block_on(std::future::pending::<()>());
        });

        // Esperar el resultado del hilo
        let (player, channel, session) = match player_rx.recv()? {
            Ok((p, ch, s)) => (p, ch, s),
            Err(e) => return Err(e),
        };

        // Canal de eventos del player (posiciones, cambios de pista)
        let (event_tx, event_rx) = std::sync::mpsc::channel::<PlayerEvent>();
        std::thread::spawn(move || {
            let mut channel = channel;
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(_) => return,
            };
            rt.block_on(async move {
                loop {
                    match channel.recv().await {
                        Some(ev) => {
                            if event_tx.send(ev).is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            });
        });
        self.event_rx = Some(event_rx);

        self.connected = true;
        self.player = Some(player);
        self.session = Some(session);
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

    fn uri_of(&self, info: &TrackInfo) -> Result<SpotifyUri> {
        SpotifyUri::from_uri(&info.uri).map_err(|e| anyhow::anyhow!("URI inválido: {}", e))
    }

    /// Reproducir una pista por URI, con metadata opcional conocida
    pub fn play_uri(&mut self, uri: &str, title: Option<String>, artist: Option<String>, duration_ms: u32) -> Result<()> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Player no inicializado. Llamar a login() primero"))?;
        let info = TrackInfo {
            uri: uri.to_string(),
            title: title.unwrap_or_default(),
            artist: artist.unwrap_or_default(),
            duration_ms,
        };
        let spotify_uri = self.uri_of(&info)?;
        player.load(spotify_uri, true, 0);
        self.state = PlayerState::Playing;
        self.current_track = Some(info);
        Ok(())
    }

    /// Poner cola local para next/prev
    pub fn set_queue(&mut self, tracks: Vec<TrackInfo>) {
        self.queue = tracks;
        self.queue_pos = 0;
    }

    fn play_from_queue(&mut self, pos: usize) -> Result<()> {
        let player = self
            .player
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Player no inicializado"))?;
        if pos >= self.queue.len() {
            anyhow::bail!("Fin de la cola");
        }
        let info = self.queue[pos].clone();
        let spotify_uri = self.uri_of(&info)?;
        player.load(spotify_uri, true, 0);
        self.queue_pos = pos;
        self.state = PlayerState::Playing;
        self.current_track = Some(info);
        Ok(())
    }

    /// Reproducir/Reanudar
    pub fn play(&mut self) -> Result<()> {
        self.player
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Player no inicializado"))?
            .play();
        self.state = PlayerState::Playing;
        Ok(())
    }

    /// Pausar
    pub fn pause(&mut self) -> Result<()> {
        self.player
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Player no inicializado"))?
            .pause();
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
        self.play_from_queue(self.queue_pos + 1)
    }

    /// Pista anterior
    pub fn prev(&mut self) -> Result<()> {
        if self.queue_pos > 0 {
            self.play_from_queue(self.queue_pos - 1)
        } else {
            Ok(())
        }
    }

    /// Ajustar volumen (0-65535)
    pub fn set_volume(&mut self, volume: u16) -> Result<()> {
        self.volume.set(volume);
        Ok(())
    }

    /// Volumen en escala 0-100
    pub fn set_volume_pct(&mut self, pct: u32) -> Result<()> {
        self.set_volume((pct.min(100) * 655) as u16)
    }

    /// Buscar (seek) en la pista (ms)
    pub fn seek(&mut self, position_ms: u32) -> Result<()> {
        self.player
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Player no inicializado"))?
            .seek(position_ms);
        Ok(())
    }

    /// Procesar eventos pendientes del player (llamar en el loop de la TUI)
    pub fn poll_events(&mut self) {
        let Some(rx) = self.event_rx.take() else { return };
        for ev in rx.try_iter() {
            match ev {
                PlayerEvent::Playing { track_id, .. } => {
                    self.state = PlayerState::Playing;
                    if let Some(info) = &mut self.current_track {
                        info.uri = track_id.to_uri().unwrap_or_default();
                    }
                }
                PlayerEvent::Paused { .. } => self.state = PlayerState::Paused,
                PlayerEvent::Stopped { .. } | PlayerEvent::EndOfTrack { .. } => {
                    // Avanzar a la siguiente pista de la cola local
                    if self.queue_pos + 1 < self.queue.len() {
                        let _ = self.play_from_queue(self.queue_pos + 1);
                    } else {
                        self.state = PlayerState::Stopped;
                    }
                }
                _ => {}
            }
        }
        self.event_rx = Some(rx);
    }

    /// Obtener estado actual
    pub fn state(&self) -> PlayerState {
        self.state
    }

    /// Obtener volumen actual (0-100)
    pub fn volume_pct(&self) -> u32 {
        (self.volume.get() / 655) as u32
    }

    /// Posición actual en ms: estimada a partir de eventos recibidos
    pub fn position(&self) -> u32 {
        0 // estimación no crítica para la TUI v0.1
    }

    /// Duración total en ms
    pub fn duration(&self) -> u32 {
        self.current_track
            .as_ref()
            .map(|t| t.duration_ms)
            .unwrap_or(0)
    }

    /// Obtener información de la pista actual
    pub fn current_track(&self) -> Option<&TrackInfo> {
        self.current_track.as_ref()
    }

    /// Verificar si hay una sesión activa
    pub fn is_connected(&self) -> bool {
        self.connected && self.player.is_some()
    }
}

impl Drop for PlayerManager {
    fn drop(&mut self) {
        if let Some(player) = self.player.take() {
            player.stop();
        }
        let _ = std::io::stdout().flush();
    }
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
    fn test_volume_bounds() {
        let config = crate::config::Config::default();
        let mut player = PlayerManager::new(&config).unwrap();

        player.set_volume_pct(150).unwrap();
        assert_eq!(player.volume_pct(), 100);

        player.set_volume_pct(0).unwrap();
        assert_eq!(player.volume_pct(), 0);
    }
}

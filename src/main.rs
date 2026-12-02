mod ansi;
mod config;
mod gamepad;
mod auth;
mod pixelart;
mod player;
mod soloist;
mod api;
mod library;
mod login;
mod lyrics;
mod tui;

use anyhow::Result;
use clap::Parser;
use log::info;
use std::fs;

/// spoty-tui: Cliente TUI para Spotify usando librespot
#[derive(Parser, Debug)]
#[command(name = "spoty-tui")]
#[command(about = "Un cliente de Spotify para terminal")]
struct Args {
    /// Directorio de configuración (sobrescribe SPOTY_CONFIG_DIR)
    #[arg(short, long)]
    config_dir: Option<String>,
}


#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    if let Some(dir) = &args.config_dir {
        std::env::set_var("SPOTY_CONFIG_DIR", dir);
    }

    // Configurar logging
    let config_dir = config::config_dir()?;
    let log_path = config_dir.join("spoty-tui.log");

    // Asegurar que el directorio de logs existe
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }

    // Iniciar logger a archivo
    let log_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    simple_logger(log_file);

    info!("spoty-tui iniciando...");

    // Cargar configuración
    let (config, config_error) = match config::load_config() {
        Ok(c) => (c, None),
        Err(e) => {
            log::error!("config.toml inválido: {:#}", e);
            (config::Config::default(), Some(format!("Error en config.toml: {:#}", e)))
        }
    };
    // No loguear el config completo porque contiene client_secret en plaintext
    
    // Crear auth manager
    let mut auth = auth::AuthManager::new()?;
    
    // Login 100% dentro de la TUI:
    // - con credenciales cacheadas -> la TUI inicia sesión en segundo plano
    // - sin credenciales -> la TUI arranca en modo Login
    let cached = auth.load_cached_credentials()?;

    if cached.is_some() {
        info!("Credenciales cacheadas: la TUI inicia sesión en segundo plano");
    } else {
        info!("Sin credenciales cacheadas: la TUI mostrará la pantalla de login");
    }

    info!("Audio configurado en dispositivo: {}", config.alsa_device);

    // Crear cliente API
    // La búsqueda usa el token de la sesión de librespot; client_id/secret es opcional
    let api = api::SpotifyClient::new(&config);
    if api.has_client_creds() {
        info!("Web API: client credentials configuradas como respaldo");
    }

    // Crear y ejecutar TUI
    let mut tui = tui::Tui::new(&config, None, api, config_dir.clone());
    if let Some(msg) = config_error {
        tui.set_config_error(msg);
    }
    watch_shutdown_signals();
    if let Some(credentials) = cached {
        tui.login_with(credentials);
    }

    // Verificar tamaño mínimo de terminal
    let size = term_size::dimensions().unwrap_or((80, 24));
    if size.0 < 40 || size.1 < 12 {
        eprintln!("Advertencia: El terminal es pequeño ({}x{}).", size.0, size.1);
        eprintln!("Recomendado: mínimo 40x12 para una buena experiencia.");
    }

    // Ejecutar TUI
    tui.run()?;

    info!("spoty-tui terminando...");

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_args_default() {
        let args = Args::parse_from(["spoty-tui"]);
        assert!(args.config_dir.is_none());
    }

    #[test]
    fn test_args_with_config_dir() {
        let args = Args::parse_from(["spoty-tui", "--config-dir", "/tmp/test"]);
        assert_eq!(args.config_dir, Some("/tmp/test".to_string()));
    }
}

#[cfg(unix)]
fn watch_shutdown_signals() {
    use tokio::signal::unix::{signal, SignalKind};
    for kind in [SignalKind::terminate(), SignalKind::hangup()] {
        if let Ok(mut sig) = signal(kind) {
            tokio::spawn(async move {
                sig.recv().await;
                tui::SHUTDOWN.store(true, std::sync::atomic::Ordering::Relaxed);
            });
        }
    }
}

#[cfg(not(unix))]
fn watch_shutdown_signals() {}

/// Logger mínimo que escribe al archivo de log (stdout pertenece a la TUI)
fn simple_logger(file: std::fs::File) {
    use std::io::Write;
    use std::sync::Mutex;
    struct FileLogger(Mutex<std::fs::File>);
    impl log::Log for FileLogger {
        fn enabled(&self, m: &log::Metadata) -> bool { m.level() <= log::Level::Debug }
        fn log(&self, r: &log::Record) {
            if !self.enabled(r.metadata()) { return; }
            if let Ok(mut f) = self.0.lock() {
                let _ = writeln!(f, "[{}] {} - {}", r.level(), r.target(), r.args());
            }
        }
        fn flush(&self) {}
    }
    log::set_boxed_logger(Box::new(FileLogger(Mutex::new(file)))).ok();
    log::set_max_level(log::LevelFilter::Debug);
}

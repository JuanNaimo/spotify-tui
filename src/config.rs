use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::PathBuf;

/// Configuración de la aplicación spoty-tui
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub device_name: String,
    pub bitrate: u32,
    pub alsa_device: String,
    pub initial_volume: u32,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    #[serde(default)]
    pub soloist_bin: Option<String>,
    #[serde(default)]
    pub soloist_api_key: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device_name: "spoty-tui".to_string(),
            bitrate: 320,
            // Leer SPOTY_ALSA_DEVICE si está seteado, sino "default"
            alsa_device: env::var("SPOTY_ALSA_DEVICE").unwrap_or_else(|_| "default".to_string()),
            initial_volume: 50,
            client_id: None,
            client_secret: None,
            soloist_bin: None,
            soloist_api_key: None,
        }
    }
}

/// Directorio de configuración (respecta SPOTY_CONFIG_DIR o usa XDG)
pub fn config_dir() -> Result<PathBuf> {
    if let Ok(dir) = env::var("SPOTY_CONFIG_DIR") {
        let path = PathBuf::from(dir);
        fs::create_dir_all(&path)?;
        Ok(path)
    } else {
        // Usar XDG por defecto (estándar Unix)
        let home = env::var("HOME").unwrap_or_else(|_| "/root".to_string());
        let path = PathBuf::from(home).join(".config").join("spoty-tui");
        fs::create_dir_all(&path)?;
        Ok(path)
    }
}

/// Ruta al archivo de credenciales (para librespot FileCache)
pub fn credentials_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("credentials.json"))
}

/// Ruta al archivo de configuración
pub fn config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.toml"))
}

/// Cargar configuración desde config.toml o usar valores por defecto
pub fn load_config() -> Result<Config> {
    let path = config_path()?;
    
    // Intentar cargar desde archivo
    if path.exists() {
        let content = fs::read_to_string(&path)?;
        let config: Config = toml::from_str(&content)?;
        return Ok(config);
    }
    
    // Si no existe, crear con valores por defecto
    let config = Config::default();
    save_config(&config)?;
    Ok(config)
}

/// Guardar configuración en config.toml
pub fn save_config(config: &Config) -> Result<()> {
    let path = config_path()?;
    let content = toml::to_string_pretty(config)?;
    fs::write(&path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_default() {
        let config = Config::default();
        assert_eq!(config.device_name, "spoty-tui");
        assert_eq!(config.bitrate, 320);
        assert_eq!(config.alsa_device, "default");
        assert_eq!(config.initial_volume, 50);
        assert!(config.client_id.is_none());
        assert!(config.client_secret.is_none());
    }

    #[test]
    fn test_config_serialization() {
        let config = Config {
            device_name: "test-device".to_string(),
            bitrate: 256,
            alsa_device: "hw:0,0".to_string(),
            initial_volume: 75,
            client_id: Some("client123".to_string()),
            client_secret: Some("secret456".to_string()),
            soloist_bin: None,
            soloist_api_key: None,
        };
        
        let json = serde_json::to_string(&config).unwrap();
        let parsed: Config = serde_json::from_str(&json).unwrap();
        
        assert_eq!(parsed.device_name, "test-device");
        assert_eq!(parsed.bitrate, 256);
        assert_eq!(parsed.initial_volume, 75);
        assert_eq!(parsed.client_id, Some("client123".to_string()));
        assert_eq!(parsed.client_secret, Some("secret456".to_string()));
    }

    #[test]
    fn test_config_dir_env_override() {
        // Temporarily set env var for test
        env::set_var("SPOTY_CONFIG_DIR", "/tmp/spoty-test-config");
        let dir = config_dir().unwrap();
        assert_eq!(dir.to_string_lossy(), "/tmp/spoty-test-config");
        env::remove_var("SPOTY_CONFIG_DIR");
    }
}

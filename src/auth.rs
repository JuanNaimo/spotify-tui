use crate::config::config_dir;
use anyhow::Result;
use librespot::core::authentication::Credentials;
use librespot::core::cache::Cache;

/// Autenticación con Spotify usando librespot
/// Carga los tokens guardados por librespot (el login nuevo está en login.rs)
pub struct AuthManager {
    pub(crate) username: Option<String>,
    cache: Option<Cache>,
}

impl AuthManager {
    /// Crear nuevo AuthManager
    pub fn new() -> Result<Self> {
        Ok(Self {
            username: None,
            cache: None,
        })
    }

    /// Intentar cargar credenciales desde cache (tokens existentes)
    pub fn load_cached_credentials(&mut self) -> Result<Option<Credentials>> {
        let cache_dir = config_dir()?;
        let cache = Cache::new(
            Some(cache_dir.join("cache")),
            Some(cache_dir.join("credentials")),
            None,
            None,
        )?;
        self.cache = Some(cache);

        // Intentar cargar credenciales del cache
        let cached = self.cache.as_ref().and_then(|c| c.credentials());

        Ok(cached)
    }

    /// Obtener el nombre de usuario autenticado
    pub fn username(&self) -> Option<&str> {
        self.username.as_deref()
    }

    /// Verificar si el usuario tiene cuenta Premium (verificación simple)
    pub fn is_premium(&self) -> bool {
        // Nota: en producción esto requeriría una llamada a la API de Spotify
        // Por ahora, asumimos que si tiene credenciales, tiene Premium
        self.username.is_some()
    }
}

impl Default for AuthManager {
    fn default() -> Self {
        Self::new().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_auth_manager_default() {
        let manager = AuthManager::new().unwrap();
        assert!(manager.username().is_none());
    }

    #[test]
    fn test_config_dir_path() {
        // Solo verificar que config_dir no falle
        let _ = config_dir().unwrap();
    }
}

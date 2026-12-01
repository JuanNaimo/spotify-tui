//! Spotify Web API (búsqueda).
//!
//! El token se obtiene, en orden de preferencia:
//! 1. De la sesión de librespot ya logueada (login5 / keymaster). No requiere
//!    configurar nada: es lo que se usa en muOS.
//! 2. Del flujo "client credentials" con `client_id`/`client_secret` del
//!    config.toml (sirve para buscar aunque no haya sesión de librespot).
//!
//! Las búsquedas corren en segundo plano y devuelven el resultado por un
//! `mpsc::Sender`, así la TUI no se congela mientras espera la red.

use crate::config::Config;
use anyhow::{anyhow, bail, Result};
use librespot::core::session::Session;
use serde::Deserialize;
use std::sync::mpsc::Sender;
use std::time::Duration;

const SEARCH_LIMIT: u32 = 20;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Pista encontrada en una búsqueda
#[derive(Debug, Clone, PartialEq)]
pub struct TrackHit {
    pub uri: String,
    pub name: String,
    pub artists: String,
    pub duration_ms: u32,
}

pub type SearchResult = std::result::Result<Vec<TrackHit>, String>;

/// Cliente para la Spotify Web API
#[derive(Clone)]
pub struct SpotifyClient {
    client_creds: Option<(String, String)>,
}

impl SpotifyClient {
    pub fn new(config: &Config) -> Self {
        let client_creds = match (&config.client_id, &config.client_secret) {
            (Some(id), Some(secret)) if !id.trim().is_empty() && !secret.trim().is_empty() => {
                Some((id.trim().to_string(), secret.trim().to_string()))
            }
            _ => None,
        };
        Self { client_creds }
    }

    /// ¿Hay client_id/client_secret configurados?
    pub fn has_client_creds(&self) -> bool {
        self.client_creds.is_some()
    }

    /// Lanzar una búsqueda de pistas en segundo plano.
    /// Con sesión de librespot se usa su runtime y su token; si no, client credentials.
    pub fn spawn_search(&self, session: Option<Session>, query: String, tx: Sender<SearchResult>) -> Result<()> {
        if let Some(session) = session {
            let fallback = self.client_creds.clone();
            let s = session.clone();
            session.spawn(async move {
                let r = search_with_session(&s, fallback, &query).await;
                let _ = tx.send(r.map_err(|e| e.to_string()));
            });
            return Ok(());
        }

        let Some((id, secret)) = self.client_creds.clone() else {
            bail!("sin sesión de Spotify ni client_id/client_secret en config.toml");
        };
        std::thread::spawn(move || {
            let r = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|rt| {
                    rt.block_on(async {
                        let token = client_credentials_token(&id, &secret).await?;
                        search_tracks(&token, &query).await
                    })
                });
            let _ = tx.send(r.map_err(|e| e.to_string()));
        });
        Ok(())
    }
}

/// Token de la sesión de librespot (login5 y, si falla, keymaster).
async fn session_token(session: &Session) -> Result<String> {
    match session.login5().auth_token().await {
        Ok(t) => return Ok(t.access_token),
        Err(e) => log::warn!("login5 no dio token: {}", e),
    }
    let t = session
        .token_provider()
        .get_token("user-read-private,playlist-read-private,user-library-read")
        .await
        .map_err(|e| anyhow!("no se pudo obtener token de la sesión: {}", e))?;
    Ok(t.access_token)
}

async fn search_with_session(session: &Session, fallback: Option<(String, String)>, query: &str) -> Result<Vec<TrackHit>> {
    match session_token(session).await {
        Ok(token) => match search_tracks(&token, query).await {
            Ok(hits) => return Ok(hits),
            Err(e) if fallback.is_none() => return Err(e),
            Err(e) => log::warn!("búsqueda con token de sesión falló: {}", e),
        },
        Err(e) if fallback.is_none() => return Err(e),
        Err(e) => log::warn!("{}", e),
    }
    let (id, secret) = fallback.expect("fallback comprobado arriba");
    let token = client_credentials_token(&id, &secret).await?;
    search_tracks(&token, query).await
}

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?)
}

/// Token por client credentials (sin usuario, alcanza para buscar)
async fn client_credentials_token(id: &str, secret: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct TokenResponse {
        access_token: String,
    }
    let resp = http()?
        .post("https://accounts.spotify.com/api/token")
        .basic_auth(id, Some(secret))
        .form(&[("grant_type", "client_credentials")])
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("client credentials rechazadas ({}): {}", status, text);
    }
    Ok(serde_json::from_str::<TokenResponse>(&text)?.access_token)
}

#[derive(Deserialize)]
struct SearchResponse {
    tracks: Option<Paging>,
}
#[derive(Deserialize)]
struct Paging {
    items: Vec<Option<ApiTrack>>,
}
#[derive(Deserialize)]
struct ApiTrack {
    uri: Option<String>,
    name: String,
    #[serde(default)]
    duration_ms: u32,
    #[serde(default)]
    artists: Vec<ApiArtist>,
}
#[derive(Deserialize)]
struct ApiArtist {
    name: String,
}

fn parse_search(json: &str) -> Result<Vec<TrackHit>> {
    let resp: SearchResponse = serde_json::from_str(json)?;
    Ok(resp
        .tracks
        .map(|p| p.items)
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let uri = t.uri.filter(|u| u.starts_with("spotify:track:"))?;
            Some(TrackHit {
                uri,
                name: t.name,
                artists: t.artists.into_iter().map(|a| a.name).collect::<Vec<_>>().join(", "),
                duration_ms: t.duration_ms,
            })
        })
        .collect())
}

/// GET /v1/search?type=track
async fn search_tracks(token: &str, query: &str) -> Result<Vec<TrackHit>> {
    let limit = SEARCH_LIMIT.to_string();
    let resp = http()?
        .get("https://api.spotify.com/v1/search")
        .bearer_auth(token)
        .query(&[("q", query), ("type", "track"), ("limit", limit.as_str())])
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("Spotify respondió {}: {}", status, text.chars().take(200).collect::<String>());
    }
    parse_search(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_creds_detection() {
        let mut config = Config::default();
        assert!(!SpotifyClient::new(&config).has_client_creds());
        config.client_id = Some("id".into());
        config.client_secret = Some("  ".into());
        assert!(!SpotifyClient::new(&config).has_client_creds());
        config.client_secret = Some("secret".into());
        assert!(SpotifyClient::new(&config).has_client_creds());
    }

    #[test]
    fn spawn_without_anything_fails() {
        let client = SpotifyClient::new(&Config::default());
        let (tx, _rx) = std::sync::mpsc::channel();
        assert!(client.spawn_search(None, "x".into(), tx).is_err());
    }

    #[test]
    fn parses_search_response() {
        let json = r#"{"tracks":{"items":[
            {"uri":"spotify:track:abc","name":"Song","duration_ms":1000,
             "artists":[{"name":"A"},{"name":"B"}]},
            null,
            {"uri":"spotify:local:x","name":"Local","duration_ms":1,"artists":[]}
        ]}}"#;
        let hits = parse_search(json).unwrap();
        assert_eq!(hits, vec![TrackHit {
            uri: "spotify:track:abc".into(),
            name: "Song".into(),
            artists: "A, B".into(),
            duration_ms: 1000,
        }]);
    }
}

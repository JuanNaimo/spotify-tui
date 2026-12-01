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
use std::future::Future;
use std::sync::mpsc::Sender;
use std::time::Duration;

// La Web API rechaza limit > 10 para apps en modo dev con 400 Invalid limit
const SEARCH_LIMIT: u32 = 10;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_MARKET: &str = "US";

/// Pista encontrada en una búsqueda
#[derive(Debug, Clone, PartialEq)]
pub struct TrackHit {
    pub uri: String,
    pub name: String,
    pub artists: String,
    pub duration_ms: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlbumHit {
    pub uri: String,
    pub name: String,
    pub artists: String,
    pub year: String,
    pub total_tracks: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArtistHit {
    pub uri: String,
    pub id: String,
    pub name: String,
    pub genres: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShowHit {
    pub uri: String,
    pub name: String,
    pub publisher: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResults {
    pub tracks: Vec<TrackHit>,
    pub albums: Vec<AlbumHit>,
    pub artists: Vec<ArtistHit>,
    pub shows: Vec<ShowHit>,
    pub episodes: Vec<TrackHit>,
}

impl SearchResults {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
            && self.albums.is_empty()
            && self.artists.is_empty()
            && self.shows.is_empty()
            && self.episodes.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArtistPage {
    pub artist: ArtistHit,
    pub top_tracks: Vec<TrackHit>,
    pub albums: Vec<AlbumHit>,
}

pub type SearchResult = std::result::Result<SearchResults, String>;
pub type ArtistResult = std::result::Result<ArtistPage, String>;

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
        self.spawn(session, tx, move |token, market| {
            let query = query.clone();
            async move { search(&token, &market, &query).await }
        })
    }

    pub fn spawn_artist(&self, session: Option<Session>, artist: ArtistHit, tx: Sender<ArtistResult>) -> Result<()> {
        self.spawn(session, tx, move |token, market| {
            let artist = artist.clone();
            async move { artist_page(&token, &market, artist).await }
        })
    }

    fn spawn<T, F, Fut>(&self, session: Option<Session>, tx: Sender<std::result::Result<T, String>>, f: F) -> Result<()>
    where
        T: Send + 'static,
        F: Fn(String, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let fallback = self.client_creds.clone();
        if let Some(session) = session {
            let s = session.clone();
            session.spawn(async move {
                let r = with_session(&s, fallback, f).await;
                let _ = tx.send(r.map_err(|e| e.to_string()));
            });
            return Ok(());
        }

        let Some((id, secret)) = fallback else {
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
                        f(token, DEFAULT_MARKET.to_string()).await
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

async fn with_session<T, F, Fut>(session: &Session, fallback: Option<(String, String)>, f: F) -> Result<T>
where
    F: Fn(String, String) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let country = session.country();
    let market = if country.len() == 2 { country } else { DEFAULT_MARKET.to_string() };
    match session_token(session).await {
        Ok(token) => match f(token, market.clone()).await {
            Ok(v) => return Ok(v),
            Err(e) if fallback.is_none() => return Err(e),
            Err(e) => log::warn!("Web API con token de sesión falló: {}", e),
        },
        Err(e) if fallback.is_none() => return Err(e),
        Err(e) => log::warn!("{}", e),
    }
    let (id, secret) = fallback.expect("fallback comprobado arriba");
    let token = client_credentials_token(&id, &secret).await?;
    f(token, market).await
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
    tracks: Option<Paging<ApiTrack>>,
    albums: Option<Paging<ApiAlbum>>,
    artists: Option<Paging<ApiArtistFull>>,
    shows: Option<Paging<ApiShow>>,
    episodes: Option<Paging<ApiEpisode>>,
}
#[derive(Deserialize)]
struct ApiShow {
    uri: Option<String>,
    name: String,
    #[serde(default)]
    publisher: String,
}
#[derive(Deserialize)]
struct ApiEpisode {
    uri: Option<String>,
    name: String,
    #[serde(default)]
    duration_ms: u32,
    #[serde(default)]
    release_date: String,
}
#[derive(Deserialize)]
struct Paging<T> {
    #[serde(default = "Vec::new")]
    items: Vec<Option<T>>,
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
#[derive(Deserialize)]
struct ApiAlbum {
    uri: Option<String>,
    name: String,
    #[serde(default)]
    artists: Vec<ApiArtist>,
    #[serde(default)]
    release_date: String,
    #[serde(default)]
    total_tracks: u32,
}
#[derive(Deserialize)]
struct ApiArtistFull {
    uri: Option<String>,
    id: Option<String>,
    name: String,
    #[serde(default)]
    genres: Vec<String>,
}
#[derive(Deserialize)]
struct TopTracksResponse {
    #[serde(default)]
    tracks: Vec<Option<ApiTrack>>,
}

fn join_artists(artists: Vec<ApiArtist>) -> String {
    artists.into_iter().map(|a| a.name).collect::<Vec<_>>().join(", ")
}

fn flatten<T>(p: Option<Paging<T>>) -> impl Iterator<Item = T> {
    p.map(|p| p.items).unwrap_or_default().into_iter().flatten()
}

fn to_track(t: ApiTrack) -> Option<TrackHit> {
    let uri = t.uri.filter(|u| u.starts_with("spotify:track:"))?;
    Some(TrackHit { uri, name: t.name, artists: join_artists(t.artists), duration_ms: t.duration_ms })
}

fn to_album(a: ApiAlbum) -> Option<AlbumHit> {
    let uri = a.uri.filter(|u| u.starts_with("spotify:album:"))?;
    Some(AlbumHit {
        uri,
        name: a.name,
        artists: join_artists(a.artists),
        year: a.release_date.chars().take(4).collect(),
        total_tracks: a.total_tracks,
    })
}

fn to_artist(a: ApiArtistFull) -> Option<ArtistHit> {
    let uri = a.uri.filter(|u| u.starts_with("spotify:artist:"))?;
    let id = a.id.unwrap_or_else(|| uri.trim_start_matches("spotify:artist:").to_string());
    Some(ArtistHit { uri, id, name: a.name, genres: a.genres.into_iter().take(3).collect::<Vec<_>>().join(", ") })
}

fn to_show(s: ApiShow) -> Option<ShowHit> {
    let uri = s.uri.filter(|u| u.starts_with("spotify:show:"))?;
    Some(ShowHit { uri, name: s.name, publisher: s.publisher })
}

fn to_episode(e: ApiEpisode) -> Option<TrackHit> {
    let uri = e.uri.filter(|u| u.starts_with("spotify:episode:"))?;
    Some(TrackHit { uri, name: e.name, artists: e.release_date, duration_ms: e.duration_ms })
}

fn parse_search(json: &str) -> Result<SearchResults> {
    let resp: SearchResponse = serde_json::from_str(json)?;
    Ok(SearchResults {
        tracks: flatten(resp.tracks).filter_map(to_track).collect(),
        albums: flatten(resp.albums).filter_map(to_album).collect(),
        artists: flatten(resp.artists).filter_map(to_artist).collect(),
        shows: flatten(resp.shows).filter_map(to_show).collect(),
        episodes: flatten(resp.episodes).filter_map(to_episode).collect(),
    })
}

fn parse_top_tracks(json: &str) -> Result<Vec<TrackHit>> {
    let resp: TopTracksResponse = serde_json::from_str(json)?;
    Ok(resp.tracks.into_iter().flatten().filter_map(to_track).collect())
}

fn parse_albums(json: &str) -> Result<Vec<AlbumHit>> {
    let resp: Paging<ApiAlbum> = serde_json::from_str(json)?;
    Ok(resp.items.into_iter().flatten().filter_map(to_album).collect())
}

async fn get_json(token: &str, url: &str, query: &[(&str, &str)]) -> Result<String> {
    let resp = http()?.get(url).bearer_auth(token).query(query).send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("Spotify respondió {}: {}", status, text.chars().take(200).collect::<String>());
    }
    Ok(text)
}

/// GET /v1/search?type=track,album,artist,show,episode
async fn search(token: &str, market: &str, query: &str) -> Result<SearchResults> {
    let limit = SEARCH_LIMIT.to_string();
    let text = get_json(
        token,
        "https://api.spotify.com/v1/search",
        &[
            ("q", query),
            ("type", "track,album,artist,show,episode"),
            ("limit", limit.as_str()),
            ("market", market),
        ],
    )
    .await?;
    parse_search(&text)
}

async fn artist_page(token: &str, market: &str, artist: ArtistHit) -> Result<ArtistPage> {
    let limit = SEARCH_LIMIT.to_string();
    let top_url = format!("https://api.spotify.com/v1/artists/{}/top-tracks", artist.id);
    let albums_url = format!("https://api.spotify.com/v1/artists/{}/albums", artist.id);
    let top = get_json(token, &top_url, &[("market", market)]).await.and_then(|t| parse_top_tracks(&t));
    let albums = get_json(
        token,
        &albums_url,
        &[("include_groups", "album,single"), ("market", market), ("limit", limit.as_str())],
    )
    .await
    .and_then(|t| parse_albums(&t));

    match (top, albums) {
        (Err(e), Err(_)) => Err(e),
        (top, albums) => {
            if let Err(e) = &top {
                log::warn!("top tracks de {}: {}", artist.name, e);
            }
            if let Err(e) = &albums {
                log::warn!("álbumes de {}: {}", artist.name, e);
            }
            Ok(ArtistPage { artist, top_tracks: top.unwrap_or_default(), albums: albums.unwrap_or_default() })
        }
    }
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
        let hits = parse_search(json).unwrap().tracks;
        assert_eq!(hits, vec![TrackHit {
            uri: "spotify:track:abc".into(),
            name: "Song".into(),
            artists: "A, B".into(),
            duration_ms: 1000,
        }]);
    }

    #[test]
    fn parses_albums_and_artists_in_search() {
        let json = r#"{
            "albums":{"items":[{"uri":"spotify:album:a1","name":"Disco","release_date":"1996-05-01",
                "total_tracks":12,"artists":[{"name":"Banda"}]}]},
            "artists":{"items":[{"uri":"spotify:artist:r1","id":"r1","name":"Banda",
                "genres":["rock","rock nacional","punk","pop"]}, null]}
        }"#;
        let r = parse_search(json).unwrap();
        assert!(r.tracks.is_empty());
        assert_eq!(r.albums, vec![AlbumHit {
            uri: "spotify:album:a1".into(),
            name: "Disco".into(),
            artists: "Banda".into(),
            year: "1996".into(),
            total_tracks: 12,
        }]);
        assert_eq!(r.artists.len(), 1);
        assert_eq!(r.artists[0].id, "r1");
        assert_eq!(r.artists[0].genres, "rock, rock nacional, punk");
    }

    #[test]
    fn parses_artist_endpoints() {
        let top = r#"{"tracks":[{"uri":"spotify:track:t","name":"Hit","duration_ms":5,"artists":[{"name":"B"}]}]}"#;
        assert_eq!(parse_top_tracks(top).unwrap()[0].name, "Hit");
        let albums = r#"{"items":[{"uri":"spotify:album:x","name":"Single","release_date":"2020","artists":[]}]}"#;
        assert_eq!(parse_albums(albums).unwrap()[0].year, "2020");
    }

    #[test]
    fn parses_shows_and_episodes_in_search() {
        let json = r#"{
            "shows":{"items":[{"uri":"spotify:show:s1","name":"Pod","publisher":"Pub"}]},
            "episodes":{"items":[{"uri":"spotify:episode:e1","name":"Ep 1","duration_ms":60000,"release_date":"2026-11-30"}, null]}
        }"#;
        let r = parse_search(json).unwrap();
        assert_eq!(r.shows, vec![ShowHit { uri: "spotify:show:s1".into(), name: "Pod".into(), publisher: "Pub".into() }]);
        assert_eq!(r.episodes.len(), 1);
        assert_eq!(r.episodes[0].artists, "2026-11-30");
        assert!(!r.is_empty());
    }
}

use crate::api::TrackHit;
use anyhow::{anyhow, Result};
use librespot::core::session::Session;
use librespot::core::spotify_id::SpotifyId;
use librespot::protocol::extended_metadata::{BatchedEntityRequest, EntityRequest, ExtensionQuery};
use librespot::protocol::extension_kind::ExtensionKind;
use librespot::core::spotify_uri::SpotifyUri;
use librespot::protocol::metadata::{Episode, Track};
use librespot::protocol::playlist4_external::SelectedListContent;
use protobuf::{EnumOrUnknown, Message};
use std::collections::HashMap;
use std::sync::mpsc::Sender;

const METADATA_BATCH: usize = 100;
const MAX_CONTEXT_PAGES: usize = 20;
const MAX_EPISODES: usize = 50;

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistSummary {
    pub uri: String,
    pub name: String,
    pub length: u32,
    pub owner: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackList {
    pub uri: String,
    pub name: String,
    pub tracks: Vec<TrackHit>,
}

pub type PlaylistsResult = std::result::Result<Vec<PlaylistSummary>, String>;
pub type TrackListResult = std::result::Result<TrackList, String>;
pub type RadioResult = std::result::Result<(String, String), String>;

pub fn liked_uri(session: &Session) -> String {
    format!("spotify:user:{}:collection", session.username())
}

pub fn spawn_playlists(session: Session, tx: Sender<PlaylistsResult>) {
    let s = session.clone();
    session.spawn(async move {
        let _ = tx.send(playlists(&s).await.map_err(|e| e.to_string()));
    });
}

pub fn spawn_playlist(session: Session, summary: PlaylistSummary, tx: Sender<TrackListResult>) {
    let s = session.clone();
    session.spawn(async move {
        let _ = tx.send(playlist(&s, summary).await.map_err(|e| e.to_string()));
    });
}

pub fn spawn_context(session: Session, uri: String, name: String, tx: Sender<TrackListResult>) {
    let s = session.clone();
    session.spawn(async move {
        let _ = tx.send(context_list(&s, &uri, &name).await.map_err(|e| e.to_string()));
    });
}

pub fn spawn_radio(session: Session, seed_uri: String, label: String, tx: Sender<RadioResult>) {
    let s = session.clone();
    session.spawn(async move {
        let r = radio(&s, &seed_uri).await.map(|uri| (uri, label));
        let _ = tx.send(r.map_err(|e| e.to_string()));
    });
}

pub async fn radio(session: &Session, seed_uri: &str) -> Result<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Resp {
        #[serde(default)]
        media_items: Vec<Item>,
    }
    #[derive(serde::Deserialize)]
    struct Item {
        uri: String,
    }
    let seed = SpotifyUri::from_uri(seed_uri).map_err(|e| anyhow!("{}", e))?;
    let bytes = session.spclient().get_radio_for_track(&seed).await?;
    let resp: Resp = serde_json::from_slice(&bytes)?;
    resp.media_items
        .into_iter()
        .map(|i| i.uri)
        .find(|u| u.starts_with("spotify:playlist:"))
        .ok_or_else(|| anyhow!("Spotify no armó una radio para esto"))
}

pub async fn context_list(session: &Session, uri: &str, name: &str) -> Result<TrackList> {
    let ctx = session.spclient().get_context(uri).await?;
    let mut uris: Vec<String> = ctx
        .pages
        .iter()
        .flat_map(|p| p.tracks.iter().map(|t| t.uri().to_string()))
        .filter(|u| u.starts_with("spotify:track:") || u.starts_with("spotify:episode:"))
        .collect();
    if uri.starts_with("spotify:show:") {
        uris.truncate(MAX_EPISODES);
    }
    let described = ctx.metadata.get("context_description").cloned().unwrap_or_default();
    Ok(TrackList {
        uri: uri.to_string(),
        name: if name.is_empty() { described } else { name.to_string() },
        tracks: tracks_metadata(session, &uris).await?,
    })
}

pub fn spawn_liked(session: Session, tx: Sender<TrackListResult>) {
    let s = session.clone();
    session.spawn(async move {
        let _ = tx.send(liked(&s).await.map_err(|e| e.to_string()));
    });
}

pub async fn playlists(session: &Session) -> Result<Vec<PlaylistSummary>> {
    let bytes = session.spclient().get_rootlist(0, Some(500)).await?;
    let root = SelectedListContent::parse_from_bytes(&bytes)?;
    let me = session.username();
    let contents = root.contents.get_or_default();
    Ok(contents
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.uri().starts_with("spotify:playlist:"))
        .map(|(i, item)| {
            let meta = contents.meta_items.get(i);
            let owner = meta.map(|m| m.owner_username().to_string()).unwrap_or_default();
            PlaylistSummary {
                uri: item.uri().to_string(),
                name: meta
                    .map(|m| m.attributes.get_or_default().name().to_string())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| item.uri().to_string()),
                length: meta.map(|m| m.length().max(0) as u32).unwrap_or(0),
                owner: if owner == me { String::new() } else { owner },
            }
        })
        .collect())
}

pub async fn playlist(session: &Session, summary: PlaylistSummary) -> Result<TrackList> {
    let base62 = summary
        .uri
        .strip_prefix("spotify:playlist:")
        .ok_or_else(|| anyhow!("URI de playlist inválido: {}", summary.uri))?;
    let id = SpotifyId::from_base62(base62).map_err(|e| anyhow!("{}", e))?;
    let bytes = session.spclient().get_playlist(&id).await?;
    let list = SelectedListContent::parse_from_bytes(&bytes)?;
    let uris: Vec<String> = list
        .contents
        .get_or_default()
        .items
        .iter()
        .map(|i| i.uri().to_string())
        .filter(|u| u.starts_with("spotify:track:"))
        .collect();
    let name = list.attributes.get_or_default().name().to_string();
    Ok(TrackList {
        uri: summary.uri,
        name: if name.is_empty() { summary.name } else { name },
        tracks: tracks_metadata(session, &uris).await?,
    })
}

pub async fn liked(session: &Session) -> Result<TrackList> {
    let uri = liked_uri(session);
    let ctx = session.spclient().get_context(&uri).await?;
    let mut uris: Vec<String> = Vec::new();
    let mut next_pages: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    for page in &ctx.pages {
        uris.extend(page.tracks.iter().map(|t| t.uri().to_string()));
        if page.tracks.is_empty() && !page.page_url().is_empty() {
            next_pages.push_back(page.page_url().to_string());
        }
        if !page.next_page_url().is_empty() {
            next_pages.push_back(page.next_page_url().to_string());
        }
    }
    let mut fetched = 0;
    let mut truncated = false;
    while let Some(url) = next_pages.pop_front() {
        if fetched >= MAX_CONTEXT_PAGES {
            log::warn!("Liked: se cortó en {} páginas", MAX_CONTEXT_PAGES);
            truncated = true;
            break;
        }
        fetched += 1;
        let path = url.trim_start_matches("hm://");
        let bytes = session.spclient().request_url(&format!("https://spclient.wg.spotify.com/{}", path)).await?;
        let page: librespot::protocol::context_page::ContextPage =
            protobuf_json_mapping::parse_from_str(std::str::from_utf8(&bytes)?)?;
        uris.extend(page.tracks.iter().map(|t| t.uri().to_string()));
        if !page.next_page_url().is_empty() {
            next_pages.push_front(page.next_page_url().to_string());
        }
    }
    uris.retain(|u| u.starts_with("spotify:track:"));
    let name = if truncated { "Liked Songs (incompleta)" } else { "Liked Songs" };
    Ok(TrackList { uri, name: name.to_string(), tracks: tracks_metadata(session, &uris).await? })
}

async fn tracks_metadata(session: &Session, uris: &[String]) -> Result<Vec<TrackHit>> {
    let mut found: HashMap<String, TrackHit> = HashMap::new();
    for chunk in uris.chunks(METADATA_BATCH) {
        let req = BatchedEntityRequest {
            entity_request: chunk
                .iter()
                .map(|u| EntityRequest {
                    entity_uri: u.clone(),
                    query: vec![ExtensionQuery {
                        extension_kind: EnumOrUnknown::new(if u.starts_with("spotify:episode:") {
                            ExtensionKind::EPISODE_V4
                        } else {
                            ExtensionKind::TRACK_V4
                        }),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let resp = session.spclient().get_extended_metadata(req).await?;
        for array in &resp.extended_metadata {
            for data in &array.extension_data {
                let Some(any) = data.extension_data.as_ref() else { continue };
                let hit = if data.entity_uri.starts_with("spotify:episode:") {
                    let Ok(ep) = Episode::parse_from_bytes(&any.value) else { continue };
                    TrackHit {
                        uri: data.entity_uri.clone(),
                        name: ep.name().to_string(),
                        artists: ep.show.get_or_default().name().to_string(),
                        duration_ms: ep.duration().max(0) as u32,
                    }
                } else {
                    let Ok(track) = Track::parse_from_bytes(&any.value) else { continue };
                    TrackHit {
                        uri: data.entity_uri.clone(),
                        name: track.name().to_string(),
                        artists: track.artist.iter().map(|a| a.name().to_string()).collect::<Vec<_>>().join(", "),
                        duration_ms: track.duration().max(0) as u32,
                    }
                };
                found.insert(data.entity_uri.clone(), hit);
            }
        }
    }
    Ok(uris.iter().filter_map(|u| found.get(u).cloned()).collect())
}

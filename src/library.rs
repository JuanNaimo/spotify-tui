use crate::api::TrackHit;
use anyhow::{anyhow, Result};
use librespot::core::session::Session;
use librespot::core::spotify_id::SpotifyId;
use librespot::protocol::extended_metadata::{BatchedEntityRequest, EntityRequest, ExtensionQuery};
use librespot::protocol::extension_kind::ExtensionKind;
use librespot::protocol::metadata::Track;
use librespot::protocol::playlist4_external::SelectedListContent;
use protobuf::{EnumOrUnknown, Message};
use std::collections::HashMap;
use std::sync::mpsc::Sender;

const METADATA_BATCH: usize = 100;
const MAX_CONTEXT_PAGES: usize = 20;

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
    let mut next_pages: Vec<String> = Vec::new();
    for page in &ctx.pages {
        uris.extend(page.tracks.iter().map(|t| t.uri().to_string()));
        if page.tracks.is_empty() && !page.page_url().is_empty() {
            next_pages.push(page.page_url().to_string());
        }
        if !page.next_page_url().is_empty() {
            next_pages.push(page.next_page_url().to_string());
        }
    }
    let mut fetched = 0;
    while let Some(url) = next_pages.pop() {
        if fetched >= MAX_CONTEXT_PAGES {
            log::warn!("Liked: se cortó en {} páginas", MAX_CONTEXT_PAGES);
            break;
        }
        fetched += 1;
        let path = url.trim_start_matches("hm://");
        let bytes = session.spclient().request_url(&format!("https://spclient.wg.spotify.com/{}", path)).await?;
        let page: librespot::protocol::context_page::ContextPage =
            protobuf_json_mapping::parse_from_str(std::str::from_utf8(&bytes)?)?;
        uris.extend(page.tracks.iter().map(|t| t.uri().to_string()));
        if !page.next_page_url().is_empty() {
            next_pages.push(page.next_page_url().to_string());
        }
    }
    uris.retain(|u| u.starts_with("spotify:track:"));
    Ok(TrackList { uri, name: "Liked Songs".to_string(), tracks: tracks_metadata(session, &uris).await? })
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
                        extension_kind: EnumOrUnknown::new(ExtensionKind::TRACK_V4),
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
                let Ok(track) = Track::parse_from_bytes(&any.value) else { continue };
                found.insert(
                    data.entity_uri.clone(),
                    TrackHit {
                        uri: data.entity_uri.clone(),
                        name: track.name().to_string(),
                        artists: track.artist.iter().map(|a| a.name().to_string()).collect::<Vec<_>>().join(", "),
                        duration_ms: track.duration().max(0) as u32,
                    },
                );
            }
        }
    }
    Ok(uris.iter().filter_map(|u| found.remove(u)).collect())
}

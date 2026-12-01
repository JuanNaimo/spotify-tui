use anyhow::{anyhow, Result};
use librespot::core::session::Session;
use librespot::core::spotify_id::SpotifyId;
use serde::Deserialize;
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    pub start_ms: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Lyrics {
    pub synced: bool,
    pub lines: Vec<LyricLine>,
    pub provider: String,
}

pub type LyricsResult = std::result::Result<Option<Lyrics>, String>;

impl Lyrics {
    pub fn current_line(&self, position_ms: u32) -> Option<usize> {
        if !self.synced {
            return None;
        }
        self.lines
            .iter()
            .rposition(|l| l.start_ms.is_some_and(|s| s <= position_ms))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    lyrics: Inner,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Inner {
    #[serde(default)]
    sync_type: String,
    #[serde(default)]
    lines: Vec<RawLine>,
    #[serde(default)]
    provider_display_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLine {
    #[serde(default)]
    start_time_ms: String,
    #[serde(default)]
    words: String,
}

pub fn parse(json: &[u8]) -> Result<Lyrics> {
    let resp: Response = serde_json::from_slice(json)?;
    let synced = resp.lyrics.sync_type.ends_with("SYNCED") && resp.lyrics.sync_type != "UNSYNCED";
    let lines = resp
        .lyrics
        .lines
        .into_iter()
        .map(|l| LyricLine {
            start_ms: l.start_time_ms.parse().ok(),
            text: l.words.trim().to_string(),
        })
        .collect();
    Ok(Lyrics { synced, lines, provider: resp.lyrics.provider_display_name })
}

pub fn spawn_fetch(session: Session, uri: String, tx: Sender<(String, LyricsResult)>) {
    let s = session.clone();
    session.spawn(async move {
        let result = fetch(&s, &uri).await;
        let _ = tx.send((uri, result));
    });
}

async fn fetch(session: &Session, uri: &str) -> LyricsResult {
    let base62 = uri
        .strip_prefix("spotify:track:")
        .ok_or_else(|| "la letra solo está disponible para temas".to_string())?;
    let id = SpotifyId::from_base62(base62).map_err(|e| e.to_string())?;
    match session.spclient().get_lyrics(&id).await {
        Ok(bytes) => parse(&bytes).map(Some).map_err(|e| anyhow!("respuesta de letra inválida: {}", e).to_string()),
        Err(e) => {
            let msg = e.to_string();
            log::warn!("letra de {}: {}", uri, msg);
            if msg.contains("404") || msg.to_lowercase().contains("not found") {
                Ok(None)
            } else {
                Err(msg)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_line_synced_lyrics_and_tracks_current_line() {
        let json = br#"{"lyrics":{"syncType":"LINE_SYNCED","providerDisplayName":"Musixmatch",
            "lines":[{"startTimeMs":"1000","words":"Primera","syllables":[]},
                     {"startTimeMs":"5000","words":"Segunda"},
                     {"startTimeMs":"9000","words":""}]},
            "colors":{"background":1},"hasVocalRemoval":false}"#;
        let l = parse(json).unwrap();
        assert!(l.synced);
        assert_eq!(l.provider, "Musixmatch");
        assert_eq!(l.lines.len(), 3);
        assert_eq!(l.current_line(500), None);
        assert_eq!(l.current_line(1000), Some(0));
        assert_eq!(l.current_line(7000), Some(1));
        assert_eq!(l.current_line(60_000), Some(2));
    }

    #[test]
    fn parses_unsynced_lyrics_without_extra_fields() {
        let json = br#"{"lyrics":{"syncType":"UNSYNCED","lines":[{"startTimeMs":"0","words":"Hola"}]}}"#;
        let l = parse(json).unwrap();
        assert!(!l.synced);
        assert_eq!(l.current_line(10_000), None);
        assert_eq!(l.lines[0].text, "Hola");
    }
}

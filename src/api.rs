//! Minimal Spotify Web API client.
//!
//! Responses are parsed loosely via `serde_json::Value` so that fields Spotify
//! has removed or renamed over time (popularity, `/tracks` → `/items`, …) never
//! break browsing; anything missing simply shows up blank in the UI.

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::time::Duration;

const BASE: &str = "https://api.spotify.com/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Track,
    Album,
    Artist,
    Playlist,
}

impl Kind {
    pub fn api_name(self) -> &'static str {
        match self {
            Kind::Track => "track",
            Kind::Album => "album",
            Kind::Artist => "artist",
            Kind::Playlist => "playlist",
        }
    }
}

/// One row in any results table: a track, or a browsable container.
#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    pub id: String,
    pub uri: String,
    pub name: String,
    pub artist: String,
    pub album: String,
    pub album_id: String,
    pub duration_ms: u64,
    pub popularity: Option<u32>,
    pub explicit: bool,
    pub playable: bool,
    /// Album/playlist track count, artist follower count, etc.
    pub count: Option<u64>,
    pub owner: String,
    pub year: String,
}

impl Item {
    fn empty(kind: Kind) -> Self {
        Item {
            kind,
            id: String::new(),
            uri: String::new(),
            name: String::new(),
            artist: String::new(),
            album: String::new(),
            album_id: String::new(),
            duration_ms: 0,
            popularity: None,
            explicit: false,
            playable: true,
            count: None,
            owner: String::new(),
            year: String::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub display_name: String,
    pub product: String,
}

/// A Spotify Connect device (an official Spotify app that can play audio).
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub active: bool,
    pub volume: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct Playback {
    pub is_playing: bool,
    pub progress_ms: u32,
    pub device_id: String,
    pub volume: Option<u8>,
    pub item: Option<Item>,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn artists(v: &Value) -> String {
    v.get("artists")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|x| s(x, "name")).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

pub fn parse_item(kind: Kind, v: &Value) -> Option<Item> {
    if v.is_null() {
        return None;
    }
    let mut it = Item::empty(kind);
    it.id = s(v, "id");
    it.uri = s(v, "uri");
    it.name = s(v, "name");
    if it.uri.is_empty() || it.name.is_empty() {
        return None;
    }
    it.popularity = v.get("popularity").and_then(Value::as_u64).map(|p| p as u32);
    match kind {
        Kind::Track => {
            // Podcast episodes can appear in playlists; skip them.
            if v.get("type").and_then(Value::as_str).is_some_and(|t| t != "track") {
                return None;
            }
            it.artist = artists(v);
            it.duration_ms = v.get("duration_ms").and_then(Value::as_u64).unwrap_or(0);
            it.explicit = v.get("explicit").and_then(Value::as_bool).unwrap_or(false);
            it.playable = v.get("is_playable").and_then(Value::as_bool).unwrap_or(true)
                && !v.get("is_local").and_then(Value::as_bool).unwrap_or(false);
            if let Some(al) = v.get("album") {
                it.album = s(al, "name");
                it.album_id = s(al, "id");
                it.year = s(al, "release_date").chars().take(4).collect();
            }
        }
        Kind::Album => {
            it.artist = artists(v);
            it.album = it.name.clone();
            it.album_id = it.id.clone();
            it.count = v.get("total_tracks").and_then(Value::as_u64);
            it.year = s(v, "release_date").chars().take(4).collect();
        }
        Kind::Artist => {
            it.artist = it.name.clone();
            it.count = v
                .get("followers")
                .and_then(|f| f.get("total"))
                .and_then(Value::as_u64);
        }
        Kind::Playlist => {
            it.owner = v
                .get("owner")
                .map(|o| {
                    let d = s(o, "display_name");
                    if d.is_empty() { s(o, "id") } else { d }
                })
                .unwrap_or_default();
            it.artist = it.owner.clone();
            // Newer responses call this "items", older ones "tracks".
            it.count = ["items", "tracks"]
                .iter()
                .find_map(|k| v.get(*k).and_then(|t| t.get("total")).and_then(Value::as_u64));
        }
    }
    Some(it)
}

pub struct Api {
    http: reqwest::Client,
}

pub struct Page {
    pub items: Vec<Item>,
    pub total: u64,
    pub has_more: bool,
}

impl Api {
    pub fn new() -> Self {
        Api {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent("zest/0.1")
                .build()
                .expect("http client"),
        }
    }

    /// GET with bearer token, retrying politely on 429 / 5xx.
    pub async fn get(&self, token: &str, path: &str, query: &[(&str, String)]) -> Result<Value> {
        self.send(reqwest::Method::GET, token, path, query, None)
            .await?
            .ok_or_else(|| anyhow!("empty response from {path}"))
    }

    /// Any request; `Ok(None)` for empty (204) responses.
    pub async fn send(
        &self,
        method: reqwest::Method,
        token: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Option<Value>> {
        let url = if path.starts_with("http") { path.to_string() } else { format!("{BASE}{path}") };
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut req = self.http.request(method.clone(), &url).bearer_auth(token).query(query);
            req = match body {
                Some(b) => req.json(b),
                // Spotify wants an explicit length on body-less PUT/POST.
                None if method != reqwest::Method::GET => req.header("content-length", "0"),
                None => req,
            };
            let resp = req.send().await?;
            let status = resp.status();
            if status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                if text.trim().is_empty() {
                    return Ok(None);
                }
                return Ok(serde_json::from_str(&text).ok());
            }
            if (status.as_u16() == 429 || status.is_server_error()) && attempt < 4 {
                let wait = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|h| h.parse::<u64>().ok())
                    .unwrap_or(attempt * 2)
                    .min(15);
                log::warn!("{status} on {path}; retrying in {wait}s");
                tokio::time::sleep(Duration::from_secs(wait)).await;
                continue;
            }
            let body = resp.text().await.unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.get("message")).and_then(Value::as_str).map(String::from))
                .unwrap_or(body);
            bail!(ApiError { status: status.as_u16(), message: msg });
        }
    }

    // ───────────── Spotify Connect (remote control of a Spotify app) ─────────────

    pub async fn devices(&self, token: &str) -> Result<Vec<Device>> {
        let v = self.get(token, "/me/player/devices", &[]).await?;
        Ok(v.get("devices")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter(|d| !d.get("is_restricted").and_then(Value::as_bool).unwrap_or(false))
                    .map(|d| Device {
                        id: s(d, "id"),
                        name: s(d, "name"),
                        kind: s(d, "type"),
                        active: d.get("is_active").and_then(Value::as_bool).unwrap_or(false),
                        volume: d.get("volume_percent").and_then(Value::as_u64).map(|v| v as u8),
                    })
                    .filter(|d| !d.id.is_empty())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Current playback, or `None` when nothing is active.
    pub async fn playback(&self, token: &str) -> Result<Option<Playback>> {
        let v = self
            .send(reqwest::Method::GET, token, "/me/player", &[("additional_types", "track".into())], None)
            .await?;
        Ok(v.map(|v| {
            let item = v.get("item").and_then(|i| parse_item(Kind::Track, i));
            Playback {
                is_playing: v.get("is_playing").and_then(Value::as_bool).unwrap_or(false),
                progress_ms: v.get("progress_ms").and_then(Value::as_u64).unwrap_or(0) as u32,
                device_id: v.get("device").map(|d| s(d, "id")).unwrap_or_default(),
                volume: v
                    .get("device")
                    .and_then(|d| d.get("volume_percent"))
                    .and_then(Value::as_u64)
                    .map(|x| x as u8),
                item,
            }
        }))
    }

    pub async fn play(&self, token: &str, device: &str, uris: &[String], position_ms: u32) -> Result<()> {
        let body = serde_json::json!({ "uris": uris, "position_ms": position_ms });
        self.send(reqwest::Method::PUT, token, "/me/player/play", &[("device_id", device.into())], Some(&body))
            .await
            .map(|_| ())
    }

    pub async fn player_cmd(&self, token: &str, method: reqwest::Method, path: &str, query: &[(&str, String)]) -> Result<()> {
        self.send(method, token, path, query, None).await.map(|_| ())
    }

    pub async fn transfer(&self, token: &str, device: &str, play: bool) -> Result<()> {
        let body = serde_json::json!({ "device_ids": [device], "play": play });
        self.send(reqwest::Method::PUT, token, "/me/player", &[], Some(&body)).await.map(|_| ())
    }

    pub async fn profile(&self, token: &str) -> Result<Profile> {
        let v = self.get(token, "/me", &[]).await?;
        Ok(Profile {
            display_name: {
                let d = s(&v, "display_name");
                if d.is_empty() { s(&v, "id") } else { d }
            },
            product: s(&v, "product"),
        })
    }

    pub async fn search(&self, token: &str, q: &str, kind: Kind, offset: u32, limit: u32) -> Result<Page> {
        let v = self
            .get(
                token,
                "/search",
                &[
                    ("q", q.to_string()),
                    ("type", kind.api_name().to_string()),
                    ("limit", limit.to_string()),
                    ("offset", offset.to_string()),
                    ("market", "from_token".into()),
                ],
            )
            .await?;
        let key = format!("{}s", kind.api_name());
        let block = v.get(&key).ok_or_else(|| anyhow!("search response missing {key}"))?;
        Ok(page_of(block, |x| parse_item(kind, x)))
    }

    pub async fn my_playlists(&self, token: &str) -> Result<Vec<Item>> {
        let mut out = Vec::new();
        let mut offset = 0;
        loop {
            let v = self
                .get(token, "/me/playlists", &[("limit", "50".into()), ("offset", offset.to_string())])
                .await?;
            let p = page_of(&v, |x| parse_item(Kind::Playlist, x));
            out.extend(p.items);
            if !p.has_more || offset > 2000 {
                break;
            }
            offset += 50;
        }
        Ok(out)
    }

    pub async fn liked_page(&self, token: &str, offset: u32) -> Result<Page> {
        let v = self
            .get(
                token,
                "/me/tracks",
                &[("limit", "50".into()), ("offset", offset.to_string()), ("market", "from_token".into())],
            )
            .await?;
        Ok(page_of(&v, |x| x.get("track").and_then(|t| parse_item(Kind::Track, t))))
    }

    pub async fn playlist_page(&self, token: &str, id: &str, offset: u32) -> Result<Page> {
        let q = [("limit", "50".to_string()), ("offset", offset.to_string()), ("market", "from_token".into())];
        // Spotify renamed /tracks → /items in 2026; fall back for older behaviour.
        let v = match self.get(token, &format!("/playlists/{id}/items"), &q).await {
            Ok(v) => v,
            Err(e) if e.downcast_ref::<ApiError>().is_some_and(|a| a.status == 404 || a.status == 403) => {
                self.get(token, &format!("/playlists/{id}/tracks"), &q).await?
            }
            Err(e) => return Err(e),
        };
        Ok(page_of(&v, |x| {
            x.get("item").or_else(|| x.get("track")).and_then(|t| parse_item(Kind::Track, t))
        }))
    }

    pub async fn album_tracks(&self, token: &str, album: &Item) -> Result<Vec<Item>> {
        let mut out = Vec::new();
        let mut offset = 0;
        loop {
            let v = self
                .get(
                    token,
                    &format!("/albums/{}/tracks", album.id),
                    &[("limit", "50".into()), ("offset", offset.to_string()), ("market", "from_token".into())],
                )
                .await?;
            let p = page_of(&v, |x| {
                parse_item(Kind::Track, x).map(|mut t| {
                    t.album = album.name.clone();
                    t.album_id = album.id.clone();
                    t.year = album.year.clone();
                    t
                })
            });
            out.extend(p.items);
            if !p.has_more || offset > 500 {
                break;
            }
            offset += 50;
        }
        Ok(out)
    }
}

fn page_of(block: &Value, f: impl Fn(&Value) -> Option<Item>) -> Page {
    let items: Vec<Item> = block
        .get("items")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(&f).collect())
        .unwrap_or_default();
    Page {
        items,
        total: block.get("total").and_then(Value::as_u64).unwrap_or(0),
        has_more: block.get("next").is_some_and(|n| !n.is_null()),
    }
}

#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Spotify API {}: {}", self.status, self.message)
    }
}

impl std::error::Error for ApiError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_track_with_album_and_artists() {
        let v = json!({
            "id": "abc", "uri": "spotify:track:abc", "name": "Song", "type": "track",
            "duration_ms": 201000, "explicit": true, "popularity": 77,
            "artists": [{"name": "A"}, {"name": "B"}],
            "album": {"id": "al1", "name": "Record", "release_date": "1999-04-01"}
        });
        let t = parse_item(Kind::Track, &v).unwrap();
        assert_eq!(t.artist, "A, B");
        assert_eq!(t.album, "Record");
        assert_eq!(t.year, "1999");
        assert_eq!(t.popularity, Some(77));
        assert!(t.explicit && t.playable);
    }

    #[test]
    fn tolerates_missing_popularity_and_skips_episodes_and_local_files() {
        let t = parse_item(Kind::Track, &json!({"uri": "spotify:track:x", "name": "N"})).unwrap();
        assert_eq!(t.popularity, None);
        let ep = json!({"uri": "spotify:episode:e", "name": "Pod", "type": "episode"});
        assert!(parse_item(Kind::Track, &ep).is_none());
        let local = json!({"uri": "spotify:local:a:b:c:1", "name": "L", "is_local": true});
        assert!(!parse_item(Kind::Track, &local).unwrap().playable);
        assert!(parse_item(Kind::Track, &Value::Null).is_none());
    }

    #[test]
    fn playlist_count_from_new_and_old_shapes() {
        let new = json!({"uri": "spotify:playlist:p", "name": "P", "owner": {"id": "u1"}, "items": {"total": 12}});
        let old = json!({"uri": "spotify:playlist:p", "name": "P", "owner": {"display_name": "Me"}, "tracks": {"total": 5}});
        let a = parse_item(Kind::Playlist, &new).unwrap();
        let b = parse_item(Kind::Playlist, &old).unwrap();
        assert_eq!((a.count, a.owner.as_str()), (Some(12), "u1"));
        assert_eq!((b.count, b.owner.as_str()), (Some(5), "Me"));
    }

    #[test]
    fn page_reads_playlist_entries_under_item_or_track() {
        let v = json!({
            "items": [
                {"item": {"uri": "spotify:track:1", "name": "One"}},
                {"track": {"uri": "spotify:track:2", "name": "Two"}},
                {"track": null}
            ],
            "total": 3, "next": "https://api.spotify.com/next"
        });
        let p = page_of(&v, |x| {
            x.get("item").or_else(|| x.get("track")).and_then(|t| parse_item(Kind::Track, t))
        });
        assert_eq!(p.items.len(), 2);
        assert!(p.has_more);
        assert_eq!(p.total, 3);
    }
}

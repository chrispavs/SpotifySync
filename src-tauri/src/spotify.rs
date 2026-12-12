use anyhow::{anyhow, Context, Result};
use rspotify::{
    http::HttpError,
    model::{ArtistId, PlayableItem, PlaylistId},
    prelude::*,
    scopes, AuthCodeSpotify, ClientError, Config, Credentials, OAuth, Token,
};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::Duration;

use crate::config::{artist_genre_cache_path, token_cache_path, SpotifyCredentials};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyPlaylistSummary {
    pub id: String,
    pub name: String,
    pub track_count: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyTrack {
    /// Primary artist — used for filenames / dedupe keys.
    pub artist: String,
    pub artists: Vec<String>,
    pub title: String,
    pub album: String,
    pub album_artist: String,
    pub cover_url: Option<String>,
    pub release_date: Option<String>,
    pub track_number: Option<u32>,
    pub disc_number: Option<i32>,
    pub duration_ms: Option<u32>,
    pub isrc: Option<String>,
    pub spotify_uri: Option<String>,
    pub spotify_url: Option<String>,
    /// Spotify primary artist id — used later for genre lookup.
    #[serde(default)]
    pub primary_artist_id: Option<String>,
    /// Filled during download/retag, not while listing the playlist.
    #[serde(default)]
    pub genres: Vec<String>,
}

pub async fn create_client(creds: &SpotifyCredentials) -> Result<AuthCodeSpotify> {
    let credentials = Credentials::new(&creds.client_id, &creds.client_secret);
    let oauth = OAuth {
        redirect_uri: creds.redirect_uri.clone(),
        scopes: scopes!("playlist-read-private", "playlist-read-collaborative"),
        ..Default::default()
    };
    let cache_path = token_cache_path()?;
    let config = Config {
        token_cached: true,
        cache_path: cache_path.clone(),
        ..Default::default()
    };

    let spotify = AuthCodeSpotify::with_config(credentials, oauth, config);

    // Prefer existing cache
    if cache_path.exists() {
        if let Ok(raw) = fs::read_to_string(&cache_path) {
            if let Ok(token) = serde_json::from_str::<Token>(&raw) {
                *spotify.token.lock().await.unwrap() = Some(token);
                if spotify.refresh_token().await.is_ok() {
                    return Ok(spotify);
                }
            }
        }
        // Also try rspotify's own cache loader
        let _ = spotify.read_token_cache(true).await;
        if spotify.get_token().lock().await.unwrap().as_ref().is_some() {
            if spotify.refresh_token().await.is_ok() || spotify.current_user().await.is_ok() {
                return Ok(spotify);
            }
        }
    }

    // Interactive login via localhost redirect (GUI-safe; no stdin paste).
    let url = spotify
        .get_authorize_url(false)
        .context("Build Spotify authorize URL")?;
    let code = capture_auth_code(&creds.redirect_uri, &url)
        .await
        .context("Spotify authorization failed")?;
    spotify
        .request_token(&code)
        .await
        .context("Exchange Spotify auth code")?;
    let _ = spotify.write_token_cache().await;
    Ok(spotify)
}

/// Open the Spotify authorize URL and wait for the redirect on the local callback.
async fn capture_auth_code(redirect_uri: &str, authorize_url: &str) -> Result<String> {
    let bind_addr = redirect_bind_addr(redirect_uri)?;

    let listener = TcpListener::bind(&bind_addr)
        .with_context(|| format!("Bind Spotify callback listener on {bind_addr}"))?;
    listener
        .set_nonblocking(false)
        .context("Configure callback listener")?;

    open::that(authorize_url).context("Open Spotify authorize URL in browser")?;

    let code = tokio::task::spawn_blocking(move || -> Result<String> {
        let (mut stream, _) = listener
            .accept()
            .context("Waiting for Spotify redirect (timed out or cancelled)")?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let mut buf = vec![0u8; 8192];
        let n = stream
            .read(&mut buf)
            .context("Read Spotify callback request")?;
        let req = String::from_utf8_lossy(&buf[..n]);
        let first_line = req.lines().next().unwrap_or("");
        // GET /callback?code=...&state=... HTTP/1.1
        let path = first_line.split_whitespace().nth(1).unwrap_or("");
        let code = path
            .split(['?', '&'])
            .find_map(|part| part.strip_prefix("code="))
            .map(|c| c.to_string())
            .ok_or_else(|| anyhow!("No authorization code in Spotify redirect"))?;

        let body = "<html><body style='font-family:sans-serif;background:#111;color:#eee;display:flex;align-items:center;justify-content:center;height:100vh;margin:0'><div><h1>Spotify Sync authorized</h1><p>You can close this tab and return to the app.</p></div></body></html>";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        Ok(code)
    })
    .await
    .context("Auth callback task failed")??;

    Ok(code)
}

fn redirect_bind_addr(redirect_uri: &str) -> Result<String> {
    // Expect http://127.0.0.1:8888/callback
    let without_scheme = redirect_uri
        .strip_prefix("http://")
        .or_else(|| redirect_uri.strip_prefix("https://"))
        .ok_or_else(|| anyhow!("Redirect URI must be http(s): {redirect_uri}"))?;
    let host_port = without_scheme
        .split('/')
        .next()
        .ok_or_else(|| anyhow!("Invalid redirect URI: {redirect_uri}"))?;
    if host_port.contains(':') {
        Ok(host_port.to_string())
    } else {
        Ok(format!("{host_port}:80"))
    }
}

pub async fn list_user_playlists(
    spotify: &AuthCodeSpotify,
) -> Result<Vec<SpotifyPlaylistSummary>> {
    let mut playlists = Vec::new();
    let mut seen = HashSet::new();
    let mut offset = 0u32;
    loop {
        let page = spotify_with_retry("Fetch current user playlists", |_| {}, || {
            spotify.current_user_playlists_manual(Some(50), Some(offset))
        })
        .await?;

        for playlist in page.items {
            let id = playlist.id.id().to_string();
            if !seen.insert(id.clone()) {
                continue;
            }
            #[allow(deprecated)]
            let track_count = playlist.items.total;
            playlists.push(SpotifyPlaylistSummary {
                id,
                name: playlist.name,
                track_count,
            });
        }

        if page.next.is_none() {
            break;
        }
        offset += 50;
    }

    playlists.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(playlists)
}

fn rate_limit_wait_secs(err: &ClientError) -> Option<u64> {
    let ClientError::Http(http) = err else {
        return None;
    };
    let HttpError::StatusCode(resp) = http.as_ref() else {
        return None;
    };
    if resp.status().as_u16() != 429 {
        return None;
    }
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(5);
    Some(retry_after.clamp(1, 60))
}

fn format_spotify_http_error(err: &ClientError) -> String {
    match err {
        ClientError::Http(http) => match http.as_ref() {
            HttpError::StatusCode(resp) => {
                let status = resp.status().as_u16();
                match status {
                    429 => "Spotify API rate limit/quota exceeded (HTTP 429). Wait a minute and try again.".into(),
                    401 => "Spotify authorization expired — reconnect Spotify in Settings.".into(),
                    403 => "Spotify forbidden this playlist request (HTTP 403). Check playlist access.".into(),
                    404 => "Spotify playlist not found (HTTP 404).".into(),
                    other => format!("Spotify HTTP {other}"),
                }
            }
            other => format!("Spotify HTTP error: {other}"),
        },
        other => other.to_string(),
    }
}

async fn spotify_with_retry<T, Fut, F, P>(label: &str, mut on_progress: P, mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = rspotify::ClientResult<T>>,
    P: FnMut(String),
{
    // Keep interactive sync snappy: one short retry, then fail clearly.
    const MAX_ATTEMPTS: u32 = 2;
    const MAX_WAIT_SECS: u64 = 2;

    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match op().await {
            Ok(v) => return Ok(v),
            Err(e) => {
                if let Some(wait) = rate_limit_wait_secs(&e) {
                    if attempt >= MAX_ATTEMPTS {
                        return Err(anyhow!(
                            "{label}: Spotify rate limit/quota exceeded. Wait a minute and retry."
                        ));
                    }
                    let wait = wait.min(MAX_WAIT_SECS);
                    on_progress(format!(
                        "Spotify rate-limited — retrying in {wait}s…"
                    ));
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    continue;
                }
                return Err(anyhow!("{label}: {}", format_spotify_http_error(&e)));
            }
        }
    }
}

pub async fn fetch_playlist_tracks<P>(
    spotify: &AuthCodeSpotify,
    playlist_id: &str,
    mut on_progress: P,
) -> Result<(String, Vec<SpotifyTrack>)>
where
    P: FnMut(String),
{
    let pid = PlaylistId::from_id(playlist_id).map_err(|e| anyhow!("Invalid playlist id: {e}"))?;

    // Skip playlist() metadata — it doubles API usage and is what failed first under 429.
    // sync/retag already fall back to the mapping's saved name when this is empty.
    let name = String::new();

    let mut tracks = Vec::new();
    let mut offset = 0;
    loop {
        if offset == 0 {
            on_progress("Requesting tracks from Spotify…".into());
        } else {
            on_progress(format!("Requesting more tracks from Spotify (offset {offset})…"));
        }
        // Playlist items already include full track objects — no GET /v1/tracks needed
        // (and bulk GET /v1/tracks was removed by Spotify in Feb 2026 anyway).
        let page = spotify_with_retry(
            &format!("Fetch playlist items {playlist_id} offset={offset}"),
            &mut on_progress,
            || spotify.playlist_items_manual(pid.clone(), None, None, Some(50), Some(offset)),
        )
        .await?;

        for item in page.items {
            let playable = item.item;
            if let Some(PlayableItem::Track(track)) = playable {
                if track.is_local {
                    continue;
                }
                let artists: Vec<String> = track
                    .artists
                    .iter()
                    .map(|a| a.name.clone())
                    .filter(|n| !n.is_empty())
                    .collect();
                let artist = artists
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Unknown".into());
                let title = track.name;
                if title.is_empty() && artist == "Unknown" {
                    continue;
                }

                let album_artists: Vec<String> = track
                    .album
                    .artists
                    .iter()
                    .map(|a| a.name.clone())
                    .filter(|n| !n.is_empty())
                    .collect();
                let album_artist = album_artists
                    .first()
                    .cloned()
                    .unwrap_or_else(|| artist.clone());

                let cover_url = track
                    .album
                    .images
                    .iter()
                    .max_by_key(|img| img.width.unwrap_or(0).saturating_mul(img.height.unwrap_or(0)))
                    .map(|img| img.url.clone());

                let isrc = track
                    .external_ids
                    .get("isrc")
                    .cloned()
                    .filter(|s| !s.is_empty());

                let spotify_url = track.external_urls.get("spotify").cloned();
                let spotify_uri = track.id.as_ref().map(|id| id.uri());
                let primary_artist_id = track
                    .artists
                    .first()
                    .and_then(|a| a.id.as_ref().map(|id| id.id().to_string()));

                let duration_ms = {
                    let ms = track.duration.num_milliseconds();
                    if ms > 0 {
                        Some(ms as u32)
                    } else {
                        None
                    }
                };

                tracks.push(SpotifyTrack {
                    artist,
                    artists,
                    title,
                    album: track.album.name,
                    album_artist,
                    cover_url,
                    release_date: track.album.release_date,
                    track_number: Some(track.track_number),
                    disc_number: Some(track.disc_number),
                    duration_ms,
                    isrc,
                    spotify_uri,
                    spotify_url,
                    primary_artist_id,
                    genres: Vec::new(),
                });
            }
        }

        if page.next.is_none() {
            break;
        }
        offset += 50;
    }

    Ok((name, tracks))
}

/// Disk + memory cache for artist genres.
///
/// Note: Spotify removed bulk `GET /v1/artists?ids=` and `GET /v1/tracks?ids=` in Feb 2026,
/// so we cannot batch those lookups. We minimize calls by:
/// - using playlist items (already includes track metadata) instead of per-track GETs
/// - caching artist genres on disk across syncs
/// - fetching each unique artist id at most once per enrich pass
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtistGenreCache {
    /// Spotify artist id -> genres
    #[serde(default)]
    by_id: HashMap<String, Vec<String>>,
    /// Lowercased artist name -> genres (MusicBrainz / name fallback)
    #[serde(default)]
    by_name: HashMap<String, Vec<String>>,
}

fn load_artist_genre_cache() -> ArtistGenreCache {
    let Ok(path) = artist_genre_cache_path() else {
        return ArtistGenreCache::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return ArtistGenreCache::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_artist_genre_cache(cache: &ArtistGenreCache) {
    let Ok(path) = artist_genre_cache_path() else {
        return;
    };
    if let Ok(raw) = serde_json::to_string_pretty(cache) {
        let _ = fs::write(path, raw);
    }
}

/// Resolve genres for tracks right before download/retag (not during playlist listing).
/// Prefer Spotify artist genres; fall back to MusicBrainz artist tags.
pub async fn enrich_genres(spotify: &AuthCodeSpotify, tracks: &mut [SpotifyTrack]) {
    let mut cache = load_artist_genre_cache();
    let mut dirty = false;

    // Unique Spotify artist ids we still need to fetch (bulk endpoint no longer exists).
    let mut pending_ids: Vec<String> = Vec::new();
    let mut pending_seen = HashSet::new();
    for track in tracks.iter() {
        if !track.genres.is_empty() {
            continue;
        }
        if let Some(id) = track.primary_artist_id.as_ref() {
            let needs_fetch = match cache.by_id.get(id) {
                Some(g) if !g.is_empty() => false,
                _ => true,
            };
            if needs_fetch && pending_seen.insert(id.clone()) {
                pending_ids.push(id.clone());
            }
        }
    }

    for id in pending_ids {
        let Ok(artist_id) = ArtistId::from_id(id.as_str()) else {
            cache.by_id.insert(id, Vec::new());
            dirty = true;
            continue;
        };
        let genres = match spotify_with_retry(
            &format!("Fetch artist {id}"),
            |_| {},
            || spotify.artist(artist_id.clone_static()),
        )
        .await
        {
            Ok(artist) => {
                #[allow(deprecated)]
                artist.genres
            }
            Err(_) => Vec::new(),
        };
        cache.by_id.insert(id, genres);
        dirty = true;
    }

    for track in tracks.iter_mut() {
        if !track.genres.is_empty() {
            continue;
        }

        if let Some(id) = track.primary_artist_id.as_ref() {
            if let Some(genres) = cache.by_id.get(id) {
                if !genres.is_empty() {
                    track.genres = genres.clone();
                    continue;
                }
            }
        }

        let name_key = track.artist.trim().to_lowercase();
        if let Some(genres) = cache.by_name.get(&name_key) {
            if !genres.is_empty() {
                track.genres = genres.clone();
                continue;
            }
        }

        let genres = musicbrainz_artist_genres(&track.artist, &mut cache.by_name).await;
        if cache.by_name.contains_key(&name_key) {
            dirty = true;
        }
        track.genres = genres;
    }

    if dirty {
        save_artist_genre_cache(&cache);
    }
}

#[derive(Debug, Deserialize)]
struct MbArtistSearch {
    artists: Option<Vec<MbArtist>>,
}

#[derive(Debug, Deserialize)]
struct MbArtist {
    id: Option<String>,
    score: Option<i32>,
    tags: Option<Vec<MbTag>>,
}

#[derive(Debug, Deserialize)]
struct MbTag {
    name: Option<String>,
    count: Option<i32>,
}

async fn musicbrainz_artist_genres(
    artist_name: &str,
    cache: &mut HashMap<String, Vec<String>>,
) -> Vec<String> {
    let key = artist_name.trim().to_lowercase();
    if key.is_empty() {
        return Vec::new();
    }
    if let Some(cached) = cache.get(&key) {
        return cached.clone();
    }

    let client = match reqwest::Client::builder()
        .user_agent("SpotifySync/0.1.0 (personal DJ library sync; local use)")
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            cache.insert(key, Vec::new());
            return Vec::new();
        }
    };

    // MusicBrainz asks for ≤1 request/second.
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let query = format!("artist:\"{artist_name}\"");
    let search = client
        .get("https://musicbrainz.org/ws/2/artist/")
        .query(&[("query", query.as_str()), ("fmt", "json")])
        .send()
        .await;

    let mut artists = match search {
        Ok(resp) if resp.status().is_success() => match resp.json::<MbArtistSearch>().await {
            Ok(body) => body.artists.unwrap_or_default(),
            Err(_) => Vec::new(),
        },
        _ => Vec::new(),
    };

    let best_idx = artists
        .iter()
        .enumerate()
        .filter(|(_, a)| a.score.unwrap_or(0) >= 50)
        .max_by_key(|(_, a)| a.score.unwrap_or(0))
        .map(|(i, _)| i);

    if let Some(idx) = best_idx {
        let needs_detail = artists[idx]
            .tags
            .as_ref()
            .map(|t| t.is_empty())
            .unwrap_or(true);
        if needs_detail {
            if let Some(id) = artists[idx].id.clone() {
                tokio::time::sleep(Duration::from_millis(1100)).await;
                if let Ok(resp) = client
                    .get(format!("https://musicbrainz.org/ws/2/artist/{id}"))
                    .query(&[("inc", "tags"), ("fmt", "json")])
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(detail) = resp.json::<MbArtist>().await {
                            artists[idx].tags = detail.tags;
                        }
                    }
                }
            }
        }
    }

    let genres = pick_musicbrainz_genres(artist_name, artists);
    cache.insert(key, genres.clone());
    genres
}

fn pick_musicbrainz_genres(artist_name: &str, artists: Vec<MbArtist>) -> Vec<String> {
    let artist_l = artist_name.trim().to_lowercase();
    let Some(artist) = artists
        .into_iter()
        .max_by_key(|a| a.score.unwrap_or(0))
        .filter(|a| a.score.unwrap_or(0) >= 50)
    else {
        return Vec::new();
    };

    const SKIP: &[&str] = &[
        "seen live",
        "english",
        "american",
        "british",
        "male",
        "female",
        "under 2000 listeners",
    ];

    let mut tags: Vec<(i32, String)> = artist
        .tags
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| {
            let name = t.name?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let lower = name.to_lowercase();
            if SKIP.contains(&lower.as_str()) || lower == artist_l {
                return None;
            }
            let count = t.count.unwrap_or(0);
            if count <= 0 {
                return None;
            }
            Some((count, title_case_words(&name)))
        })
        .collect();

    tags.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    tags.into_iter()
        .map(|(_, name)| name)
        .take(5)
        .collect()
}

fn title_case_words(value: &str) -> String {
    value
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn migrate_legacy_token_cache(legacy: PathBuf) -> Result<()> {
    let dest = token_cache_path()?;
    if dest.exists() || !legacy.exists() {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(&legacy, &dest)?;
    Ok(())
}

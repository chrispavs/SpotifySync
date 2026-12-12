use anyhow::Result;
use std::collections::HashSet;
use std::path::PathBuf;

use crate::config::{
    ensure_dir, load_config, save_config, track_key, AppConfig, PlaylistMapping,
};
use crate::download::{delete_local_for_removed, download_missing, mp3_exists, retag_existing};
use crate::spotify::{
    create_client, enrich_genres, fetch_playlist_tracks, migrate_legacy_token_cache, SpotifyTrack,
};

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub playlist_id: String,
    pub playlist_name: String,
    pub downloaded: usize,
    pub failed: usize,
    pub removed_local: usize,
    pub total_tracks: usize,
    pub local_count: usize,
}

pub async fn sync_mapping<F>(mapping_id: &str, mut on_progress: F) -> Result<SyncResult>
where
    F: FnMut(String) + Send,
{
    let mut cfg = load_config()?;
    let mapping = cfg
        .mappings
        .iter()
        .find(|m| m.id == mapping_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Unknown mapping {mapping_id}"))?;

    sync_one(&mut cfg, &mapping, &mut on_progress).await
}

pub async fn sync_all<F>(mut on_progress: F) -> Result<Vec<SyncResult>>
where
    F: FnMut(String) + Send,
{
    let mut cfg = load_config()?;
    let mappings: Vec<_> = cfg.mappings.iter().filter(|m| m.enabled).cloned().collect();
    let mut results = Vec::new();
    for mapping in mappings {
        on_progress(format!("Syncing {}…", mapping.name));
        match sync_one(&mut cfg, &mapping, &mut on_progress).await {
            Ok(r) => results.push(r),
            Err(e) => on_progress(format!("FAIL {}: {e}", mapping.name)),
        }
    }
    Ok(results)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetagResult {
    pub playlist_id: String,
    pub playlist_name: String,
    pub tagged: usize,
    pub missing_local: usize,
    pub total_tracks: usize,
}

pub async fn retag_mapping<F>(mapping_id: &str, mut on_progress: F) -> Result<RetagResult>
where
    F: FnMut(String) + Send,
{
    let cfg = load_config()?;
    let mapping = cfg
        .mappings
        .iter()
        .find(|m| m.id == mapping_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Unknown mapping {mapping_id}"))?;

    let _ = migrate_legacy_token_cache(PathBuf::from(
        r"W:\Produce\_DJ\_Downloader\.spotify_token_cache",
    ));

    on_progress(format!("Authorizing Spotify for {}…", mapping.name));
    let spotify = create_client(&cfg.spotify).await?;

    on_progress(format!("Fetching playlist tracks for {}…", mapping.name));
    let (raw_name, tracks) =
        fetch_playlist_tracks(&spotify, &mapping.id, &mut on_progress).await?;
    let playlist_name = {
        let cleaned = raw_name
            .trim()
            .trim_matches(|c| c == '"' || c == '\u{201c}' || c == '\u{201d}')
            .trim()
            .to_string();
        if cleaned.is_empty() {
            mapping.name.clone()
        } else {
            cleaned
        }
    };

    let folder = PathBuf::from(&mapping.folder);
    ensure_dir(&folder)?;

    let mut local_tracks: Vec<SpotifyTrack> = tracks
        .iter()
        .filter(|t| mp3_exists(&folder, &t.artist, &t.title))
        .cloned()
        .collect();
    let missing_local = tracks.len().saturating_sub(local_tracks.len());

    if !local_tracks.is_empty() {
        on_progress(format!(
            "Looking up genres for {} local track(s)…",
            local_tracks.len()
        ));
        enrich_genres(&spotify, &mut local_tracks).await;
    }

    on_progress(format!(
        "Retagging local files for {} ({} track(s) on Spotify)…",
        playlist_name,
        tracks.len()
    ));
    let (tagged, _) =
        retag_existing(&folder, &local_tracks, &cfg.settings, &mut on_progress)?;

    on_progress(format!(
        "Done retag {}: {tagged} tagged, {missing_local} missing locally",
        playlist_name
    ));

    Ok(RetagResult {
        playlist_id: mapping.id,
        playlist_name,
        tagged,
        missing_local,
        total_tracks: tracks.len(),
    })
}

async fn sync_one<F>(
    cfg: &mut AppConfig,
    mapping: &PlaylistMapping,
    on_progress: &mut F,
) -> Result<SyncResult>
where
    F: FnMut(String) + Send,
{
    let _ = migrate_legacy_token_cache(std::path::PathBuf::from(
        r"W:\Produce\_DJ\_Downloader\.spotify_token_cache",
    ));

    on_progress(format!("Authorizing Spotify for {}…", mapping.name));
    let spotify = create_client(&cfg.spotify).await?;

    on_progress(format!("Fetching playlist tracks for {}…", mapping.name));
    let (raw_name, tracks) =
        fetch_playlist_tracks(&spotify, &mapping.id, &mut *on_progress).await?;
    let playlist_name = {
        let cleaned = raw_name
            .trim()
            .trim_matches(|c| c == '"' || c == '\u{201c}' || c == '\u{201d}')
            .trim()
            .to_string();
        if cleaned.is_empty() {
            mapping.name.clone()
        } else {
            cleaned
        }
    };
    on_progress(format!(
        "{} — {} track(s) on Spotify",
        playlist_name,
        tracks.len()
    ));

    let folder = PathBuf::from(&mapping.folder);
    ensure_dir(&folder)?;

    let current_keys: HashSet<String> = tracks
        .iter()
        .map(|t| track_key(&t.artist, &t.title))
        .collect();

    // Persist name + track list immediately so the UI shows the real playlist
    // while downloads are still running.
    if let Some(m) = cfg.mappings.iter_mut().find(|m| m.id == mapping.id) {
        m.name = playlist_name.clone();
        m.known_tracks = current_keys.iter().cloned().collect();
        m.known_tracks.sort();
    }
    save_config(cfg)?;
    on_progress(format!("META {} ready", playlist_name));

    let previous_keys: HashSet<String> = mapping.known_tracks.iter().cloned().collect();

    let mut removed_local = 0usize;
    if cfg.settings.remove_local_on_playlist_remove && !previous_keys.is_empty() {
        let removed_keys: Vec<_> = previous_keys.difference(&current_keys).cloned().collect();
        let removed_pairs: Vec<(String, String)> = removed_keys
            .iter()
            .filter_map(|k| {
                let mut parts = k.splitn(2, '|');
                let artist = parts.next()?.to_string();
                let title = parts.next()?.to_string();
                Some((artist, title))
            })
            .collect();
        if !removed_pairs.is_empty() {
            on_progress(format!(
                "Removing {} local file(s) no longer on playlist…",
                removed_pairs.len()
            ));
            removed_local = delete_local_for_removed(&folder, &removed_pairs, on_progress);
        }
    }

    let missing: Vec<SpotifyTrack> = tracks
        .iter()
        .filter(|t| !mp3_exists(&folder, &t.artist, &t.title))
        .cloned()
        .collect();

    on_progress(format!(
        "{} — {} missing locally",
        playlist_name,
        missing.len()
    ));

    let previously_not_found: HashSet<String> =
        mapping.youtube_not_found.iter().cloned().collect();

    let (mut to_fetch, skipped): (Vec<_>, Vec<_>) = missing.into_iter().partition(|t| {
        !previously_not_found.contains(&track_key(&t.artist, &t.title))
    });
    for t in &skipped {
        on_progress(format!(
            "skip (not found on YouTube): {} - {}",
            t.artist, t.title
        ));
    }

    let (downloaded, failed, newly_not_found) = if to_fetch.is_empty() {
        (0, 0, Vec::new())
    } else {
        on_progress(format!(
            "Looking up genres for {} track(s)…",
            to_fetch.len()
        ));
        enrich_genres(&spotify, &mut to_fetch).await;
        // Already filtered permanent YouTube misses — pass an empty skip set.
        download_missing(
            &folder,
            &to_fetch,
            &cfg.settings,
            &HashSet::new(),
            on_progress,
        )?
    };

    let local_keys: HashSet<String> = tracks
        .iter()
        .filter(|t| mp3_exists(&folder, &t.artist, &t.title))
        .map(|t| track_key(&t.artist, &t.title))
        .collect();

    let mut youtube_not_found = previously_not_found;
    for key in newly_not_found {
        youtube_not_found.insert(key);
    }
    youtube_not_found.retain(|k| current_keys.contains(k) && !local_keys.contains(k));
    let mut youtube_not_found: Vec<String> = youtube_not_found.into_iter().collect();
    youtube_not_found.sort();
    let not_found_count = youtube_not_found.len();

    let local_count = local_keys.len();

    if let Some(m) = cfg.mappings.iter_mut().find(|m| m.id == mapping.id) {
        m.name = playlist_name.clone();
        m.known_tracks = current_keys.into_iter().collect();
        m.known_tracks.sort();
        m.youtube_not_found = youtube_not_found;
    }
    save_config(cfg)?;

    on_progress(format!(
        "Done {}: +{downloaded} downloaded, {failed} failed, {removed_local} removed, {not_found_count} not found on YouTube, {local_count}/{} local",
        playlist_name,
        tracks.len()
    ));

    Ok(SyncResult {
        playlist_id: mapping.id.clone(),
        playlist_name,
        downloaded,
        failed,
        removed_local,
        total_tracks: tracks.len(),
        local_count,
    })
}

pub fn mapping_local_count(mapping: &PlaylistMapping) -> (usize, usize) {
    let folder = PathBuf::from(&mapping.folder);
    let local = std::fs::read_dir(&folder)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| {
                    e.path()
                        .extension()
                        .and_then(|x| x.to_str())
                        .map(|x| x.eq_ignore_ascii_case("mp3"))
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0);
    let total = if mapping.known_tracks.is_empty() {
        local
    } else {
        mapping.known_tracks.len().max(local)
    };
    (local, total)
}

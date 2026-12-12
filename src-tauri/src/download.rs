use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config::{expected_mp3_name, sanitize_filename, track_key, Settings};
use crate::spotify::SpotifyTrack;
use crate::tools::{resolve_download_helper, resolve_ffmpeg, resolve_yt_dlp};

/// Keep helper CLIs (yt-dlp, download helper) from flashing console windows over the desktop.
fn hide_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadItem {
    artist: String,
    artists: Vec<String>,
    title: String,
    album: String,
    album_artist: String,
    cover_url: Option<String>,
    release_date: Option<String>,
    track_number: Option<u32>,
    disc_number: Option<i32>,
    isrc: Option<String>,
    spotify_uri: Option<String>,
    spotify_url: Option<String>,
    genres: Vec<String>,
    query: String,
    url: Option<String>,
}

impl DownloadItem {
    fn from_track(t: &SpotifyTrack, url: Option<String>) -> Self {
        Self {
            artist: t.artist.clone(),
            artists: if t.artists.is_empty() {
                vec![t.artist.clone()]
            } else {
                t.artists.clone()
            },
            title: t.title.clone(),
            album: t.album.clone(),
            album_artist: if t.album_artist.is_empty() {
                t.artist.clone()
            } else {
                t.album_artist.clone()
            },
            cover_url: t.cover_url.clone(),
            release_date: t.release_date.clone(),
            track_number: t.track_number,
            disc_number: t.disc_number,
            isrc: t.isrc.clone(),
            spotify_uri: t.spotify_uri.clone(),
            spotify_url: t.spotify_url.clone(),
            genres: t.genres.clone(),
            query: format!("{} - {}", t.artist, t.title),
            url,
        }
    }
}

#[derive(Debug, Clone)]
struct YtCandidate {
    id: String,
    title: String,
    channel: String,
    duration_secs: Option<f64>,
}

pub fn resolve_youtube_url(
    artist: &str,
    title: &str,
    duration_ms: Option<u32>,
) -> Result<String> {
    // Prefer audio-oriented queries first so we avoid story-heavy music videos.
    let queries = [
        format!("{artist} - {title} official audio"),
        format!("{artist} - {title} lyrics"),
        format!("{artist} - {title} audio"),
        format!("{artist} - {title}"),
    ];

    let mut best: Option<(i32, YtCandidate)> = None;
    for query in queries {
        for candidate in youtube_search_candidates(&query)? {
            let score = score_youtube_candidate(artist, title, duration_ms, &candidate);
            if score < 0 {
                continue;
            }
            match &best {
                Some((best_score, _)) if *best_score >= score => {}
                _ => best = Some((score, candidate)),
            }
        }
        // Only early-exit when the winner actually contains the track title.
        // "Official audio" alone used to lock onto wrong songs (e.g. Cafuné - Friction).
        if let Some((score, candidate)) = &best {
            if *score >= 80 && youtube_title_has_track(&candidate.title, title) {
                break;
            }
        }
    }

    let (_score, winner) = best.ok_or_else(|| {
        anyhow!("No suitable YouTube audio result for '{artist} - {title}'")
    })?;
    Ok(format!("https://www.youtube.com/watch?v={}", winner.id))
}

fn youtube_search_candidates(query: &str) -> Result<Vec<YtCandidate>> {
    let yt_dlp = resolve_yt_dlp()?;
    let mut cmd = Command::new(&yt_dlp);
    cmd.args([
        "--flat-playlist",
        "--no-download",
        "--skip-download",
        "--print",
        "%(id)s\t%(title)s\t%(channel)s\t%(duration)s",
        &format!("ytsearch8:{query}"),
    ]);
    let output = hide_console(&mut cmd)
        .output()
        .with_context(|| format!("Run yt-dlp for YouTube search ({})", yt_dlp.display()))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("yt-dlp search failed for '{query}': {err}"));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(4, '\t');
        let id = parts.next().unwrap_or("").trim();
        let title = parts.next().unwrap_or("").trim();
        let channel = parts.next().unwrap_or("").trim();
        let duration_raw = parts.next().unwrap_or("").trim();
        if id.is_empty() || title.is_empty() {
            continue;
        }
        // Guard against accidental playlist/radio ids.
        let id = id.split_whitespace().next().unwrap_or(id).to_string();
        let duration_secs = duration_raw
            .parse::<f64>()
            .ok()
            .filter(|d| d.is_finite() && *d > 0.0);
        out.push(YtCandidate {
            id,
            title: title.to_string(),
            channel: channel.to_string(),
            duration_secs,
        });
    }
    Ok(out)
}

fn normalize_match_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            out.push_str(" and ");
            continue;
        }
        if ch.is_alphanumeric() {
            for c in ch.to_lowercase() {
                out.push(c);
            }
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn youtube_title_has_track(youtube_title: &str, track_title: &str) -> bool {
    let hay = normalize_match_text(youtube_title);
    let needle = normalize_match_text(track_title);
    if needle.is_empty() {
        return false;
    }
    if hay.contains(&needle) {
        return true;
    }
    // Allow minor word drops for very short connectors already normalized.
    let tokens: Vec<&str> = needle.split_whitespace().filter(|t| t.len() > 1).collect();
    if tokens.len() >= 2 {
        return tokens.iter().all(|t| hay.contains(t));
    }
    false
}

fn youtube_has_artist(youtube_title: &str, channel: &str, artist: &str) -> bool {
    let artist_n = normalize_match_text(artist);
    if artist_n.is_empty() {
        return false;
    }
    normalize_match_text(youtube_title).contains(&artist_n)
        || normalize_match_text(channel).contains(&artist_n)
}

fn score_youtube_candidate(
    artist: &str,
    track_title: &str,
    expected_ms: Option<u32>,
    candidate: &YtCandidate,
) -> i32 {
    let title = candidate.title.to_lowercase();
    let channel = candidate.channel.to_lowercase();

    // Hard rejects: narrative / promotional video versions.
    const REJECT: &[&str] = &[
        "music video",
        "official video",
        "official mv",
        "(mv)",
        "[mv]",
        " m/v",
        "behind the scenes",
        "making of",
        "documentary",
        "interview",
        "reaction",
        "trailer",
        "teaser",
        "short film",
        "fan video",
    ];
    if REJECT.iter().any(|needle| title.contains(needle)) {
        return -1000;
    }

    // Must look like the requested song. Without this, "Cafuné - Friction (Official Audio)"
    // beats "Friction - Me & You" because "official audio" scored higher than a title match.
    let has_track = youtube_title_has_track(&candidate.title, track_title);
    if !has_track {
        return -1000;
    }
    let has_artist = youtube_has_artist(&candidate.title, &candidate.channel, artist);
    if !has_artist {
        return -1000;
    }

    let mut score = 0;

    if title.contains("official audio") {
        score += 35;
    } else if title.contains("lyrics") || title.contains("lyric video") {
        score += 25;
    } else if title.contains("audio") || title.contains("visualiser") || title.contains("visualizer") {
        score += 20;
    }

    // YouTube Music auto-generated "Topic" channels are usually clean audio.
    if channel.contains("- topic") || channel.ends_with(" topic") {
        score += 45;
    }
    // VEVO uploads are often the cinematic music video.
    if channel.contains("vevo") {
        score -= 25;
    }

    score += 40; // base for confirmed artist+title match
    if normalize_match_text(&candidate.title).contains(&normalize_match_text(track_title)) {
        score += 15; // exact normalized title phrase present
    }

    if let (Some(expected_ms), Some(duration)) = (expected_ms, candidate.duration_secs) {
        let expected = expected_ms as f64 / 1000.0;
        if expected > 0.0 {
            let diff = (duration - expected).abs();
            if diff <= 5.0 {
                score += 45;
            } else if diff <= 15.0 {
                score += 30;
            } else if diff <= 30.0 {
                score += 12;
            }

            // Much longer than Spotify → likely MV with skits / story sections.
            if duration > expected * 1.35 || duration > expected + 45.0 {
                score -= 90;
            }
            // Much shorter → wrong cut / snippet.
            if duration < expected * 0.7 && expected - duration > 25.0 {
                score -= 50;
            }
        }
    }

    score
}

#[cfg(test)]
mod youtube_score_tests {
    use super::*;

    fn cand(title: &str, channel: &str, duration_secs: f64) -> YtCandidate {
        YtCandidate {
            id: "x".into(),
            title: title.into(),
            channel: channel.into(),
            duration_secs: Some(duration_secs),
        }
    }

    #[test]
    fn rejects_cafune_friction_for_me_and_you() {
        let score = score_youtube_candidate(
            "Friction",
            "Me & You",
            Some(161_000),
            &cand("Cafuné - Friction (Official Audio)", "CAFUNÉ", 188.0),
        );
        assert!(score < 0, "score={score}");
    }

    #[test]
    fn accepts_ukf_me_and_you() {
        let score = score_youtube_candidate(
            "Friction",
            "Me & You",
            Some(161_000),
            &cand("Friction - Me & You", "UKF Drum & Bass", 161.0),
        );
        assert!(score >= 80, "score={score}");
    }

    #[test]
    fn accepts_ampersand_variants() {
        assert!(youtube_title_has_track(
            "Friction - Me and You [Official Visualiser]",
            "Me & You"
        ));
    }
}

pub fn local_mp3_path(folder: &Path, artist: &str, title: &str) -> PathBuf {
    folder.join(expected_mp3_name(artist, title))
}

pub fn mp3_exists(folder: &Path, artist: &str, title: &str) -> bool {
    let path = local_mp3_path(folder, artist, title);
    path.exists()
        && path
            .metadata()
            .map(|m| m.len() > 50_000)
            .unwrap_or(false)
}

/// Returns `(downloaded_ok, download_failed, youtube_not_found_keys)`.
pub fn download_missing<F>(
    folder: &Path,
    tracks: &[SpotifyTrack],
    settings: &Settings,
    skip_youtube: &HashSet<String>,
    on_progress: &mut F,
) -> Result<(usize, usize, Vec<String>)>
where
    F: FnMut(String),
{
    fs::create_dir_all(folder)?;

    let mut items = Vec::new();
    let mut not_found = Vec::new();
    for t in tracks {
        let key = track_key(&t.artist, &t.title);
        if mp3_exists(folder, &t.artist, &t.title) {
            on_progress(format!("exists: {} - {}", t.artist, t.title));
            continue;
        }
        if skip_youtube.contains(&key) {
            on_progress(format!(
                "skip (not found on YouTube): {} - {}",
                t.artist, t.title
            ));
            continue;
        }
        on_progress(format!("search: {} - {}", t.artist, t.title));
        match resolve_youtube_url(&t.artist, &t.title, t.duration_ms) {
            Ok(url) => items.push(DownloadItem::from_track(t, Some(url))),
            Err(e) => {
                on_progress(format!(
                    "FAIL search: {} - {}: {}",
                    t.artist, t.title, e
                ));
                not_found.push(key);
            }
        }
    }

    if items.is_empty() {
        return Ok((0, 0, not_found));
    }

    on_progress(format!("Downloading {} track(s)…", items.len()));
    run_batch_helper(folder, &items, settings, false, on_progress)?;

    let mut ok = 0usize;
    let mut fail = 0usize;
    for item in &items {
        if mp3_exists(folder, &item.artist, &item.title) {
            ok += 1;
        } else {
            fail += 1;
            on_progress(format!(
                "FAIL download: {} - {}",
                item.artist, item.title
            ));
        }
    }
    Ok((ok, fail, not_found))
}

/// Rewrite Spotify metadata on existing local MP3s without re-downloading or renaming.
pub fn retag_existing<F>(
    folder: &Path,
    tracks: &[SpotifyTrack],
    settings: &Settings,
    on_progress: &mut F,
) -> Result<(usize, usize)>
where
    F: FnMut(String),
{
    fs::create_dir_all(folder)?;

    let mut items = Vec::new();
    let mut missing = 0usize;
    for t in tracks {
        if mp3_exists(folder, &t.artist, &t.title) {
            items.push(DownloadItem::from_track(t, None));
        } else {
            missing += 1;
            on_progress(format!("skip (no local file): {} - {}", t.artist, t.title));
        }
    }

    if items.is_empty() {
        on_progress("No local files to retag".into());
        return Ok((0, missing));
    }

    on_progress(format!("Retagging {} local file(s)…", items.len()));
    run_batch_helper(folder, &items, settings, true, on_progress)?;
    Ok((items.len(), missing))
}

fn run_batch_helper<F>(
    folder: &Path,
    items: &[DownloadItem],
    settings: &Settings,
    retag_only: bool,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(String),
{
    let tmp_dir = std::env::temp_dir().join("spotify-sync");
    fs::create_dir_all(&tmp_dir)?;
    let json_path = tmp_dir.join(format!("batch-{}.json", uuid::Uuid::new_v4()));
    let json = serde_json::to_string_pretty(items)?;
    fs::write(&json_path, &json)?;

    let helper = resolve_download_helper(&settings.youtube_explode_project)?;
    let ffmpeg = resolve_ffmpeg(&settings.ffmpeg_path)?;
    let mut cmd = Command::new(&helper);
    cmd.arg(&json_path)
        .arg(folder)
        .arg(&ffmpeg);
    if retag_only {
        cmd.arg("retag");
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_console(&mut cmd);

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Run download helper {} (ffmpeg {})",
            helper.display(),
            ffmpeg.display()
        )
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("YoutubeExplodeBatch stdout missing"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("YoutubeExplodeBatch stderr missing"))?;
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut buf);
        buf
    });

    for line in BufReader::new(stdout).lines() {
        let line = line.context("Read YoutubeExplodeBatch stdout")?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((_, name)) = trimmed.split_once("wrote:") {
            on_progress(format!("LOCAL wrote: {}", name.trim()));
        } else if let Some((_, name)) = trimmed.split_once("tagged:") {
            on_progress(format!("tagged: {}", name.trim()));
        } else {
            on_progress(trimmed.to_string());
        }
    }

    let status = child.wait().context("Wait for YoutubeExplodeBatch")?;
    let stderr_text = stderr_thread.join().unwrap_or_default();
    if !status.success() && !stderr_text.trim().is_empty() {
        on_progress(format!("download helper stderr: {stderr_text}"));
    }

    let _ = fs::remove_file(&json_path);
    Ok(())
}

pub fn delete_local_for_removed<F>(
    folder: &Path,
    removed: &[(String, String)],
    on_progress: &mut F,
) -> usize
where
    F: FnMut(String),
{
    let mut deleted = 0usize;
    for (artist, title) in removed {
        let path = local_mp3_path(folder, artist, title);
        if path.exists() {
            match fs::remove_file(&path) {
                Ok(()) => {
                    deleted += 1;
                    on_progress(format!(
                        "removed local: {}",
                        sanitize_filename(&format!("{title} - {artist}"))
                    ));
                }
                Err(e) => on_progress(format!("FAIL remove {}: {e}", path.display())),
            }
        }
    }
    deleted
}

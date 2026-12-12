use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyCredentials {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub remove_local_on_playlist_remove: bool,
    pub poll_interval_secs: u64,
    pub ffmpeg_path: String,
    pub youtube_explode_project: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistMapping {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub enabled: bool,
    /// Keys like "artist|title" for tracks we've synced / last saw on Spotify
    #[serde(default)]
    pub known_tracks: Vec<String>,
    /// Track keys that failed YouTube search — skipped on later syncs for now.
    #[serde(default)]
    pub youtube_not_found: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub spotify: SpotifyCredentials,
    pub settings: Settings,
    pub mappings: Vec<PlaylistMapping>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            remove_local_on_playlist_remove: true,
            poll_interval_secs: 300,
            // Empty = use tools bundled next to the app (see scripts/prepare-resources.ps1).
            ffmpeg_path: String::new(),
            youtube_explode_project: String::new(),
        }
    }
}

impl Default for SpotifyCredentials {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            client_secret: String::new(),
            redirect_uri: "http://127.0.0.1:8888/callback".into(),
        }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            // Client ID/secret belong in %APPDATA%\SpotifySync\config.json only — never in source.
            spotify: SpotifyCredentials::default(),
            settings: Settings::default(),
            mappings: vec![],
        }
    }
}

pub fn config_dir() -> Result<PathBuf> {
    let base = dirs::config_dir().context("No config directory")?;
    let dir = base.join("SpotifySync");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.json"))
}

pub fn token_cache_path() -> Result<PathBuf> {
    Ok(config_dir()?.join(".spotify_token_cache.json"))
}

pub fn artist_genre_cache_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("artist_genres.json"))
}

pub fn load_config() -> Result<AppConfig> {
    let path = config_path()?;
    if !path.exists() {
        let cfg = AppConfig::default();
        save_config(&cfg)?;
        return Ok(cfg);
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("Read {}", path.display()))?;
    let cfg: AppConfig = serde_json::from_str(&raw).context("Parse config.json")?;
    Ok(cfg)
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let raw = serde_json::to_string_pretty(cfg)?;
    fs::write(&path, raw).with_context(|| format!("Write {}", path.display()))?;
    Ok(())
}

pub fn sanitize_filename(name: &str) -> String {
    let re = regex::Regex::new(r#"[<>:"/\\|?*]"#).unwrap();
    let cleaned = re.replace_all(name, "");
    let collapsed = regex::Regex::new(r"\s+")
        .unwrap()
        .replace_all(cleaned.trim_matches([' ', '.']), " ");
    if collapsed.is_empty() {
        "track".into()
    } else {
        collapsed.into_owned()
    }
}

pub fn track_key(artist: &str, title: &str) -> String {
    format!("{}|{}", artist.trim().to_lowercase(), title.trim().to_lowercase())
}

pub fn expected_mp3_name(artist: &str, title: &str) -> String {
    format!("{}.mp3", sanitize_filename(&format!("{title} - {artist}")))
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    Ok(())
}

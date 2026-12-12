use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri::{AppHandle, Manager};

static RESOURCE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Capture Tauri's resource directory during app startup.
pub fn init_resource_dir(app: &AppHandle) {
    if let Ok(dir) = app.path().resource_dir() {
        let _ = RESOURCE_DIR.set(dir);
    }
}

fn candidate_resource_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Some(dir) = RESOURCE_DIR.get() {
        roots.push(dir.clone());
        // Map-form bundling can place files at $RESOURCE or $RESOURCE/resources
        roots.push(dir.join("resources"));
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            roots.push(parent.to_path_buf());
            roots.push(parent.join("resources"));
        }
    }

    // `tauri dev` / cargo: look next to the crate manifest.
    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources"));

    roots
}

fn first_existing(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|p| p.is_file())
}

pub fn bundled_tool(file_name: &str) -> Result<PathBuf> {
    let mut candidates = Vec::new();
    for root in candidate_resource_roots() {
        candidates.push(root.join(file_name));
    }
    first_existing(candidates).with_context(|| {
        format!(
            "Bundled tool '{file_name}' not found. Run scripts/prepare-resources.ps1 before building."
        )
    })
}

/// Prefer an explicit override when it exists; otherwise use the bundled copy.
pub fn resolve_tool(override_path: &str, bundled_name: &str) -> Result<PathBuf> {
    let trimmed = override_path.trim();
    if !trimmed.is_empty() {
        let path = PathBuf::from(trimmed);
        if path.is_file() {
            return Ok(path);
        }
        // Allow bare command names only when present on PATH-style lookup later;
        // for absolute/relative overrides that don't exist, fall through to bundled.
        if Path::new(trimmed).components().count() == 1 {
            // e.g. "ffmpeg" — keep as-is for PATH resolution by CreateProcess.
            return Ok(path);
        }
    }
    bundled_tool(bundled_name)
}

pub fn resolve_yt_dlp() -> Result<PathBuf> {
    bundled_tool("yt-dlp.exe").or_else(|_| Ok(PathBuf::from("yt-dlp")))
}

pub fn resolve_ffmpeg(override_path: &str) -> Result<PathBuf> {
    resolve_tool(override_path, "ffmpeg.exe")
}

pub fn resolve_download_helper(override_path: &str) -> Result<PathBuf> {
    resolve_tool(override_path, "YoutubeExplodeBatch.exe").map_err(|e| {
        anyhow!(
            "{e} (or set settings.youtubeExplodeProject to a published helper exe)"
        )
    })
}

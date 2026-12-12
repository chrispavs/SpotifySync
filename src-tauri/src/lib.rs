mod config;
mod download;
mod spotify;
mod sync;
mod tools;

use config::{load_config, save_config, AppConfig, PlaylistMapping, Settings};
use serde::Serialize;
use spotify::SpotifyPlaylistSummary;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use sync::mapping_local_count;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tokio::sync::Mutex;

pub struct AppState {
    pub watching: AtomicBool,
    pub syncing: AtomicBool,
    pub config: Mutex<AppConfig>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiMapping {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub track_count: usize,
    pub local_count: usize,
    pub youtube_not_found_count: usize,
    pub state: String,
    pub last_check: String,
    pub enabled: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiState {
    pub watching: bool,
    pub syncing: bool,
    pub settings: Settings,
    pub mappings: Vec<UiMapping>,
    pub spotify_configured: bool,
    /// Shown in Settings — secret is never sent to the UI.
    pub spotify_client_id: String,
    pub spotify_redirect_uri: String,
}

fn spotify_is_configured(cfg: &AppConfig) -> bool {
    !cfg.spotify.client_id.trim().is_empty() && !cfg.spotify.client_secret.trim().is_empty()
}

fn to_ui_state(state: &AppState, cfg: &AppConfig) -> UiState {
    UiState {
        watching: state.watching.load(Ordering::SeqCst),
        syncing: state.syncing.load(Ordering::SeqCst),
        settings: cfg.settings.clone(),
        mappings: to_ui_mappings(cfg),
        spotify_configured: spotify_is_configured(cfg),
        spotify_client_id: cfg.spotify.client_id.clone(),
        spotify_redirect_uri: cfg.spotify.redirect_uri.clone(),
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivityEvent {
    pub level: String,
    pub message: String,
}

fn emit_activity(app: &AppHandle, level: &str, message: impl Into<String>) {
    let _ = app.emit(
        "activity",
        ActivityEvent {
            level: level.into(),
            message: message.into(),
        },
    );
}

fn progress_should_refresh(msg: &str) -> bool {
    msg.starts_with("META ") || msg.starts_with("Done ") || msg.starts_with("LOCAL ")
}

fn apply_progress(app: &AppHandle, state: &AppState, msg: String) {
    let level = if msg.starts_with("FAIL") {
        "warn"
    } else if msg.starts_with("Done")
        || msg.starts_with("exists")
        || msg.starts_with("LOCAL ")
        || msg.starts_with("tagged:")
    {
        "ok"
    } else {
        "info"
    };
    if progress_should_refresh(&msg) {
        if let Ok(cfg) = load_config() {
            if let Ok(mut guard) = state.config.try_lock() {
                *guard = cfg;
            }
        }
        let _ = app.emit("state-changed", ());
    }
    emit_activity(app, level, msg);
}

fn to_ui_mappings(cfg: &AppConfig) -> Vec<UiMapping> {
    cfg.mappings
        .iter()
        .map(|m| {
            let (local, total) = mapping_local_count(m);
            let missing = total.saturating_sub(local);
            let state = if !m.enabled {
                "paused"
            } else if missing > 0 {
                "missing"
            } else if local > 0 {
                "synced"
            } else {
                "watching"
            };
            UiMapping {
                id: m.id.clone(),
                name: m.name.clone(),
                folder: m.folder.clone(),
                track_count: total,
                local_count: local,
                youtube_not_found_count: m.youtube_not_found.len(),
                state: state.into(),
                last_check: "—".into(),
                enabled: m.enabled,
            }
        })
        .collect()
}

#[tauri::command]
async fn get_state(state: State<'_, Arc<AppState>>) -> Result<UiState, String> {
    // Prefer disk so mid-sync metadata writes and external edits show up.
    let cfg = match load_config() {
        Ok(cfg) => {
            *state.config.lock().await = cfg.clone();
            cfg
        }
        Err(_) => state.config.lock().await.clone(),
    };
    Ok(to_ui_state(&state, &cfg))
}

#[tauri::command]
async fn save_settings(
    state: State<'_, Arc<AppState>>,
    settings: Settings,
) -> Result<UiState, String> {
    let mut cfg = state.config.lock().await;
    cfg.settings = settings;
    save_config(&cfg).map_err(|e| e.to_string())?;
    Ok(to_ui_state(&state, &cfg))
}

#[tauri::command]
async fn save_spotify_credentials(
    state: State<'_, Arc<AppState>>,
    client_id: String,
    client_secret: String,
    redirect_uri: String,
) -> Result<UiState, String> {
    let mut cfg = state.config.lock().await;
    cfg.spotify.client_id = client_id.trim().to_string();
    let secret = client_secret.trim();
    // Empty secret keeps the existing value so the UI never needs to round-trip it.
    if !secret.is_empty() {
        cfg.spotify.client_secret = secret.to_string();
    }
    let redirect = redirect_uri.trim();
    cfg.spotify.redirect_uri = if redirect.is_empty() {
        "http://127.0.0.1:8888/callback".into()
    } else {
        redirect.to_string()
    };
    if cfg.spotify.client_id.is_empty() || cfg.spotify.client_secret.is_empty() {
        return Err("Spotify Client ID and Client Secret are required".into());
    }
    save_config(&cfg).map_err(|e| e.to_string())?;
    Ok(to_ui_state(&state, &cfg))
}

#[tauri::command]
async fn upsert_mapping(
    state: State<'_, Arc<AppState>>,
    mapping: PlaylistMapping,
) -> Result<UiState, String> {
    let mut cfg = state.config.lock().await;
    if let Some(existing) = cfg.mappings.iter_mut().find(|m| m.id == mapping.id) {
        *existing = mapping;
    } else {
        cfg.mappings.push(mapping);
    }
    save_config(&cfg).map_err(|e| e.to_string())?;
    Ok(to_ui_state(&state, &cfg))
}

#[tauri::command]
async fn remove_mapping(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<UiState, String> {
    let mut cfg = state.config.lock().await;
    cfg.mappings.retain(|m| m.id != id);
    save_config(&cfg).map_err(|e| e.to_string())?;
    Ok(to_ui_state(&state, &cfg))
}

#[tauri::command]
async fn set_mapping_folder(
    state: State<'_, Arc<AppState>>,
    id: String,
    folder: String,
) -> Result<UiState, String> {
    let mut cfg = state.config.lock().await;
    let mapping = cfg
        .mappings
        .iter_mut()
        .find(|m| m.id == id)
        .ok_or_else(|| format!("Unknown mapping {id}"))?;
    mapping.folder = folder;
    save_config(&cfg).map_err(|e| e.to_string())?;
    Ok(to_ui_state(&state, &cfg))
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.dialog().file().set_title("Choose download folder").pick_folder(move |folder| {
        let _ = tx.send(folder);
    });
    let folder = rx.recv().map_err(|e| e.to_string())?;
    Ok(folder.and_then(|p: FilePath| p.into_path().ok()).map(|p| p.to_string_lossy().into_owned()))
}

#[tauri::command]
async fn open_folder(path: String) -> Result<(), String> {
    open::that(&path).map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_watching(state: State<'_, Arc<AppState>>, watching: bool) -> Result<(), String> {
    state.watching.store(watching, Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
async fn authenticate_spotify(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let cfg = state.config.lock().await.clone();
    if !spotify_is_configured(&cfg) {
        return Err(
            "Add your Spotify Client ID and Client Secret in Settings first".into(),
        );
    }
    emit_activity(&app, "info", "Opening Spotify login…");
    spotify::create_client(&cfg.spotify)
        .await
        .map_err(|e| e.to_string())?;
    emit_activity(&app, "ok", "Spotify authorized");
    Ok(())
}

#[tauri::command]
async fn list_unmapped_playlists(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<SpotifyPlaylistSummary>, String> {
    let cfg = state.config.lock().await.clone();
    let spotify = spotify::create_client(&cfg.spotify)
        .await
        .map_err(|e| e.to_string())?;
    let playlists = spotify::list_user_playlists(&spotify)
        .await
        .map_err(|e| e.to_string())?;
    let mapped: HashSet<&str> = cfg.mappings.iter().map(|m| m.id.as_str()).collect();
    Ok(playlists
        .into_iter()
        .filter(|p| !mapped.contains(p.id.as_str()))
        .collect())
}

#[tauri::command]
async fn sync_now(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mapping_id: Option<String>,
) -> Result<(), String> {
    if state
        .syncing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("Sync already running".into());
    }

    let app2 = app.clone();
    let state2 = state.inner().clone();

    tauri::async_runtime::spawn(async move {
        let make_progress = |app: AppHandle, state: Arc<AppState>| {
            move |msg: String| apply_progress(&app, &state, msg)
        };

        let result = if let Some(id) = mapping_id {
            sync::sync_mapping(&id, make_progress(app2.clone(), state2.clone()))
                .await
                .map(|r| vec![r])
        } else {
            sync::sync_all(make_progress(app2.clone(), state2.clone())).await
        };

        match result {
            Ok(results) => {
                if let Ok(cfg) = load_config() {
                    *state2.config.lock().await = cfg;
                }
                emit_activity(
                    &app2,
                    "ok",
                    format!("Sync finished ({} playlist(s))", results.len()),
                );
                let _ = app2.emit("state-changed", ());
            }
            Err(e) => emit_activity(&app2, "warn", format!("Sync error: {e:#}")),
        }

        state2.syncing.store(false, Ordering::SeqCst);
        let _ = app2.emit("state-changed", ());
    });

    Ok(())
}

#[tauri::command]
async fn retag_now(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mapping_id: String,
) -> Result<(), String> {
    if state
        .syncing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("Sync already running".into());
    }

    let app2 = app.clone();
    let state2 = state.inner().clone();

    tauri::async_runtime::spawn(async move {
        let progress = {
            let app = app2.clone();
            let state = state2.clone();
            move |msg: String| apply_progress(&app, &state, msg)
        };

        match sync::retag_mapping(&mapping_id, progress).await {
            Ok(result) => {
                emit_activity(
                    &app2,
                    "ok",
                    format!(
                        "Retag finished for {}: {} tagged, {} missing locally",
                        result.playlist_name, result.tagged, result.missing_local
                    ),
                );
                let _ = app2.emit("state-changed", ());
            }
            Err(e) => emit_activity(&app2, "warn", format!("Retag error: {e}")),
        }

        state2.syncing.store(false, Ordering::SeqCst);
        let _ = app2.emit("state-changed", ());
    });

    Ok(())
}

fn spawn_watcher(app: AppHandle, state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        loop {
            let interval = {
                let cfg = state.config.lock().await;
                Duration::from_secs(cfg.settings.poll_interval_secs.max(60))
            };
            tokio::time::sleep(interval).await;

            if !state.watching.load(Ordering::SeqCst) {
                continue;
            }
            if state.syncing.load(Ordering::SeqCst) {
                continue;
            }

            emit_activity(&app, "info", "Watcher poll — syncing playlists…");
            if state
                .syncing
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                continue;
            }

            let app2 = app.clone();
            let progress = {
                let app2 = app2.clone();
                let state2 = state.clone();
                move |msg: String| apply_progress(&app2, &state2, msg)
            };

            match sync::sync_all(progress).await {
                Ok(_) => {
                    if let Ok(cfg) = load_config() {
                        *state.config.lock().await = cfg;
                    }
                    let _ = app.emit("state-changed", ());
                }
                Err(e) => emit_activity(&app, "warn", format!("Watcher sync failed: {e}")),
            }
            state.syncing.store(false, Ordering::SeqCst);
            let _ = app.emit("state-changed", ());
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let cfg = load_config().unwrap_or_default();
    let state = Arc::new(AppState {
        watching: AtomicBool::new(false),
        syncing: AtomicBool::new(false),
        config: Mutex::new(cfg),
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_settings,
            save_spotify_credentials,
            upsert_mapping,
            remove_mapping,
            set_mapping_folder,
            pick_folder,
            open_folder,
            set_watching,
            authenticate_spotify,
            list_unmapped_playlists,
            sync_now,
            retag_now,
        ])
        .setup(move |app| {
            tools::init_resource_dir(app.handle());
            spawn_watcher(app.handle().clone(), state);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

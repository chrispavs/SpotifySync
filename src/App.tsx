import { useCallback, useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "./App.css";

type SyncState = "synced" | "watching" | "missing" | "paused";
type Page = "sync" | "settings";
type ListTab = "mappings" | "unmapped";

type PlaylistMapping = {
  id: string;
  name: string;
  folder: string;
  trackCount: number;
  localCount: number;
  youtubeNotFoundCount: number;
  state: SyncState;
  lastCheck: string;
  enabled: boolean;
};

type ContextMenuState = {
  mappingId: string;
  x: number;
  y: number;
};

type UnmappedPlaylist = {
  id: string;
  name: string;
  trackCount: number;
};

type Settings = {
  removeLocalOnPlaylistRemove: boolean;
  pollIntervalSecs: number;
  ffmpegPath: string;
  youtubeExplodeProject: string;
};

type UiState = {
  watching: boolean;
  syncing: boolean;
  settings: Settings;
  mappings: PlaylistMapping[];
  spotifyConfigured: boolean;
  spotifyClientId: string;
  spotifyRedirectUri: string;
};

type LogEntry = {
  id: string;
  time: string;
  level: "info" | "ok" | "warn";
  message: string;
};

function stateLabel(state: SyncState): string {
  switch (state) {
    case "synced":
      return "Synced";
    case "watching":
      return "Watching";
    case "missing":
      return "Missing files";
    case "paused":
      return "Paused";
  }
}

function nowTime(): string {
  return new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

export default function App() {
  const [page, setPage] = useState<Page>("sync");
  const [listTab, setListTab] = useState<ListTab>("mappings");
  const [selectedId, setSelectedId] = useState<string>("");
  const [ui, setUi] = useState<UiState | null>(null);
  const [log, setLog] = useState<LogEntry[]>([
    {
      id: "boot",
      time: nowTime(),
      level: "info",
      message: "Spotify Sync ready",
    },
  ]);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [unmapped, setUnmapped] = useState<UnmappedPlaylist[] | null>(null);
  const [unmappedLoading, setUnmappedLoading] = useState(false);
  const [spotifyClientId, setSpotifyClientId] = useState("");
  const [spotifyClientSecret, setSpotifyClientSecret] = useState("");
  const [spotifyRedirectUri, setSpotifyRedirectUri] = useState(
    "http://127.0.0.1:8888/callback",
  );

  const pushLog = useCallback((level: LogEntry["level"], message: string) => {
    setLog((prev) =>
      [
        { id: `${Date.now()}-${Math.random()}`, time: nowTime(), level, message },
        ...prev,
      ].slice(0, 200),
    );
  }, []);

  const refresh = useCallback(async () => {
    try {
      const state = await invoke<UiState>("get_state");
      setUi(state);
      setSpotifyClientId(state.spotifyClientId);
      setSpotifyRedirectUri(
        state.spotifyRedirectUri || "http://127.0.0.1:8888/callback",
      );
      setSelectedId((prev) => {
        if (prev && state.mappings.some((m) => m.id === prev)) return prev;
        return state.mappings[0]?.id ?? "";
      });
    } catch (e) {
      pushLog("warn", `Failed to load state: ${e}`);
    }
  }, [pushLog]);

  const refreshUnmapped = useCallback(async () => {
    setUnmappedLoading(true);
    try {
      const playlists = await invoke<UnmappedPlaylist[]>("list_unmapped_playlists");
      const seen = new Set<string>();
      setUnmapped(
        playlists.filter((p) => {
          if (seen.has(p.id)) return false;
          seen.add(p.id);
          return true;
        }),
      );
    } catch (e) {
      pushLog("warn", `Could not load Spotify playlists: ${e}`);
    } finally {
      setUnmappedLoading(false);
    }
  }, [pushLog]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // Only hit Spotify's playlist list API when the Unmapped tab is open.
  // Re-fetch when mappings change so newly mapped playlists drop out of the list.
  useEffect(() => {
    if (page !== "sync" || listTab !== "unmapped") return;
    void refreshUnmapped();
  }, [page, listTab, refreshUnmapped, ui?.mappings.length]);

  useEffect(() => {
    let unlistenActivity: (() => void) | undefined;
    let unlistenState: (() => void) | undefined;

    void (async () => {
      unlistenActivity = await listen<{ level: string; message: string }>(
        "activity",
        (event) => {
          const level =
            event.payload.level === "ok" || event.payload.level === "warn"
              ? event.payload.level
              : "info";
          pushLog(level, event.payload.message);
        },
      );
      unlistenState = await listen("state-changed", () => {
        void refresh();
      });
    })();

    return () => {
      unlistenActivity?.();
      unlistenState?.();
    };
  }, [pushLog, refresh]);

  const selected = useMemo(
    () => ui?.mappings.find((m) => m.id === selectedId) ?? ui?.mappings[0],
    [ui, selectedId],
  );

  async function setWatching(watching: boolean) {
    await invoke("set_watching", { watching });
    setUi((prev) => (prev ? { ...prev, watching } : prev));
    pushLog("info", watching ? "Watcher enabled" : "Watcher paused");
  }

  async function onSyncNow(mappingId?: string) {
    try {
      await invoke("sync_now", { mappingId: mappingId ?? null });
      pushLog("info", "Sync started");
    } catch (e) {
      pushLog("warn", `Could not start sync: ${e}`);
    }
  }

  async function onRetagLocal(mappingId?: string) {
    const id = mappingId ?? selected?.id;
    if (!id) return;
    const mapping = ui?.mappings.find((m) => m.id === id);
    if (!mapping || mapping.localCount === 0) return;
    try {
      setSelectedId(id);
      setContextMenu(null);
      await invoke("retag_now", { mappingId: id });
      pushLog("info", `Retag started for ${mapping.name}`);
    } catch (e) {
      pushLog("warn", `Could not start retag: ${e}`);
    }
  }

  useEffect(() => {
    if (!contextMenu) return;
    const close = () => setContextMenu(null);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
    };
    window.addEventListener("click", close);
    window.addEventListener("keydown", onKey);
    window.addEventListener("blur", close);
    return () => {
      window.removeEventListener("click", close);
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("blur", close);
    };
  }, [contextMenu]);

  async function onBrowseFolder() {
    if (!selected) return;
    try {
      const folder = await invoke<string | null>("pick_folder");
      if (!folder) return;
      const next = await invoke<UiState>("set_mapping_folder", {
        id: selected.id,
        folder,
      });
      setUi(next);
      pushLog("ok", `Folder updated for ${selected.name}`);
    } catch (e) {
      pushLog("warn", `Folder picker failed: ${e}`);
    }
  }

  async function onOpenFolder() {
    if (!selected) return;
    try {
      await invoke("open_folder", { path: selected.folder });
    } catch (e) {
      pushLog("warn", `Open folder failed: ${e}`);
    }
  }

  async function onRemoveMapping() {
    if (!selected) return;
    if (!window.confirm(`Remove mapping "${selected.name}"?`)) return;
    try {
      const next = await invoke<UiState>("remove_mapping", { id: selected.id });
      setUi(next);
      pushLog("info", `Removed mapping ${selected.name}`);
      await refreshUnmapped();
    } catch (e) {
      pushLog("warn", `Remove failed: ${e}`);
    }
  }

  async function mapPlaylist(id: string, name: string) {
    const folder = await invoke<string | null>("pick_folder");
    if (!folder) return;
    const mapping = {
      id,
      name,
      folder,
      enabled: true,
      knownTracks: [] as string[],
      youtubeNotFound: [] as string[],
    };
    try {
      const next = await invoke<UiState>("upsert_mapping", { mapping });
      setUi(next);
      setSelectedId(id);
      setListTab("mappings");
      setUnmapped((prev) => (prev ? prev.filter((p) => p.id !== id) : prev));
      pushLog("ok", `Mapped ${name}`);
      await onSyncNow(id);
    } catch (e) {
      pushLog("warn", `Map playlist failed: ${e}`);
    }
  }

  async function onMapUnmapped(playlist: UnmappedPlaylist) {
    await mapPlaylist(playlist.id, playlist.name);
  }

  async function onAddPlaylist() {
    const url = window.prompt("Paste Spotify playlist URL or ID");
    if (!url) return;
    const idMatch =
      url.match(/playlist\/([a-zA-Z0-9]+)/)?.[1] ??
      (url.startsWith("spotify:playlist:") ? url.split(":").pop() : null) ??
      (/^[a-zA-Z0-9]+$/.test(url.trim()) ? url.trim() : null);
    if (!idMatch) {
      pushLog("warn", "Could not parse playlist ID");
      return;
    }
    await mapPlaylist(idMatch, `Playlist ${idMatch.slice(0, 8)}…`);
  }

  async function onToggleRemoveLocal(value: boolean) {
    if (!ui) return;
    try {
      const next = await invoke<UiState>("save_settings", {
        settings: { ...ui.settings, removeLocalOnPlaylistRemove: value },
      });
      setUi(next);
      pushLog(
        "info",
        value
          ? "Will remove local files when tracks leave playlists"
          : "Keeping local files when tracks leave playlists",
      );
    } catch (e) {
      pushLog("warn", `Save settings failed: ${e}`);
    }
  }

  async function onSaveSpotifyCredentials() {
    try {
      const next = await invoke<UiState>("save_spotify_credentials", {
        clientId: spotifyClientId,
        clientSecret: spotifyClientSecret,
        redirectUri: spotifyRedirectUri,
      });
      setUi(next);
      setSpotifyClientSecret("");
      pushLog("ok", "Spotify app credentials saved");
    } catch (e) {
      pushLog("warn", `Save Spotify credentials failed: ${e}`);
    }
  }

  async function onAuth() {
    try {
      await invoke("authenticate_spotify");
      pushLog("ok", "Spotify authorized");
      await refreshUnmapped();
    } catch (e) {
      pushLog("warn", `Spotify auth failed: ${e}`);
    }
  }

  const watching = ui?.watching ?? false;
  const syncing = ui?.syncing ?? false;

  return (
    <div className={`app page-${page}`}>
      <div className="atmosphere" aria-hidden="true" />

      <header className="topbar">
        <div className="brand-block">
          <p className="brand">Spotify Sync</p>
          <p className="tagline">Playlist watch · local MP3 folders</p>
        </div>

        <div className="top-actions">
          {page === "sync" && (
            <>
              <button
                type="button"
                className={`watch-toggle ${watching ? "on" : "off"}`}
                onClick={() => void setWatching(!watching)}
                aria-pressed={watching}
              >
                <span className="watch-dot" />
                {watching ? "Watching" : "Paused"}
              </button>
              <button type="button" className="btn primary" onClick={() => void onAddPlaylist()}>
                Add playlist
              </button>
            </>
          )}
          <nav className="page-nav" aria-label="Primary">
            <button
              type="button"
              className={`nav-btn ${page === "sync" ? "active" : ""}`}
              onClick={() => setPage("sync")}
            >
              Sync
            </button>
            <button
              type="button"
              className={`nav-btn ${page === "settings" ? "active" : ""}`}
              onClick={() => setPage("settings")}
            >
              Settings
            </button>
          </nav>
        </div>
      </header>

      {page === "sync" ? (
        <>
          <div className="workspace">
            <section className="mappings" aria-label="Playlist mappings">
              <div className="section-head mappings-head">
                <div className="list-tabs" role="tablist" aria-label="Playlist lists">
                  <button
                    type="button"
                    role="tab"
                    id="tab-mappings"
                    aria-selected={listTab === "mappings"}
                    aria-controls="panel-mappings"
                    className={`list-tab ${listTab === "mappings" ? "active" : ""}`}
                    onClick={() => setListTab("mappings")}
                  >
                    Mappings
                    <span className="list-tab-count">{ui?.mappings.length ?? 0}</span>
                  </button>
                  <button
                    type="button"
                    role="tab"
                    id="tab-unmapped"
                    aria-selected={listTab === "unmapped"}
                    aria-controls="panel-unmapped"
                    className={`list-tab ${listTab === "unmapped" ? "active" : ""}`}
                    onClick={() => setListTab("unmapped")}
                  >
                    Unmapped
                    <span className="list-tab-count">
                      {unmapped === null ? "?" : unmapped.length}
                    </span>
                  </button>
                </div>
                <p>
                  {listTab === "mappings"
                    ? "Spotify playlist → download folder"
                    : unmappedLoading
                      ? "Loading your Spotify playlists…"
                      : "Click a playlist to choose its download folder"}
                </p>
              </div>

              <ul
                className="mapping-list"
                id="panel-mappings"
                role="tabpanel"
                aria-labelledby="tab-mappings"
                hidden={listTab !== "mappings"}
              >
                {(ui?.mappings ?? []).map((m) => {
                  const active = m.id === selected?.id;
                  const gap = m.trackCount - m.localCount;
                  return (
                    <li key={`mapped-${m.id}`}>
                      <button
                        type="button"
                        className={`mapping-row ${active ? "active" : ""} state-${m.state}`}
                        onClick={() => setSelectedId(m.id)}
                        onContextMenu={(e) => {
                          e.preventDefault();
                          setSelectedId(m.id);
                          setContextMenu({ mappingId: m.id, x: e.clientX, y: e.clientY });
                        }}
                      >
                        <div className="mapping-main">
                          <span className="mapping-name">{m.name}</span>
                          <span className="mapping-folder">{m.folder}</span>
                        </div>
                        <div className="mapping-meta">
                          <span className={`pill ${m.state}`}>{stateLabel(m.state)}</span>
                          <span className="counts">
                            {m.localCount}/{m.trackCount}
                            {gap > 0 ? ` · ${gap} missing` : ""}
                          </span>
                          <span className="checked">{m.lastCheck}</span>
                        </div>
                      </button>
                    </li>
                  );
                })}
                {(ui?.mappings ?? []).length === 0 ? (
                  <li className="empty-hint">No mapped playlists yet.</li>
                ) : null}
              </ul>
              <ul
                className="mapping-list"
                id="panel-unmapped"
                role="tabpanel"
                aria-labelledby="tab-unmapped"
                hidden={listTab !== "unmapped"}
              >
                {(unmapped ?? []).map((p) => (
                  <li key={`unmapped-${p.id}`}>
                    <button
                      type="button"
                      className="mapping-row unmapped"
                      disabled={syncing}
                      onClick={() => void onMapUnmapped(p)}
                    >
                      <div className="mapping-main">
                        <span className="mapping-name">{p.name}</span>
                        <span className="mapping-folder">No folder selected</span>
                      </div>
                      <div className="mapping-meta">
                        <span className="pill paused">Unmapped</span>
                        <span className="counts">{p.trackCount} tracks</span>
                      </div>
                    </button>
                  </li>
                ))}
                {unmapped !== null && !unmappedLoading && unmapped.length === 0 ? (
                  <li className="empty-hint">All of your Spotify playlists are mapped.</li>
                ) : null}
              </ul>
            </section>

            <div className="side-stack">
              <aside className="panel detail" aria-label="Selected mapping">
                <div className="section-head">
                  <h2>Detail</h2>
                  <p>Select a mapping to manage</p>
                </div>

                {selected ? (
                  <div className="detail-panel">
                    <h3>{selected.name}</h3>
                    <dl className="detail-grid">
                      <div>
                        <dt>Playlist ID</dt>
                        <dd className="mono">{selected.id}</dd>
                      </div>
                      <div className="folder-field">
                        <dt>Folder</dt>
                        <dd className="folder-value">
                          <span className="mono path">{selected.folder}</span>
                          <button
                            type="button"
                            className="btn folder-browse"
                            title="Choose download folder"
                            onClick={() => void onBrowseFolder()}
                          >
                            Browse
                          </button>
                        </dd>
                      </div>
                      <div>
                        <dt>Coverage</dt>
                        <dd>
                          {selected.localCount} of {selected.trackCount} tracks
                          {(selected.youtubeNotFoundCount ?? 0) > 0 ? (
                            <span className="coverage-not-found">
                              {" "}
                              ({selected.youtubeNotFoundCount} not found on YouTube)
                            </span>
                          ) : null}
                        </dd>
                      </div>
                      <div>
                        <dt>Status</dt>
                        <dd>
                          <span className={`pill ${selected.state}`}>
                            {stateLabel(selected.state)}
                          </span>
                        </dd>
                      </div>
                    </dl>

                    <div className="detail-actions">
                      <button type="button" className="btn ghost" onClick={() => void onOpenFolder()}>
                        Open folder
                      </button>
                      <button
                        type="button"
                        className="btn ghost"
                        disabled={syncing}
                        onClick={() => void onSyncNow(selected.id)}
                      >
                        Sync this
                      </button>
                      <button
                        type="button"
                        className="btn danger"
                        onClick={() => void onRemoveMapping()}
                      >
                        Remove
                      </button>
                    </div>
                  </div>
                ) : (
                  <p className="empty-hint">No playlists mapped yet. Add one to start.</p>
                )}
              </aside>

              <aside className="panel activity" aria-label="Activity log">
                <div className="section-head">
                  <h2>Activity</h2>
                  <p>Live sync events</p>
                </div>
                <ul className="log">
                  {log.map((entry) => (
                    <li key={entry.id} className={`log-line ${entry.level}`}>
                      <span className="log-time">{entry.time}</span>
                      <span className="log-msg">{entry.message}</span>
                    </li>
                  ))}
                </ul>
              </aside>
            </div>
          </div>
        </>
      ) : (
        <section className="settings-page" aria-label="Settings">
          <div className="panel settings-panel">
            <div className="section-head">
              <h2>Settings</h2>
              <p>Sync behavior & Spotify access</p>
            </div>

            <ul className="settings-list">
              <li className="setting-row">
                <div className="setting-copy">
                  <span className="setting-title">
                    Remove songs locally when they&apos;re removed from a playlist
                  </span>
                  <span className="setting-desc">
                    When a track leaves a watched Spotify playlist, delete the matching
                    file from that playlist&apos;s folder.
                  </span>
                </div>
                <button
                  type="button"
                  className={`switch ${ui?.settings.removeLocalOnPlaylistRemove ? "on" : ""}`}
                  role="switch"
                  aria-checked={ui?.settings.removeLocalOnPlaylistRemove ?? true}
                  aria-label="Remove songs locally when they're removed from a playlist"
                  onClick={() =>
                    void onToggleRemoveLocal(!(ui?.settings.removeLocalOnPlaylistRemove ?? true))
                  }
                >
                  <span className="switch-thumb" />
                </button>
              </li>

              <li className="setting-row setting-row-stack">
                <div className="setting-copy">
                  <span className="setting-title">Spotify developer app</span>
                  <span className="setting-desc">
                    Create an app at developer.spotify.com/dashboard. Add redirect URI{" "}
                    <code>http://127.0.0.1:8888/callback</code>. Credentials stay in local
                    config only — never commit them.
                  </span>
                </div>
                <div className="credential-fields">
                  <label className="field">
                    <span>Client ID</span>
                    <input
                      type="text"
                      value={spotifyClientId}
                      onChange={(e) => setSpotifyClientId(e.target.value)}
                      autoComplete="off"
                      spellCheck={false}
                    />
                  </label>
                  <label className="field">
                    <span>Client Secret</span>
                    <input
                      type="password"
                      value={spotifyClientSecret}
                      onChange={(e) => setSpotifyClientSecret(e.target.value)}
                      placeholder={
                        ui?.spotifyConfigured ? "Saved — enter to replace" : "Required"
                      }
                      autoComplete="off"
                      spellCheck={false}
                    />
                  </label>
                  <label className="field">
                    <span>Redirect URI</span>
                    <input
                      type="text"
                      value={spotifyRedirectUri}
                      onChange={(e) => setSpotifyRedirectUri(e.target.value)}
                      autoComplete="off"
                      spellCheck={false}
                    />
                  </label>
                  <button
                    type="button"
                    className="btn primary"
                    onClick={() => void onSaveSpotifyCredentials()}
                  >
                    Save credentials
                  </button>
                </div>
              </li>

              <li className="setting-row">
                <div className="setting-copy">
                  <span className="setting-title">Spotify account</span>
                  <span className="setting-desc">
                    Authorize once so Spotify Sync can read your playlists. A browser
                    window will open.
                  </span>
                </div>
                <button
                  type="button"
                  className="btn ghost"
                  disabled={!ui?.spotifyConfigured}
                  onClick={() => void onAuth()}
                >
                  Sign in
                </button>
              </li>
            </ul>
          </div>
        </section>
      )}

      <footer className="footer">
        <span>Spotify Sync · Tauri + Rust</span>
        <span className="footer-note">
          {syncing ? "Sync in progress…" : "Backend connected"}
        </span>
      </footer>

      {contextMenu
        ? createPortal(
            <div
              className="context-menu"
              style={{ top: contextMenu.y, left: contextMenu.x }}
              role="menu"
              aria-label="More tools"
              onClick={(e) => e.stopPropagation()}
              onContextMenu={(e) => e.preventDefault()}
            >
              <div className="context-menu-label">More tools</div>
              <button
                type="button"
                className="context-menu-item"
                role="menuitem"
                disabled={
                  syncing ||
                  (ui?.mappings.find((m) => m.id === contextMenu.mappingId)?.localCount ?? 0) ===
                    0
                }
                onClick={() => void onRetagLocal(contextMenu.mappingId)}
              >
                Retag local files
              </button>
            </div>,
            document.body,
          )
        : null}
    </div>
  );
}

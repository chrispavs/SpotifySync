# Spotify Sync

Tauri + Rust desktop app that watches Spotify playlists and downloads missing tracks into mapped local folders.

Config: `%APPDATA%\SpotifySync\config.json` (Spotify Client ID/Secret live here — never in git)  
Spotify redirect URI: `http://127.0.0.1:8888/callback`

## Development and Building

Requires Node 20+ (22 recommended), Rust (rustup), and .NET SDK 10+ (to publish the bundled download helper).

### Dev

```bash
nvm use 22
npm install
npm run prepare-resources
npm run tauri dev
```

### Build

```bash
nvm use 22
npm install
npm run build:app
```

Installers land in `src-tauri/target/release/bundle/`. Use `npm run tauri build -- --no-bundle` for the exe only.

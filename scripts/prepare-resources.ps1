# Prepares bundled runtime tools for Tauri packaging.
# Outputs into src-tauri/resources/ (gitignored binaries).

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$resources = Join-Path $root "src-tauri\resources"
$helperProj = Join-Path $root "tools\YoutubeExplodeBatch\YoutubeExplodeBatch.csproj"
$tmp = Join-Path $env:TEMP "spotify-sync-resources"

New-Item -ItemType Directory -Force -Path $resources, $tmp | Out-Null

Write-Host "==> Publishing YoutubeExplodeBatch (self-contained win-x64)"
dotnet publish $helperProj `
  -c Release `
  -r win-x64 `
  --self-contained true `
  -p:PublishSingleFile=true `
  -p:IncludeNativeLibrariesForSelfExtract=true `
  -p:DebugType=none `
  -p:DebugSymbols=false `
  -o (Join-Path $tmp "helper")
Copy-Item -Force (Join-Path $tmp "helper\YoutubeExplodeBatch.exe") (Join-Path $resources "YoutubeExplodeBatch.exe")

Write-Host "==> Fetching yt-dlp.exe"
$ytApi = Invoke-RestMethod -Uri "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest"
$ytAsset = $ytApi.assets | Where-Object { $_.name -eq "yt-dlp.exe" } | Select-Object -First 1
if (-not $ytAsset) { throw "yt-dlp.exe asset not found on latest release" }
$ytOut = Join-Path $resources "yt-dlp.exe"
Invoke-WebRequest -Uri $ytAsset.browser_download_url -OutFile $ytOut -UseBasicParsing

Write-Host "==> Resolving ffmpeg.exe"
$ffmpegOut = Join-Path $resources "ffmpeg.exe"
$localFfmpeg = "C:\Users\Pavs\Desktop\Organization\YoutubeDownloader\ffmpeg.exe"
if (Test-Path $localFfmpeg) {
  Copy-Item -Force $localFfmpeg $ffmpegOut
  Write-Host "    copied local ffmpeg ($([math]::Round((Get-Item $ffmpegOut).Length/1MB,1)) MB)"
} else {
  Write-Host "    downloading FFmpeg essentials build"
  $zipPath = Join-Path $tmp "ffmpeg-essentials.zip"
  Invoke-WebRequest -Uri "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip" -OutFile $zipPath -UseBasicParsing
  $extract = Join-Path $tmp "ffmpeg"
  if (Test-Path $extract) { Remove-Item -Recurse -Force $extract }
  Expand-Archive -Path $zipPath -DestinationPath $extract -Force
  $found = Get-ChildItem $extract -Recurse -Filter "ffmpeg.exe" | Select-Object -First 1
  if (-not $found) { throw "ffmpeg.exe not found inside essentials zip" }
  Copy-Item -Force $found.FullName $ffmpegOut
}

Write-Host "==> Resources ready"
Get-ChildItem $resources -File | ForEach-Object {
  "{0,-28} {1,8:N1} MB" -f $_.Name, ($_.Length / 1MB)
}

using System.Net.Http;
using System.Text.Json;
using System.Text.RegularExpressions;
using TagLib;
using YoutubeExplode;
using YoutubeExplode.Converter;
using YoutubeExplode.Videos.Streams;
using File = System.IO.File;

// Line-buffer stdout so the Tauri app can update Coverage as each track lands
// (redirected stdout is block-buffered by default).
Console.SetOut(new StreamWriter(Console.OpenStandardOutput()) { AutoFlush = true });
Console.SetError(new StreamWriter(Console.OpenStandardError()) { AutoFlush = true });

var urlsPath = args.ElementAtOrDefault(0) ?? @"W:\Produce\_DJ\_Downloader\otherhouse_urls.json";
var outDir = args.ElementAtOrDefault(1) ?? @"W:\Produce\_DJ\House";
var ffmpegPath = args.ElementAtOrDefault(2)
    ?? (File.Exists(@"C:\Users\Pavs\Desktop\Organization\YoutubeDownloader\ffmpeg.exe")
        ? @"C:\Users\Pavs\Desktop\Organization\YoutubeDownloader\ffmpeg.exe"
        : "ffmpeg");
var retagOnly = args.Any(a => string.Equals(a, "retag", StringComparison.OrdinalIgnoreCase));

Directory.CreateDirectory(outDir);

var json = await File.ReadAllTextAsync(urlsPath);
var tracks = JsonSerializer.Deserialize<List<TrackItem>>(json, new JsonSerializerOptions
{
    PropertyNameCaseInsensitive = true
}) ?? [];

using var http = new HttpClient { Timeout = TimeSpan.FromSeconds(30) };
var coverCache = new Dictionary<string, byte[]>(StringComparer.OrdinalIgnoreCase);
var ok = 0;
var fail = 0;

Console.WriteLine($"Tracks: {tracks.Count}");
Console.WriteLine($"Output: {outDir}");
Console.WriteLine(retagOnly ? "Mode: retag-only" : $"FFmpeg: {ffmpegPath}");

if (retagOnly)
{
    for (var i = 0; i < tracks.Count; i++)
    {
        var t = tracks[i];
        var label = $"{t.Artist} - {t.Title}";
        Console.WriteLine($"[{i + 1}/{tracks.Count}] {label}");

        var baseName = Sanitize($"{t.Title} - {t.Artist}");
        var mp3Path = Path.Combine(outDir, baseName + ".mp3");
        if (!File.Exists(mp3Path) || new FileInfo(mp3Path).Length <= 50_000)
        {
            Console.WriteLine("  FAIL tag: local file missing");
            fail++;
            continue;
        }

        try
        {
            await ApplyTagsAsync(mp3Path, t, http, coverCache);
            Console.WriteLine($"  tagged: {Path.GetFileName(mp3Path)}");
            ok++;
        }
        catch (Exception ex)
        {
            Console.WriteLine($"  FAIL tag: {ex.Message}");
            fail++;
        }
    }

    Console.WriteLine($"Done. ok={ok} fail={fail} -> {outDir}");
    return fail == 0 ? 0 : 1;
}

var youtube = new YoutubeClient();

for (var i = 0; i < tracks.Count; i++)
{
    var t = tracks[i];
    var label = $"{t.Artist} - {t.Title}";
    Console.WriteLine($"[{i + 1}/{tracks.Count}] {label}");

    if (string.IsNullOrWhiteSpace(t.Url))
    {
        Console.WriteLine("  SKIP: no URL");
        fail++;
        continue;
    }

    var baseName = Sanitize($"{t.Title} - {t.Artist}");
    var mp3Path = Path.Combine(outDir, baseName + ".mp3");
    if (File.Exists(mp3Path) && new FileInfo(mp3Path).Length > 50_000)
    {
        try
        {
            await ApplyTagsAsync(mp3Path, t, http, coverCache);
            Console.WriteLine($"  exists: {Path.GetFileName(mp3Path)} (tags refreshed)");
        }
        catch (Exception ex)
        {
            Console.WriteLine($"  exists: {Path.GetFileName(mp3Path)} (tag warn: {ex.Message})");
        }
        ok++;
        continue;
    }

    const int maxAttempts = 3;
    Exception? lastError = null;
    var succeeded = false;

    for (var attempt = 1; attempt <= maxAttempts; attempt++)
    {
        try
        {
            if (File.Exists(mp3Path))
                File.Delete(mp3Path);

            var video = await youtube.Videos.GetAsync(t.Url);
            var manifest = await youtube.Videos.Streams.GetManifestAsync(video.Id);
            var audio = manifest.GetAudioOnlyStreams().GetWithHighestBitrate()
                ?? throw new InvalidOperationException("No audio stream");

            // Download best audio as MP3 via the same Converter stack YoutubeDownloader uses
            await youtube.Videos.DownloadAsync(
                [audio],
                new ConversionRequestBuilder(mp3Path)
                    .SetFFmpegPath(ffmpegPath)
                    .SetContainer("mp3")
                    .Build()
            );

            if (!File.Exists(mp3Path) || new FileInfo(mp3Path).Length <= 50_000)
                throw new InvalidOperationException("Downloaded file missing or too small");

            Console.WriteLine($"  wrote: {Path.GetFileName(mp3Path)}" +
                              (attempt > 1 ? $" (attempt {attempt})" : ""));
            ok++;
            succeeded = true;
            break;
        }
        catch (Exception ex)
        {
            lastError = ex;
            try { if (File.Exists(mp3Path)) File.Delete(mp3Path); } catch { /* ignore */ }

            if (attempt < maxAttempts)
            {
                Console.WriteLine($"  retry {attempt}/{maxAttempts}: {ex.Message}");
                await Task.Delay(1500 * attempt);
            }
        }
    }

    if (!succeeded)
    {
        Console.WriteLine($"  FAIL after {maxAttempts} attempts: {lastError?.Message}");
        fail++;
        continue;
    }

    try
    {
        await ApplyTagsAsync(mp3Path, t, http, coverCache);
    }
    catch (Exception ex)
    {
        Console.WriteLine($"  tag warn: {ex.Message}");
    }
}

Console.WriteLine($"Done. ok={ok} fail={fail} -> {outDir}");
return fail == 0 ? 0 : 1;

static string Sanitize(string name)
{
    name = Regex.Replace(name, @"[<>:""/\\|?*]", "");
    name = Regex.Replace(name, @"\s+", " ").Trim(' ', '.');
    return string.IsNullOrWhiteSpace(name) ? "track" : name;
}

static async Task ApplyTagsAsync(
    string mp3Path,
    TrackItem t,
    HttpClient http,
    Dictionary<string, byte[]> coverCache)
{
    using var file = TagLib.File.Create(mp3Path);

    file.Tag.Title = NullIfEmpty(t.Title);
    file.Tag.Album = NullIfEmpty(t.Album);

    var performers = (t.Artists ?? [])
        .Where(a => !string.IsNullOrWhiteSpace(a))
        .Select(a => a.Trim())
        .Distinct(StringComparer.OrdinalIgnoreCase)
        .ToArray();
    if (performers.Length == 0 && !string.IsNullOrWhiteSpace(t.Artist))
        performers = [t.Artist.Trim()];
    file.Tag.Performers = performers;

    var albumArtist = NullIfEmpty(t.AlbumArtist) ?? performers.FirstOrDefault();
    file.Tag.AlbumArtists = string.IsNullOrWhiteSpace(albumArtist) ? [] : [albumArtist];

    if (t.TrackNumber is > 0)
        file.Tag.Track = t.TrackNumber.Value;
    if (t.DiscNumber is > 0)
        file.Tag.Disc = (uint)t.DiscNumber.Value;

    var year = ParseYear(t.ReleaseDate);
    if (year is > 0)
        file.Tag.Year = year.Value;

    var genres = (t.Genres ?? [])
        .Where(g => !string.IsNullOrWhiteSpace(g))
        .Select(g => g.Trim())
        .Distinct(StringComparer.OrdinalIgnoreCase)
        .ToArray();
    if (genres.Length > 0)
        file.Tag.Genres = genres;

    var commentParts = new List<string>();
    if (!string.IsNullOrWhiteSpace(t.SpotifyUri))
        commentParts.Add(t.SpotifyUri.Trim());
    if (!string.IsNullOrWhiteSpace(t.SpotifyUrl))
        commentParts.Add(t.SpotifyUrl.Trim());
    if (commentParts.Count > 0)
        file.Tag.Comment = string.Join(" | ", commentParts);

    if (!string.IsNullOrWhiteSpace(t.Isrc))
    {
        var id3 = (TagLib.Id3v2.Tag?)file.GetTag(TagTypes.Id3v2, true);
        id3?.SetTextFrame("TSRC", t.Isrc.Trim());
    }

    var coverBytes = await GetCoverAsync(t.CoverUrl, http, coverCache);
    if (coverBytes is { Length: > 0 })
    {
        var mime = GuessImageMime(coverBytes, t.CoverUrl);
        file.Tag.Pictures =
        [
            new Picture
            {
                Type = PictureType.FrontCover,
                MimeType = mime,
                Description = "Cover",
                Data = new ByteVector(coverBytes),
            }
        ];
    }

    file.Save();
}

static async Task<byte[]?> GetCoverAsync(
    string? coverUrl,
    HttpClient http,
    Dictionary<string, byte[]> cache)
{
    if (string.IsNullOrWhiteSpace(coverUrl))
        return null;

    if (cache.TryGetValue(coverUrl, out var cached))
        return cached;

    try
    {
        var bytes = await http.GetByteArrayAsync(coverUrl);
        if (bytes.Length > 0)
            cache[coverUrl] = bytes;
        return bytes;
    }
    catch
    {
        return null;
    }
}

static string GuessImageMime(byte[] bytes, string? url)
{
    if (bytes.Length >= 8 &&
        bytes[0] == 0x89 && bytes[1] == 0x50 && bytes[2] == 0x4E && bytes[3] == 0x47)
        return "image/png";
    if (bytes.Length >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF)
        return "image/jpeg";
    if (url?.Contains(".png", StringComparison.OrdinalIgnoreCase) == true)
        return "image/png";
    return "image/jpeg";
}

static uint? ParseYear(string? releaseDate)
{
    if (string.IsNullOrWhiteSpace(releaseDate) || releaseDate.Length < 4)
        return null;
    return uint.TryParse(releaseDate.AsSpan(0, 4), out var year) && year > 0 ? year : null;
}

static string? NullIfEmpty(string? value) =>
    string.IsNullOrWhiteSpace(value) ? null : value.Trim();

sealed class TrackItem
{
    public string Artist { get; set; } = "";
    public List<string>? Artists { get; set; }
    public string Title { get; set; } = "";
    public string Album { get; set; } = "";
    public string AlbumArtist { get; set; } = "";
    public string? CoverUrl { get; set; }
    public string? ReleaseDate { get; set; }
    public uint? TrackNumber { get; set; }
    public int? DiscNumber { get; set; }
    public string? Isrc { get; set; }
    public string? SpotifyUri { get; set; }
    public string? SpotifyUrl { get; set; }
    public List<string>? Genres { get; set; }
    public string Query { get; set; } = "";
    public string? Url { get; set; }
}

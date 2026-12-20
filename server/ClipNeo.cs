using System.Text.Json;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.AspNetCore.SignalR;
using Microsoft.EntityFrameworkCore;
using SyncClipboard.Server.Core.Hubs;
using SyncClipboard.Server.Core.Models;
using SyncClipboard.Server.Core.Services;
using SyncClipboard.Server.Core.Services.History;
using SyncClipboard.Shared.Models;

namespace SyncClipboard.Server.Core.Controllers;

public sealed record Organizer(long Revision, string[] Groups, Dictionary<string,string> Members,
    bool Enabled, int Limit, int Days);
public sealed record DeleteSelection(long Revision, Dictionary<string,long> Items);

// Shares the history writer lock so a concurrent favorite, reuse or move wins over a stale selection.
public sealed class ClipNeoStore(HistoryService history, ServerEnvProvider env, IHubContext<SyncClipboardHub> hub)
{
    private readonly string path = Path.Combine(env.GetDataRootPath(), "clipneo.json");
    private static string Key(HistoryRecordEntity e) => $"{e.Type}-{e.Hash.ToUpperInvariant()}";
    private static readonly SemaphoreSlim Gate = HistoryService.ClipNeoGate;
    private IQueryable<HistoryRecordEntity> Active => history.RecordDbSet
        .Where(e => !e.IsDeleted && e.UserId == HistoryService.HARD_CODED_USER_ID);

    private readonly string formats = Path.Combine(env.GetPersistentDir(), "clipneo-rich");
    public static void DeleteFormat(string root, string hash)
    {
        if (hash.Length != 64 || !hash.All(Uri.IsHexDigit)) return;
        var file = Path.Combine(root, "clipneo-rich", hash.ToUpperInvariant() + ".bin");
        if (File.Exists(file)) File.Delete(file);
    }

    public async Task<string[]> FormatIndex(CancellationToken ct)
    {
        await Gate.WaitAsync(ct);
        try {
            if (!Directory.Exists(formats)) return [];
            var keys = Directory.EnumerateFiles(formats, "*.bin").Select(Path.GetFileNameWithoutExtension).ToHashSet();
            return (await Active.AsNoTracking().Where(e => e.Type == ProfileType.Text)
                .Select(e => e.Hash).ToArrayAsync(ct)).Where(h => keys.Contains(h.ToUpperInvariant()))
                .Select(h => "Text-" + h.ToUpperInvariant()).ToArray();
        } finally { Gate.Release(); }
    }

    public async Task<byte[]?> Format(string hash, byte[]? update, CancellationToken ct)
    {
        hash = hash.ToUpperInvariant();
        var file = Path.Combine(formats, hash + ".bin");
        await Gate.WaitAsync(ct);
        try {
            if (!await Active.AsNoTracking().AnyAsync(e => e.Type == ProfileType.Text && e.Hash == hash, ct)) return null;
            if (update == null)
                return File.Exists(file) ? await File.ReadAllBytesAsync(file, ct) : [];
            if (update.Length == 0) {
                if (!File.Exists(file)) return [];
                File.Delete(file);
            } else {
                Directory.CreateDirectory(formats);
                try {
                    await File.WriteAllBytesAsync(file + ".tmp", update, ct);
                    File.Move(file + ".tmp", file, true);
                } finally { File.Delete(file + ".tmp"); }
            }
            await hub.Clients.All.SendAsync("ClipNeoFormat", "Text-" + hash, update.Length > 0);
            return update;
        } finally { Gate.Release(); }
    }

    public async Task<string?> ImagePath(string hash, CancellationToken ct)
    {
        var record = await Active.AsNoTracking().FirstOrDefaultAsync(
            e => e.Type == ProfileType.Image && EF.Functions.Like(e.Hash, hash), ct);
        return (record?.ToProfile(env.GetPersistentDir()) as SyncClipboard.Shared.Profiles.ImageProfile)?.FullPath;
    }

    private Organizer Read() => File.Exists(path)
        ? JsonSerializer.Deserialize<Organizer>(File.ReadAllBytes(path)) ?? throw new InvalidDataException()
        : new(0, [], [], false, 10000, 7);

    private async Task<Organizer> Save(Organizer value)
    {
        value = value with { Revision = checked(value.Revision + 1) };
        await File.WriteAllBytesAsync(path + ".tmp", JsonSerializer.SerializeToUtf8Bytes(value));
        File.Move(path + ".tmp", path, true);
        await hub.Clients.All.SendAsync("ClipNeoChanged", value);
        return value;
    }

    public async Task<Organizer> Load(CancellationToken ct)
    {
        await Gate.WaitAsync(ct);
        try { return Read(); }
        finally { Gate.Release(); }
    }

    public async Task<Organizer?> Replace(Organizer next, CancellationToken ct)
    {
        await Gate.WaitAsync(ct);
        try {
            if (Read().Revision != next.Revision) return null;
            var keys = (await Active.AsNoTracking().Select(e => new { e.Type, e.Hash }).ToListAsync(ct))
                .Select(e => $"{e.Type}-{e.Hash.ToUpperInvariant()}").ToHashSet();
            foreach (var key in next.Members.Keys.Where(k => !keys.Contains(k)).ToArray())
                next.Members.Remove(key);
            return await Save(next);
        } finally { Gate.Release(); }
    }

    public async Task<int?> Delete(DeleteSelection? selection, bool preview, CancellationToken ct)
    {
        await Gate.WaitAsync(ct);
        try {
            var state = Read();
            if (selection != null && selection.Revision != state.Revision) return null;
            if (selection == null && !preview && !state.Enabled) return 0;
            var query = Active.Where(e => !e.Stared && !e.Pinned);
            var cutoff = DateTime.UtcNow.AddDays(-state.Days);
            if (selection == null)
                query = query.Where(e => e.Type == ProfileType.Text && e.Size > state.Limit && e.LastAccessed <= cutoff);
            else {
                var hashes = selection.Items.Keys.Select(k => k.Split('-').Last()).ToArray();
                query = query.Where(e => hashes.Contains(e.Hash));
            }
            var rows = await query.ToListAsync(ct);
            if (rows.Count == 0) return 0;
            var currentPath = Path.Combine(env.GetDataRootPath(), "SyncClipboard.json");
            var current = File.Exists(currentPath)
                ? JsonSerializer.Deserialize<ProfileDto>(await File.ReadAllTextAsync(currentPath, ct)) : null;
            var remove = new List<HistoryRecordEntity>();
            foreach (var e in rows) {
                var key = Key(e);
                if (current != null && current.Type == e.Type &&
                    string.Equals(current.Hash, e.Hash, StringComparison.OrdinalIgnoreCase)) continue;
                if (selection != null) {
                    if (!selection.Items.TryGetValue(key, out var stamp) ||
                        (e.LastModified.Ticks - DateTime.UnixEpoch.Ticks) / 10 != stamp) continue;
                } else {
                    if (state.Members.ContainsKey(key)) continue;
                    // Size in SyncClipboard counts UTF-16 units. Check actual characters before removing emoji-rich text.
                    if (e.Size <= 2L * state.Limit) {
                        var content = await e.ToProfile(env.GetPersistentDir()).Localize(env.GetPersistentDir(), ct);
                        if (content.Text.EnumerateRunes().Count() <= state.Limit) continue;
                    }
                }
                remove.Add(e);
            }
            if (preview || remove.Count == 0) return remove.Count;
            foreach (var row in remove) await history.MarkForDeletionAsync(row, ct);
            await history.SaveChangesAsync(ct);
            bool changed = false;
            foreach (var row in remove) {
                changed |= state.Members.Remove(Key(row));
                await history.OnRecordDeletedAsync(row, CancellationToken.None);
            }
            if (changed) await Save(state);
            return remove.Count;
        } finally { Gate.Release(); }
    }
}

[ApiController, Authorize, Route("api/clipneo")]
public sealed class ClipNeoController(ClipNeoStore store) : ControllerBase
{
    [HttpGet]
    public Task<Organizer> Get(CancellationToken ct) => store.Load(ct);

    [HttpPut]
    public async Task<IActionResult> Put(Organizer state, CancellationToken ct)
    {
        if (state.Limit is < 1 or > 8000000 || state.Days is < 1 or > 365 ||
            state.Groups.Any(g => string.IsNullOrWhiteSpace(g) || g != g.Trim() || g.Length > 40) ||
            state.Groups.Distinct().Count() != state.Groups.Length ||
            state.Members.Values.Any(g => !state.Groups.Contains(g))) return BadRequest();
        var saved = await store.Replace(state, ct);
        return saved == null ? Conflict() : Ok(saved);
    }

    [HttpPost("delete")]
    public async Task<IActionResult> Delete(DeleteSelection selection, CancellationToken ct)
    {
        var count = await store.Delete(selection, false, ct);
        return count == null ? Conflict() : Ok(count);
    }

    private static readonly SemaphoreSlim ImageGate = new(1, 1);

    [System.Runtime.InteropServices.DllImport("clipneo_thumbnail")]
    private static extern nuint clipneo_thumbnail(byte[] input, nuint length,
        [System.Runtime.InteropServices.Out] byte[] output, nuint capacity);

    [HttpGet("formats")]
    public Task<string[]> FormatIndex(CancellationToken ct) => store.FormatIndex(ct);

    [HttpGet("formats/{hash}")]
    public async Task<IActionResult> GetFormat(string hash, CancellationToken ct)
    {
        if (hash.Length != 64 || !hash.All(Uri.IsHexDigit)) return BadRequest();
        Response.Headers.CacheControl = "private, no-store";
        var data = await store.Format(hash, null, ct);
        return data is { Length: > 0 } ? File(data, "application/octet-stream") : NoContent();
    }

    private const int MaxFormatSize = 8 * 1024 * 1024 + 4;
    [HttpPut("formats/{hash}"), RequestSizeLimit(MaxFormatSize)]
    public async Task<IActionResult> SetFormat(string hash, CancellationToken ct)
    {
        if (hash.Length != 64 || !hash.All(Uri.IsHexDigit) ||
            Request.ContentLength is not long length || length > MaxFormatSize) return BadRequest();
        var data = new byte[length];
        if (length > 0) {
            if (length < 5) return BadRequest();
            await Request.Body.ReadExactlyAsync(data, ct);
            int html = System.Buffers.Binary.BinaryPrimitives.ReadInt32LittleEndian(data);
            if (html < 0 || html > length - 4 ||
                (html < length - 4 && !data.AsSpan(4 + html).StartsWith(@"{\rtf"u8))) return BadRequest();
            try { new System.Text.UTF8Encoding(false, true).GetCharCount(data, 4, html); }
            catch (System.Text.DecoderFallbackException) { return BadRequest(); }
        }
        return await store.Format(hash, data, ct) == null ? Conflict() : NoContent();
    }

    [HttpGet("thumbnail/{hash}")]
    public async Task<IActionResult> Thumbnail(string hash, CancellationToken ct)
    {
        if (hash.Length != 64 || !hash.All(Uri.IsHexDigit)) return BadRequest();
        await ImageGate.WaitAsync(ct);
        try {
            var path = await store.ImagePath(hash, ct);
            if (path == null || !System.IO.File.Exists(path)) return NotFound();
            await using var file = System.IO.File.OpenRead(path);
            if (file.Length > 20 * 1024 * 1024) return StatusCode(413);
            var input = new byte[file.Length];
            await file.ReadExactlyAsync(input, ct);
            var output = new byte[192 * 1024];
            int size = (int)clipneo_thumbnail(input, (nuint)input.Length, output, (nuint)output.Length);
            if (size == 0) return UnprocessableEntity();
            Response.Headers.CacheControl = "private, no-store";
            return File(output[..size], "image/png");
        } catch (FileNotFoundException) { return NotFound(); }
        finally { ImageGate.Release(); }
    }

    [HttpGet("preview")]
    public Task<int?> Preview(CancellationToken ct) => store.Delete(null, true, ct);
}

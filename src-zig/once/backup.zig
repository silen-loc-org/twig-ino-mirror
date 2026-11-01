const std = @import("std");
const util = @import("../util.zig");
const docker = @import("docker.zig");
const model = @import("model.zig");
const Namespace = @import("namespace.zig").Namespace;
const Application = @import("namespace.zig").Application;

pub const APP_SETTINGS_ENTRY = "once.application.json";
pub const VOLUME_SETTINGS_ENTRY = "once.volume.json";
const MAX_SETTINGS_SIZE = 1024 * 1024;

pub const RestoreMetadata = struct {
    app: model.AppSettings,
    volume_keys: model.Keys,
};

pub fn create(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    app: *Application,
    requested_path: []const u8,
) ![]const u8 {
    const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, app.settings.name });
    const keys_json = try model.stringifyKeys(allocator, app.settings.keys);
    _ = try docker.ensureVolume(allocator, volume_name, &.{.{ model.ONCE_LABEL, keys_json }});
    const legacy_label = (try docker.volumeLabel(allocator, volume_name, model.ONCE_LABEL)) orelse
        return util.fail("application volume has no Once label", .{});
    const legacy_keys = try model.parseKeys(allocator, legacy_label);

    var paused = false;
    const hook_exists = try docker.containerPathExists(allocator, app.container_id, "/hooks/pre-backup");
    if (hook_exists) {
        const hook = try docker.execCapture(allocator, app.container_id, &.{"/hooks/pre-backup"});
        if (hook.code != 0 and app.running) {
            try docker.pause(allocator, app.container_id);
            paused = true;
        }
    } else if (app.running) {
        try docker.pause(allocator, app.container_id);
        paused = true;
    }

    const result = writeArchive(allocator, app, legacy_keys, requested_path);
    if (paused) {
        docker.unpause(allocator, app.container_id) catch |err| {
            return util.fail("failed to unpause container after backup: {s}", .{errorText(err)});
        };
    }
    return result;
}

fn writeArchive(
    allocator: std.mem.Allocator,
    app: *Application,
    volume_keys: model.Keys,
    path: []const u8,
) ![]const u8 {
    const storage_tar = try docker.downloadPath(allocator, app.container_id, "/storage");
    const directory = try std.fmt.allocPrint(allocator, "ino-backup-{d}-{d}", .{ std.time.timestamp(), std.crypto.random.int(u32) });
    defer std.fs.cwd().deleteTree(directory) catch {};
    std.fs.cwd().makeDir(directory) catch |err| return util.fail("creating temporary backup directory: {s}", .{@errorName(err)});

    const extracted = try util.runInput(allocator, &.{ "tar", "-C", directory, "-xf", "-" }, storage_tar);
    if (extracted.code != 0) return util.fail("extracting application storage failed: {s}", .{util.trim(extracted.stderr)});
    const storage_path = try std.fmt.allocPrint(allocator, "{s}/storage", .{directory});
    const data_path = try std.fmt.allocPrint(allocator, "{s}/data", .{directory});
    std.fs.cwd().rename(storage_path, data_path) catch {
        std.fs.cwd().makeDir(data_path) catch {};
    };

    const settings_path = try std.fmt.allocPrint(allocator, "{s}/{s}", .{ directory, APP_SETTINGS_ENTRY });
    const volume_path = try std.fmt.allocPrint(allocator, "{s}/{s}", .{ directory, VOLUME_SETTINGS_ENTRY });
    try util.writeFile(settings_path, try model.stringifyAppSettings(allocator, app.settings));
    try util.writeFile(volume_path, try model.stringifyKeys(allocator, volume_keys));

    // Refuse to overwrite an existing backup.
    const existing = std.fs.cwd().createFile(path, .{ .exclusive = true }) catch |err| {
        return util.fail("creating backup archive at `{s}`: {s}", .{ path, @errorName(err) });
    };
    existing.close();
    const archive = util.run(allocator, &.{ "tar", "-C", directory, "-czf", path, APP_SETTINGS_ENTRY, VOLUME_SETTINGS_ENTRY, "data" }) catch |err| {
        std.fs.cwd().deleteFile(path) catch {};
        return util.fail("creating backup archive at `{s}`: {s}", .{ path, @errorName(err) });
    };
    if (archive.code != 0) {
        std.fs.cwd().deleteFile(path) catch {};
        return util.fail("creating backup archive at `{s}`: {s}", .{ path, util.trim(archive.stderr) });
    }
    return path;
}

pub fn readMetadata(allocator: std.mem.Allocator, path: []const u8) !RestoreMetadata {
    const settings = extractEntry(allocator, path, APP_SETTINGS_ENTRY) catch |err| {
        return util.fail("opening restore archive `{s}`: {s}", .{ path, errorText(err) });
    };
    const volume = extractEntry(allocator, path, VOLUME_SETTINGS_ENTRY) catch |err| {
        return util.fail("opening restore archive `{s}`: {s}", .{ path, errorText(err) });
    };
    const app = model.parseAppSettings(allocator, settings) catch {
        return util.fail("parsing application metadata", .{});
    };
    const volume_keys = model.parseKeys(allocator, volume) catch {
        return util.fail("parsing volume metadata", .{});
    };
    if (app.image.len == 0 or app.host.len == 0) {
        return util.fail("application image and host are required", .{});
    }
    return .{ .app = app, .volume_keys = volume_keys };
}

fn extractEntry(allocator: std.mem.Allocator, path: []const u8, entry: []const u8) ![]u8 {
    const result = util.run(allocator, &.{ "tar", "-xOzf", path, entry }) catch |err| {
        return util.fail("reading restore archive: {s}", .{@errorName(err)});
    };
    if (result.code != 0) return util.fail("reading restore archive: {s}", .{util.trim(result.stderr)});
    if (result.stdout.len > MAX_SETTINGS_SIZE) return util.fail("metadata entry {s} is too large", .{entry});
    return result.stdout;
}

pub fn dataArchive(allocator: std.mem.Allocator, path: []const u8) ![]u8 {
    const directory = try std.fmt.allocPrint(allocator, "ino-restore-{d}-{d}", .{ std.time.timestamp(), std.crypto.random.int(u32) });
    defer std.fs.cwd().deleteTree(directory) catch {};
    std.fs.cwd().makeDir(directory) catch |err| return util.fail("creating temporary restore directory: {s}", .{@errorName(err)});
    const extracted = try util.run(allocator, &.{ "tar", "-C", directory, "-xzf", path });
    if (extracted.code != 0) return util.fail("extracting restore archive failed: {s}", .{util.trim(extracted.stderr)});
    const archive = try util.run(allocator, &.{ "tar", "-C", directory, "-cf", "-", "data" });
    if (archive.code != 0) return util.fail("reading restore archive failed: {s}", .{util.trim(archive.stderr)});
    return archive.stdout;
}

pub fn trimOldBackups(allocator: std.mem.Allocator, app_name: []const u8, directory: []const u8) !void {
    var dir = std.fs.cwd().openDir(directory, .{ .iterate = true }) catch |err| {
        return util.fail("reading backup directory `{s}`: {s}", .{ directory, @errorName(err) });
    };
    defer dir.close();
    var iterator = dir.iterate();
    const cutoff = std.time.timestamp() - 30 * 24 * 60 * 60;
    while (try iterator.next()) |entry| {
        if (entry.kind != .file) continue;
        const timestamp = parseBackupTimestamp(app_name, entry.name) orelse continue;
        if (timestamp < cutoff) {
            dir.deleteFile(entry.name) catch {};
        }
    }
    _ = allocator;
}

fn parseBackupTimestamp(app_name: []const u8, filename: []const u8) ?i64 {
    if (!util.startsWith(filename, app_name) or !util.endsWith(filename, ".tar.gz")) return null;
    const rest = filename[app_name.len .. filename.len - ".tar.gz".len];
    if (rest.len != 16 or rest[0] != '-') return null;
    const stamp = rest[1..16];
    if (stamp.len != 15 or stamp[8] != '-') return null;
    const year = std.fmt.parseInt(u16, stamp[0..4], 10) catch return null;
    const month = std.fmt.parseInt(u8, stamp[4..6], 10) catch return null;
    const day = std.fmt.parseInt(u8, stamp[6..8], 10) catch return null;
    const hour = std.fmt.parseInt(u8, stamp[9..11], 10) catch return null;
    const minute = std.fmt.parseInt(u8, stamp[11..13], 10) catch return null;
    const second = std.fmt.parseInt(u8, stamp[13..15], 10) catch return null;
    var days: i64 = 0;
    var y: u16 = 1970;
    while (y < year) : (y += 1) days += if (isLeap(y)) 366 else 365;
    const month_days = [_]u8{ 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31 };
    var m: u8 = 1;
    while (m < month) : (m += 1) {
        days += month_days[m - 1];
        if (m == 2 and isLeap(year)) days += 1;
    }
    days += day - 1;
    return days * 86400 + @as(i64, hour) * 3600 + @as(i64, minute) * 60 + second;
}

fn isLeap(year: u16) bool {
    return (year % 4 == 0 and year % 100 != 0) or year % 400 == 0;
}

fn errorText(err: anyerror) []const u8 {
    return if (err == error.Ino) util.lastError() else @errorName(err);
}

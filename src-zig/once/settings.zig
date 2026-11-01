const std = @import("std");
const util = @import("../util.zig");
const model = @import("model.zig");

pub const SettingsFlags = struct {
    host: ?[]const u8 = null,
    disable_tls: ?bool = null,
    env: []const []const u8 = &.{},
    env_provided: bool = false,
    smtp_server: ?[]const u8 = null,
    smtp_port: ?[]const u8 = null,
    smtp_username: ?[]const u8 = null,
    smtp_password: ?[]const u8 = null,
    smtp_from: ?[]const u8 = null,
    cpus: ?u32 = null,
    memory: ?u32 = null,
    auto_update: ?bool = null,
    backup_path: ?[]const u8 = null,
    auto_backup: ?bool = null,
    registry_username: ?[]const u8 = null,
    registry_password: ?[]const u8 = null,
    registry_password_stdin: bool = false,
};

pub fn parseEnvVars(allocator: std.mem.Allocator, values: []const []const u8) !std.StringHashMap([]const u8) {
    var env = std.StringHashMap([]const u8).init(allocator);
    for (values) |value| {
        const pair = util.splitOnce(value, "=") orelse return util.fail(
            "invalid environment variable {s}: expected KEY=VALUE",
            .{value},
        );
        if (pair[0].len == 0) return util.fail("environment variable key must not be empty", .{});
        try env.put(pair[0], pair[1]);
    }
    return env;
}

pub fn registryHost(image: []const u8) []const u8 {
    const without_digest = if (std.mem.indexOfScalar(u8, image, '@')) |index| image[0..index] else image;
    const first = if (std.mem.indexOfScalar(u8, without_digest, '/')) |index| without_digest[0..index] else without_digest;
    if (std.mem.indexOfScalar(u8, without_digest, '/') != null and
        (std.mem.indexOfScalar(u8, first, '.') != null or std.mem.indexOfScalar(u8, first, ':') != null or util.eql(first, "localhost")))
    {
        return first;
    }
    return "docker.io";
}

fn readPassword(flags: SettingsFlags, allocator: std.mem.Allocator) !?[]const u8 {
    if (flags.registry_password_stdin) {
        const input = std.io.getStdIn().readToEndAlloc(allocator, 1024 * 1024) catch {
            return util.fail("reading registry password", .{});
        };
        return std.mem.trim(u8, input, "\r\n");
    }
    return flags.registry_password;
}

pub fn buildSettings(
    allocator: std.mem.Allocator,
    flags: SettingsFlags,
    name: []const u8,
    image: []const u8,
    host: []const u8,
) !model.AppSettings {
    var settings = model.AppSettings.init(allocator);
    settings.name = name;
    settings.image = image;
    settings.host = host;
    settings.disable_tls = flags.disable_tls orelse false;
    settings.env_vars = try parseEnvVars(allocator, flags.env);
    if (flags.backup_path) |path| {
        if (path.len > 0 and !util.startsWith(path, "/")) {
            return util.fail("backup path must be absolute", .{});
        }
    }
    if ((flags.auto_backup orelse false) and flags.backup_path == null) {
        return util.fail("automatic backups require --backup-path", .{});
    }
    const password = try readPassword(flags, allocator);
    const has_registry = flags.registry_username != null or password != null;
    if (has_registry) {
        const username = flags.registry_username orelse "";
        if (username.len == 0 or password == null or password.?.len == 0) {
            return util.fail("registry username and password must be provided together", .{});
        }
        settings.registry = .{
            .host = registryHost(image),
            .username = username,
            .password = password.?,
        };
    }
    settings.smtp = .{
        .server = flags.smtp_server orelse "",
        .port = flags.smtp_port orelse "",
        .username = flags.smtp_username orelse "",
        .password = flags.smtp_password orelse "",
        .from = flags.smtp_from orelse "",
    };
    settings.resources = .{
        .cpus = flags.cpus orelse 0,
        .memory_mb = flags.memory orelse 0,
    };
    settings.auto_update = flags.auto_update orelse true;
    settings.backup = .{
        .path = flags.backup_path orelse "",
        .auto_backup = flags.auto_backup orelse false,
    };
    return settings;
}

pub fn applyChanges(
    allocator: std.mem.Allocator,
    flags: SettingsFlags,
    existing: model.AppSettings,
    new_image: ?[]const u8,
) !model.AppSettings {
    var settings = existing;
    if (new_image) |image| settings.image = image;
    if (flags.host) |host| settings.host = host;
    if (flags.disable_tls) |value| settings.disable_tls = value;
    if (flags.env_provided) settings.env_vars = try parseEnvVars(allocator, flags.env);
    if (flags.smtp_server) |value| settings.smtp.server = value;
    if (flags.smtp_port) |value| settings.smtp.port = value;
    if (flags.smtp_username) |value| settings.smtp.username = value;
    if (flags.smtp_password) |value| settings.smtp.password = value;
    if (flags.smtp_from) |value| settings.smtp.from = value;
    if (flags.cpus) |value| settings.resources.cpus = value;
    if (flags.memory) |value| settings.resources.memory_mb = value;
    if (flags.auto_update) |value| settings.auto_update = value;
    if (flags.backup_path) |path| {
        if (path.len > 0 and !util.startsWith(path, "/")) {
            return util.fail("backup path must be absolute", .{});
        }
        settings.backup.path = path;
    }
    if (flags.auto_backup) |value| settings.backup.auto_backup = value;

    const registry_changed = flags.registry_username != null or flags.registry_password != null or flags.registry_password_stdin;
    if (registry_changed) {
        const password = (try readPassword(flags, allocator)) orelse "";
        const username = flags.registry_username orelse "";
        if ((username.len == 0) != (password.len == 0)) {
            return util.fail("registry username and password must be provided together", .{});
        }
        if (username.len == 0) {
            settings.registry = .{};
        } else {
            settings.registry = .{
                .host = registryHost(settings.image),
                .username = username,
                .password = password,
            };
        }
    }
    if (settings.backup.auto_backup and settings.backup.path.len == 0) {
        return util.fail("automatic backups require --backup-path", .{});
    }
    return settings;
}

test "derives registry hosts" {
    try std.testing.expectEqualStrings("ghcr.io", registryHost("ghcr.io/basecamp/writebook:latest"));
    try std.testing.expectEqualStrings("localhost:5000", registryHost("localhost:5000/team/app"));
    try std.testing.expectEqualStrings("docker.io", registryHost("basecamp/writebook:latest"));
}

test "parses repeatable environment values" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const env = try parseEnvVars(arena.allocator(), &.{ "A=1", "B=x=y" });
    try std.testing.expectEqualStrings("1", env.get("A").?);
    try std.testing.expectEqualStrings("x=y", env.get("B").?);
    try std.testing.expectError(error.Ino, parseEnvVars(arena.allocator(), &.{"missing-equals"}));
}

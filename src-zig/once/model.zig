const std = @import("std");
const util = @import("../util.zig");

pub const ONCE_LABEL = "once";
pub const SERVER_LABEL = "ino.server";
pub const SERVER_APP_NAME = "ino-server";

pub const Smtp = struct {
    server: []const u8 = "",
    port: []const u8 = "",
    username: []const u8 = "",
    password: []const u8 = "",
    from: []const u8 = "",
};

pub const Resources = struct {
    cpus: u32 = 0,
    memory_mb: u32 = 0,
};

pub const Backup = struct {
    path: []const u8 = "",
    auto_backup: bool = false,
};

pub const Keys = struct {
    secret_key_base: []const u8 = "",
    vapid_public_key: []const u8 = "",
    vapid_private_key: []const u8 = "",

    pub fn isEmpty(self: Keys) bool {
        return self.secret_key_base.len == 0 and self.vapid_public_key.len == 0 and self.vapid_private_key.len == 0;
    }
};

pub const Registry = struct {
    host: []const u8 = "",
    username: []const u8 = "",
    password: []const u8 = "",
};

pub const AppSettings = struct {
    name: []const u8 = "",
    image: []const u8 = "",
    host: []const u8 = "",
    disable_tls: bool = false,
    env_vars: std.StringHashMap([]const u8),
    smtp: Smtp = .{},
    resources: Resources = .{},
    auto_update: bool = false,
    backup: Backup = .{},
    keys: Keys = .{},
    registry: Registry = .{},

    pub fn init(allocator: std.mem.Allocator) AppSettings {
        return .{ .env_vars = std.StringHashMap([]const u8).init(allocator) };
    }

    pub fn tlsEnabled(self: AppSettings) bool {
        return self.host.len > 0 and !self.disable_tls and
            !util.eql(self.host, "localhost") and !util.endsWith(self.host, ".localhost");
    }

    pub fn url(self: AppSettings, proxy: ?ProxySettings) ?[]const u8 {
        if (self.host.len == 0) return null;
        const tls = self.tlsEnabled();
        const scheme: []const u8 = if (tls) "https" else "http";
        const default_port: u16 = if (tls) 443 else 80;
        const configured = if (proxy) |settings| (if (tls) settings.https_port else settings.http_port) else default_port;
        var out = std.ArrayList(u8).init(std.heap.page_allocator);
        out.writer().print("{s}://{s}", .{ scheme, self.host }) catch return null;
        if (configured != 0 and configured != default_port) {
            out.writer().print(":{d}", .{configured}) catch return null;
        }
        return out.items;
    }

    pub fn buildEnv(self: AppSettings, allocator: std.mem.Allocator, proxy: ?ProxySettings) ![][]const u8 {
        var env = std.ArrayList([]const u8).init(allocator);
        try env.append(try std.fmt.allocPrint(allocator, "SECRET_KEY_BASE={s}", .{self.keys.secret_key_base}));
        try env.append(try std.fmt.allocPrint(allocator, "VAPID_PUBLIC_KEY={s}", .{self.keys.vapid_public_key}));
        try env.append(try std.fmt.allocPrint(allocator, "VAPID_PRIVATE_KEY={s}", .{self.keys.vapid_private_key}));
        if (!self.tlsEnabled()) try env.append("DISABLE_SSL=true");
        if (self.resources.cpus > 0) {
            try env.append(try std.fmt.allocPrint(allocator, "NUM_CPUS={d}", .{self.resources.cpus}));
        }
        if (self.url(proxy)) |app_url| {
            try env.append(try std.fmt.allocPrint(allocator, "BASE_URL={s}", .{app_url}));
        }
        if (self.smtp.server.len > 0) {
            try env.append(try std.fmt.allocPrint(allocator, "SMTP_ADDRESS={s}", .{self.smtp.server}));
            try env.append(try std.fmt.allocPrint(allocator, "SMTP_PORT={s}", .{self.smtp.port}));
            try env.append(try std.fmt.allocPrint(allocator, "SMTP_USERNAME={s}", .{self.smtp.username}));
            try env.append(try std.fmt.allocPrint(allocator, "SMTP_PASSWORD={s}", .{self.smtp.password}));
            try env.append(try std.fmt.allocPrint(allocator, "MAILER_FROM_ADDRESS={s}", .{self.smtp.from}));
        }
        var iterator = self.env_vars.iterator();
        while (iterator.next()) |entry| {
            try env.append(try std.fmt.allocPrint(allocator, "{s}={s}", .{ entry.key_ptr.*, entry.value_ptr.* }));
        }
        return env.items;
    }
};

pub const ProxySettings = struct {
    http_port: u16 = 80,
    https_port: u16 = 443,
    metrics_port: u16 = 1318,
};

pub const OperationResult = struct {
    at: []const u8 = "0001-01-01T00:00:00Z",
    err: []const u8 = "",
};

pub const AppState = struct {
    last_backup: OperationResult = .{},
    last_update: OperationResult = .{},
};

pub const OnceState = struct {
    apps: std.StringHashMap(AppState),
    last_self_update: OperationResult = .{},

    pub fn init(allocator: std.mem.Allocator) OnceState {
        return .{ .apps = std.StringHashMap(AppState).init(allocator) };
    }

    pub fn resultDue(result: OperationResult) bool {
        if (result.err.len > 0) return true;
        const timestamp = parseTimestamp(result.at) orelse return true;
        return std.time.timestamp() - timestamp >= 24 * 60 * 60;
    }

    pub fn selfUpdateDue(self: OnceState) bool {
        return resultDue(self.last_self_update);
    }

    pub fn recordSelfUpdate(self: *OnceState, allocator: std.mem.Allocator, err: ?[]const u8) void {
        self.last_self_update = .{ .at = nowTimestamp(allocator), .err = err orelse "" };
    }

    pub fn backupDue(self: OnceState, app_name: []const u8) bool {
        if (self.apps.get(app_name)) |state| return resultDue(state.last_backup);
        return true;
    }

    pub fn updateDue(self: OnceState, app_name: []const u8) bool {
        if (self.apps.get(app_name)) |state| return resultDue(state.last_update);
        return true;
    }

    pub fn recordBackup(self: *OnceState, allocator: std.mem.Allocator, app_name: []const u8, err: ?[]const u8) !void {
        const entry = try self.apps.getOrPut(app_name);
        if (!entry.found_existing) entry.value_ptr.* = .{};
        entry.value_ptr.last_backup = .{ .at = nowTimestamp(allocator), .err = err orelse "" };
    }

    pub fn recordUpdate(self: *OnceState, allocator: std.mem.Allocator, app_name: []const u8, err: ?[]const u8) !void {
        const entry = try self.apps.getOrPut(app_name);
        if (!entry.found_existing) entry.value_ptr.* = .{};
        entry.value_ptr.last_update = .{ .at = nowTimestamp(allocator), .err = err orelse "" };
    }
};

fn nowTimestamp(allocator: std.mem.Allocator) []const u8 {
    const seconds = std.time.timestamp();
    const epoch = std.time.epoch.EpochSeconds{ .secs = @intCast(seconds) };
    const day = epoch.getEpochDay();
    const year_day = day.calculateYearDay();
    const month_day = year_day.calculateMonthDay();
    const seconds_day = epoch.getDaySeconds();
    return std.fmt.allocPrint(allocator, "{d:0>4}-{d:0>2}-{d:0>2}T{d:0>2}:{d:0>2}:{d:0>2}Z", .{
        year_day.year,
        month_day.month.numeric(),
        month_day.day_index + 1,
        seconds_day.getHoursIntoDay(),
        seconds_day.getMinutesIntoHour(),
        seconds_day.getSecondsIntoMinute(),
    }) catch "0001-01-01T00:00:00Z";
}

fn parseTimestamp(value: []const u8) ?i64 {
    if (value.len < 20) return null;
    const year = std.fmt.parseInt(u16, value[0..4], 10) catch return null;
    const month = std.fmt.parseInt(u8, value[5..7], 10) catch return null;
    const day = std.fmt.parseInt(u8, value[8..10], 10) catch return null;
    const hour = std.fmt.parseInt(u8, value[11..13], 10) catch return null;
    const minute = std.fmt.parseInt(u8, value[14..16], 10) catch return null;
    const second = std.fmt.parseInt(u8, value[17..19], 10) catch return null;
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

pub fn parseAppSettings(allocator: std.mem.Allocator, text: []const u8) !AppSettings {
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, text, .{}) catch {
        return util.fail("invalid Once application settings", .{});
    };
    return appSettingsFromValue(allocator, parsed.value);
}

fn objectGet(value: std.json.Value, key: []const u8) ?std.json.Value {
    return switch (value) {
        .object => |object| object.get(key),
        else => null,
    };
}

fn stringField(value: std.json.Value, key: []const u8) []const u8 {
    const item = objectGet(value, key) orelse return "";
    return switch (item) {
        .string => |text| text,
        else => "",
    };
}

fn boolField(value: std.json.Value, key: []const u8) bool {
    const item = objectGet(value, key) orelse return false;
    return switch (item) {
        .bool => |flag| flag,
        else => false,
    };
}

fn intField(value: std.json.Value, key: []const u8) u32 {
    const item = objectGet(value, key) orelse return 0;
    return switch (item) {
        .integer => |number| if (number > 0) @intCast(number) else 0,
        else => 0,
    };
}

fn objectOrEmpty(value: std.json.Value, key: []const u8) std.json.Value {
    return objectGet(value, key) orelse std.json.Value{ .null = {} };
}

fn appSettingsFromValue(allocator: std.mem.Allocator, value: std.json.Value) !AppSettings {
    var settings = AppSettings.init(allocator);
    settings.name = stringField(value, "name");
    settings.image = stringField(value, "image");
    settings.host = stringField(value, "host");
    settings.disable_tls = boolField(value, "disableTLS");
    settings.auto_update = boolField(value, "autoUpdate");
    if (objectGet(value, "env")) |env_value| {
        switch (env_value) {
            .object => |object| {
                var iterator = object.iterator();
                while (iterator.next()) |entry| {
                    try settings.env_vars.put(entry.key_ptr.*, switch (entry.value_ptr.*) {
                        .string => |text| text,
                        else => "",
                    });
                }
            },
            else => {},
        }
    }
    const smtp = objectOrEmpty(value, "smtp");
    settings.smtp = .{
        .server = stringField(smtp, "server"),
        .port = stringField(smtp, "port"),
        .username = stringField(smtp, "username"),
        .password = stringField(smtp, "password"),
        .from = stringField(smtp, "from"),
    };
    const resources = objectOrEmpty(value, "resources");
    settings.resources = .{
        .cpus = intField(resources, "cpus"),
        .memory_mb = intField(resources, "memoryMB"),
    };
    const backup = objectOrEmpty(value, "backup");
    settings.backup = .{
        .path = stringField(backup, "path"),
        .auto_backup = boolField(backup, "autoBackup"),
    };
    const keys = objectOrEmpty(value, "keys");
    settings.keys = .{
        .secret_key_base = stringField(keys, "secretKeyBase"),
        .vapid_public_key = stringField(keys, "vapidPublicKey"),
        .vapid_private_key = stringField(keys, "vapidPrivateKey"),
    };
    const registry = objectOrEmpty(value, "registry");
    settings.registry = .{
        .host = stringField(registry, "host"),
        .username = stringField(registry, "username"),
        .password = stringField(registry, "password"),
    };
    return settings;
}

fn writeJsonString(writer: anytype, value: []const u8) !void {
    try std.json.stringify(value, .{}, writer);
}

pub fn stringifyAppSettings(allocator: std.mem.Allocator, settings: AppSettings) ![]u8 {
    var out = std.ArrayList(u8).init(allocator);
    const writer = out.writer();
    try writer.writeAll("{\"name\":");
    try writeJsonString(writer, settings.name);
    try writer.writeAll(",\"image\":");
    try writeJsonString(writer, settings.image);
    try writer.writeAll(",\"host\":");
    try writeJsonString(writer, settings.host);
    try writer.print(",\"disableTLS\":{},\"env\":{{", .{settings.disable_tls});
    var first = true;
    var iterator = settings.env_vars.iterator();
    while (iterator.next()) |entry| {
        if (!first) try writer.writeByte(',');
        first = false;
        try writeJsonString(writer, entry.key_ptr.*);
        try writer.writeByte(':');
        try writeJsonString(writer, entry.value_ptr.*);
    }
    try writer.print("}},\"smtp\":{{\"server\":", .{});
    try writeJsonString(writer, settings.smtp.server);
    try writer.writeAll(",\"port\":");
    try writeJsonString(writer, settings.smtp.port);
    try writer.writeAll(",\"username\":");
    try writeJsonString(writer, settings.smtp.username);
    try writer.writeAll(",\"password\":");
    try writeJsonString(writer, settings.smtp.password);
    try writer.writeAll(",\"from\":");
    try writeJsonString(writer, settings.smtp.from);
    try writer.print("}},\"resources\":{{\"cpus\":{d},\"memoryMB\":{d}}},\"autoUpdate\":{},\"backup\":{{\"path\":", .{
        settings.resources.cpus, settings.resources.memory_mb, settings.auto_update,
    });
    try writeJsonString(writer, settings.backup.path);
    try writer.print(",\"autoBackup\":{}}},\"keys\":{{\"secretKeyBase\":", .{settings.backup.auto_backup});
    try writeJsonString(writer, settings.keys.secret_key_base);
    try writer.writeAll(",\"vapidPublicKey\":");
    try writeJsonString(writer, settings.keys.vapid_public_key);
    try writer.writeAll(",\"vapidPrivateKey\":");
    try writeJsonString(writer, settings.keys.vapid_private_key);
    try writer.writeAll("},\"registry\":{\"host\":");
    try writeJsonString(writer, settings.registry.host);
    try writer.writeAll(",\"username\":");
    try writeJsonString(writer, settings.registry.username);
    try writer.writeAll(",\"password\":");
    try writeJsonString(writer, settings.registry.password);
    try writer.writeAll("}}");
    return out.items;
}

pub fn stringifyKeys(allocator: std.mem.Allocator, keys: Keys) ![]u8 {
    var out = std.ArrayList(u8).init(allocator);
    const writer = out.writer();
    try writer.writeAll("{\"secretKeyBase\":");
    try writeJsonString(writer, keys.secret_key_base);
    try writer.writeAll(",\"vapidPublicKey\":");
    try writeJsonString(writer, keys.vapid_public_key);
    try writer.writeAll(",\"vapidPrivateKey\":");
    try writeJsonString(writer, keys.vapid_private_key);
    try writer.writeByte('}');
    return out.items;
}

pub fn parseKeys(allocator: std.mem.Allocator, text: []const u8) !Keys {
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, text, .{}) catch {
        return util.fail("invalid Once key metadata", .{});
    };
    return .{
        .secret_key_base = stringField(parsed.value, "secretKeyBase"),
        .vapid_public_key = stringField(parsed.value, "vapidPublicKey"),
        .vapid_private_key = stringField(parsed.value, "vapidPrivateKey"),
    };
}

pub fn parseProxySettings(allocator: std.mem.Allocator, text: []const u8) !ProxySettings {
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, text, .{}) catch {
        return util.fail("invalid Once proxy settings", .{});
    };
    return .{
        .http_port = @intCast(intField(parsed.value, "httpPort")),
        .https_port = @intCast(intField(parsed.value, "httpsPort")),
        .metrics_port = @intCast(intField(parsed.value, "metricsPort")),
    };
}

pub fn stringifyProxySettings(allocator: std.mem.Allocator, settings: ProxySettings) ![]u8 {
    return std.fmt.allocPrint(allocator, "{{\"httpPort\":{d},\"httpsPort\":{d},\"metricsPort\":{d}}}", .{
        settings.http_port, settings.https_port, settings.metrics_port,
    });
}

pub fn parseState(allocator: std.mem.Allocator, text: []const u8) !OnceState {
    var state = OnceState.init(allocator);
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, text, .{}) catch {
        return util.fail("invalid Once state metadata", .{});
    };
    if (objectGet(parsed.value, "apps")) |apps| {
        switch (apps) {
            .object => |object| {
                var iterator = object.iterator();
                while (iterator.next()) |entry| {
                    const app = entry.value_ptr.*;
                    const last_backup = objectOrEmpty(app, "lastBackup");
                    const last_update = objectOrEmpty(app, "lastUpdate");
                    try state.apps.put(entry.key_ptr.*, .{
                        .last_backup = .{
                            .at = stringField(last_backup, "at"),
                            .err = stringField(last_backup, "error"),
                        },
                        .last_update = .{
                            .at = stringField(last_update, "at"),
                            .err = stringField(last_update, "error"),
                        },
                    });
                }
            },
            else => {},
        }
    }
    const self_update = objectOrEmpty(parsed.value, "lastSelfUpdate");
    state.last_self_update = .{
        .at = stringField(self_update, "at"),
        .err = stringField(self_update, "error"),
    };
    return state;
}

pub fn stringifyState(allocator: std.mem.Allocator, state: OnceState) ![]u8 {
    var out = std.ArrayList(u8).init(allocator);
    const writer = out.writer();
    try writer.writeAll("{\"apps\":{");
    var first = true;
    var iterator = state.apps.iterator();
    while (iterator.next()) |entry| {
        if (!first) try writer.writeByte(',');
        first = false;
        try writeJsonString(writer, entry.key_ptr.*);
        try writer.writeAll(":{\"lastBackup\":{\"at\":");
        try writeJsonString(writer, entry.value_ptr.last_backup.at);
        try writer.writeAll(",\"error\":");
        try writeJsonString(writer, entry.value_ptr.last_backup.err);
        try writer.writeAll("},\"lastUpdate\":{\"at\":");
        try writeJsonString(writer, entry.value_ptr.last_update.at);
        try writer.writeAll(",\"error\":");
        try writeJsonString(writer, entry.value_ptr.last_update.err);
        try writer.writeAll("}}");
    }
    try writer.writeAll("},\"lastSelfUpdate\":{\"at\":");
    try writeJsonString(writer, state.last_self_update.at);
    try writer.writeAll(",\"error\":");
    try writeJsonString(writer, state.last_self_update.err);
    try writer.writeAll("}}");
    return out.items;
}

test "parses once application settings" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const settings = try parseAppSettings(arena.allocator(),
        \\{"name":"writer","image":"app:v1","host":"app.localhost","env":{"A":"1"},"resources":{"cpus":2,"memoryMB":512}}
    );
    try std.testing.expectEqualStrings("writer", settings.name);
    try std.testing.expectEqualStrings("1", settings.env_vars.get("A").?);
    try std.testing.expectEqual(@as(u32, 512), settings.resources.memory_mb);
}

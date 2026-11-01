const std = @import("std");
const util = @import("../util.zig");
const docker = @import("docker.zig");
const model = @import("model.zig");
const proxy = @import("proxy.zig");

pub const Application = struct {
    container_id: []const u8,
    settings: model.AppSettings,
    running: bool,
    created: []const u8,
    is_server: bool,

    pub fn url(self: Application, proxy_settings: ?model.ProxySettings) []const u8 {
        return self.settings.url(proxy_settings) orelse "";
    }
};

pub const Namespace = struct {
    name: []const u8,
    applications: std.ArrayList(Application),
    proxy_settings: ?model.ProxySettings,

    pub fn restore(allocator: std.mem.Allocator, requested: []const u8) !Namespace {
        const name = if (requested.len == 0) "once" else requested;
        if (!validName(name)) return util.fail("invalid Once namespace {s}", .{name});
        var namespace = Namespace{
            .name = name,
            .applications = std.ArrayList(Application).init(allocator),
            .proxy_settings = null,
        };
        try namespace.refresh(allocator);
        for (namespace.applications.items) |*app| {
            if (app.settings.keys.isEmpty()) {
                const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ name, app.settings.name });
                if (try docker.volumeLabel(allocator, volume_name, model.ONCE_LABEL)) |label| {
                    if (model.parseKeys(allocator, label)) |keys| {
                        app.settings.keys = keys;
                    } else |_| {}
                }
            }
        }
        return namespace;
    }

    pub fn setup(self: *Namespace, allocator: std.mem.Allocator) !void {
        try docker.ensureNetwork(allocator, self.name);
        try proxy.boot(allocator, self);
    }

    pub fn refresh(self: *Namespace, allocator: std.mem.Allocator) !void {
        const containers = try docker.listContainers(allocator);
        const proxy_name = try std.fmt.allocPrint(allocator, "{s}-proxy", .{self.name});
        const app_prefix = try std.fmt.allocPrint(allocator, "{s}-app-", .{self.name});
        self.applications.clearRetainingCapacity();
        self.proxy_settings = null;

        var apps_by_name = std.StringHashMap(Application).init(allocator);
        for (containers) |container| {
            if (util.eql(container.name, proxy_name)) {
                if (container.labels.get(model.ONCE_LABEL)) |label| {
                    if (label.len > 0) {
                        if (model.parseProxySettings(allocator, label)) |settings| {
                            self.proxy_settings = settings;
                        } else |_| {}
                    }
                }
                continue;
            }
            if (!util.startsWith(container.name, app_prefix)) continue;
            const label = container.labels.get(model.ONCE_LABEL) orelse continue;
            if (label.len == 0) continue;
            const settings = model.parseAppSettings(allocator, label) catch continue;
            const app = Application{
                .container_id = container.id,
                .settings = settings,
                .running = container.running,
                .created = container.created,
                .is_server = if (container.labels.get(model.SERVER_LABEL)) |value| util.eql(value, "true") else false,
            };
            if (apps_by_name.get(settings.name)) |existing| {
                if (std.mem.order(u8, existing.created, app.created) == .lt) {
                    try apps_by_name.put(settings.name, app);
                }
            } else {
                try apps_by_name.put(settings.name, app);
            }
        }

        var iterator = apps_by_name.iterator();
        while (iterator.next()) |entry| {
            try self.applications.append(entry.value_ptr.*);
        }
        std.mem.sort(Application, self.applications.items, {}, struct {
            fn lessThan(_: void, a: Application, b: Application) bool {
                return std.mem.order(u8, a.settings.host, b.settings.host) == .lt;
            }
        }.lessThan);
    }

    pub fn findHost(self: *Namespace, host: []const u8) !*Application {
        for (self.applications.items) |*app| {
            if (util.eql(app.settings.host, host)) return app;
        }
        return util.fail("application not found: {s}", .{host});
    }

    pub fn findName(self: *Namespace, name: []const u8) !*Application {
        for (self.applications.items) |*app| {
            if (util.eql(app.settings.name, name)) return app;
        }
        return util.fail("application not found: {s}", .{name});
    }

    pub fn findServer(self: *Namespace) ?*Application {
        for (self.applications.items) |*app| {
            if (app.is_server) return app;
        }
        return null;
    }
};

pub fn validName(name: []const u8) bool {
    if (name.len == 0) return false;
    if (!std.ascii.isLower(name[0]) and !std.ascii.isDigit(name[0])) return false;
    for (name) |byte| {
        if (!std.ascii.isLower(byte) and !std.ascii.isDigit(byte) and byte != '-') return false;
    }
    return true;
}

test "validates once namespace names" {
    try std.testing.expect(validName("once"));
    try std.testing.expect(validName("my-app-2"));
    try std.testing.expect(!validName("-bad"));
    try std.testing.expect(!validName("Bad"));
    try std.testing.expect(!validName("bad_name"));
}

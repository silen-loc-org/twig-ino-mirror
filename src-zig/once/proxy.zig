const std = @import("std");
const util = @import("../util.zig");
const docker = @import("docker.zig");
const model = @import("model.zig");
const tar = @import("../tar.zig");
const Namespace = @import("namespace.zig").Namespace;
const Application = @import("namespace.zig").Application;

pub const PROXY_IMAGE = "basecamp/kamal-proxy:once-01";
pub const STATE_DIRECTORY = "/home/kamal-proxy/.config/kamal-proxy";
pub const STATE_FILE = "once-state.json";

pub fn boot(allocator: std.mem.Allocator, namespace: *Namespace) !void {
    const proxy_name = try std.fmt.allocPrint(allocator, "{s}-proxy", .{namespace.name});
    const containers = try docker.listContainers(allocator);
    for (containers) |container| {
        if (!util.eql(container.name, proxy_name)) continue;
        if (!container.running) try docker.start(allocator, container.id);
        namespace.proxy_settings = if (container.labels.get(model.ONCE_LABEL)) |label|
            (if (label.len > 0) (model.parseProxySettings(allocator, label) catch null) else null)
        else
            null;
        if (namespace.proxy_settings == null) namespace.proxy_settings = .{};
        return;
    }

    const settings = model.ProxySettings{};
    try docker.pullImage(allocator, PROXY_IMAGE, null);
    _ = try docker.ensureVolume(allocator, proxy_name, &.{});
    const label = try model.stringifyProxySettings(allocator, settings);
    const metrics = try std.fmt.allocPrint(allocator, "127.0.0.1:{d}:{d}", .{ settings.metrics_port, settings.metrics_port });
    const config = docker.CreateConfig{
        .image = PROXY_IMAGE,
        .name = proxy_name,
        .command = &.{ "kamal-proxy", "run", "--metrics-port", try std.fmt.allocPrint(allocator, "{d}", .{settings.metrics_port}) },
        .labels = &.{try std.fmt.allocPrint(allocator, "{s}={s}", .{ model.ONCE_LABEL, label })},
        .mounts = &.{.{ .source = proxy_name, .target = STATE_DIRECTORY }},
        .network = namespace.name,
        .ports = &.{ "80:80", "443:443", metrics },
    };
    const id = try docker.createContainer(allocator, config);
    docker.start(allocator, id) catch |err| {
        docker.removeContainer(allocator, id) catch {};
        return err;
    };
    namespace.proxy_settings = settings;
}

pub fn deploy(allocator: std.mem.Allocator, namespace: *Namespace, app: *const Application, target: []const u8) !void {
    const short_id = target[0..@min(12, target.len)];
    var proxy_target = short_id;
    if (app.is_server) {
        if (app.settings.env_vars.get("PORT")) |port_text| {
            if (std.fmt.parseInt(u16, port_text, 10)) |port| {
                if (port != 80) proxy_target = try std.fmt.allocPrint(allocator, "{s}:{d}", .{ short_id, port });
            } else |_| {}
        }
    }
    var argv = std.ArrayList([]const u8).init(allocator);
    const proxy_name = try std.fmt.allocPrint(allocator, "{s}-proxy", .{namespace.name});
    try argv.appendSlice(&.{ "exec", proxy_name, "kamal-proxy", "deploy", app.settings.name, "--target", proxy_target, "--deploy-timeout", "120s" });
    if (app.settings.host.len > 0) {
        try argv.appendSlice(&.{ "--host", app.settings.host });
    }
    if (app.settings.tlsEnabled()) try argv.append("--tls");
    const result = docker.execCapture(allocator, proxy_name, argv.items[2..]) catch |err| return err;
    if (result.code != 0) {
        return util.fail("proxy deploy exited with status {d}: {s}", .{ result.code, result.stdout });
    }
}

pub fn remove(allocator: std.mem.Allocator, namespace: *Namespace, app_name: []const u8) !void {
    const proxy_name = try std.fmt.allocPrint(allocator, "{s}-proxy", .{namespace.name});
    const result = try docker.execCapture(allocator, proxy_name, &.{ "kamal-proxy", "remove", app_name });
    if (result.code != 0) {
        return util.fail("proxy remove exited with status {d}: {s}", .{ result.code, result.stdout });
    }
}

pub fn loadState(allocator: std.mem.Allocator, namespace: *Namespace) !model.OnceState {
    const proxy_name = try std.fmt.allocPrint(allocator, "{s}-proxy", .{namespace.name});
    const path = try std.fmt.allocPrint(allocator, "{s}/{s}", .{ STATE_DIRECTORY, STATE_FILE });
    if (!try docker.containerPathExists(allocator, proxy_name, path)) {
        return model.OnceState.init(allocator);
    }
    const archive = try docker.downloadPath(allocator, proxy_name, path);
    const data = (try tar.extract(allocator, archive, STATE_FILE)) orelse return model.OnceState.init(allocator);
    return model.parseState(allocator, data);
}

pub fn saveState(allocator: std.mem.Allocator, namespace: *Namespace, state: model.OnceState) !void {
    const proxy_name = try std.fmt.allocPrint(allocator, "{s}-proxy", .{namespace.name});
    const data = try model.stringifyState(allocator, state);
    var archive = std.ArrayList(u8).init(allocator);
    try tar.appendFile(&archive, STATE_FILE, data, 0o644);
    try tar.finish(&archive);
    try docker.uploadArchive(allocator, proxy_name, STATE_DIRECTORY, archive.items);
}

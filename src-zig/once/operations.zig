const std = @import("std");
const util = @import("../util.zig");
const docker = @import("docker.zig");
const model = @import("model.zig");
const settings_mod = @import("settings.zig");
const proxy = @import("proxy.zig");
const backup_mod = @import("backup.zig");
const keys_mod = @import("keys.zig");
const ns = @import("namespace.zig");
const Namespace = ns.Namespace;
const Application = ns.Application;

pub fn list(namespace: *Namespace) void {
    if (namespace.applications.items.len == 0) {
        util.printOut("No applications installed in namespace {s}\n", .{namespace.name});
        return;
    }
    for (namespace.applications.items) |app| {
        const status: []const u8 = if (app.running) "running" else "stopped";
        util.printOut("{s} ({s})\n", .{ app.settings.host, status });
    }
}

pub fn appSummaries(allocator: std.mem.Allocator, namespace: *Namespace) ![]Summary {
    var summaries = std.ArrayList(Summary).init(allocator);
    for (namespace.applications.items) |app| {
        const url = app.url(namespace.proxy_settings);
        try summaries.append(.{
            .name = app.settings.name,
            .host = app.settings.host,
            .image = app.settings.image,
            .running = app.running,
            .url = if (url.len > 0) url else null,
        });
    }
    return summaries.items;
}

pub const Summary = struct {
    name: []const u8,
    host: []const u8,
    image: []const u8,
    running: bool,
    url: ?[]const u8,
};

pub fn start(allocator: std.mem.Allocator, namespace: *Namespace, host: []const u8, print_result: bool) !void {
    const app = try namespace.findHost(host);
    try docker.start(allocator, app.container_id);
    if (print_result) util.printOut("Started {s}\n", .{host});
}

pub fn stop(allocator: std.mem.Allocator, namespace: *Namespace, host: []const u8, print_result: bool) !void {
    const app = try namespace.findHost(host);
    try docker.stop(allocator, app.container_id);
    if (print_result) util.printOut("Stopped {s}\n", .{host});
}

pub fn restart(allocator: std.mem.Allocator, namespace: *Namespace, host: []const u8) !void {
    const app = try namespace.findHost(host);
    if (app.running) try docker.stop(allocator, app.container_id);
    try docker.start(allocator, app.container_id);
}

pub fn backup(allocator: std.mem.Allocator, namespace: *Namespace, host: []const u8, filename: []const u8) !void {
    const app = try namespace.findHost(host);
    const result = backup_mod.create(allocator, namespace, app, filename);
    if (proxy.loadState(allocator, namespace)) |state_value| {
        var state = state_value;
        state.recordBackup(allocator, app.settings.name, if (result) |_| null else |err| errorText(err)) catch {};
        proxy.saveState(allocator, namespace, state) catch {};
    } else |_| {}
    _ = try result;
    util.printOut("Backed up {s} to {s}\n", .{ host, filename });
}

pub fn restore(allocator: std.mem.Allocator, namespace: *Namespace, filename: []const u8) !void {
    const metadata = try backup_mod.readMetadata(allocator, filename);
    for (namespace.applications.items) |app| {
        if (util.eql(app.settings.host, metadata.app.host)) {
            return util.fail("hostname already in use: {s}", .{metadata.app.host});
        }
    }
    try namespace.setup(allocator);

    var settings = metadata.app;
    settings.name = try uniqueAppName(allocator, namespace, imageName(settings.image));
    if (settings.keys.isEmpty()) settings.keys = metadata.volume_keys;
    if (settings.keys.isEmpty()) try keys_mod.regenerate(allocator, &settings.keys, true, true);
    const registry: ?docker.RegistryCredentials = if (settings.registry.username.len > 0) .{
        .host = settings.registry.host,
        .username = settings.registry.username,
        .password = settings.registry.password,
    } else null;
    try docker.pullImage(allocator, settings.image, registry);

    const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, settings.name });
    const keys_json = try model.stringifyKeys(allocator, settings.keys);
    const volume_created = try docker.ensureVolume(allocator, volume_name, &.{.{ model.ONCE_LABEL, keys_json }});

    const populated = populateVolume(allocator, namespace, settings, volume_name, filename);
    if (populated) |_| {
        const hook = runPostRestoreHook(allocator, namespace, settings, volume_name);
        if (hook) |_| {
            return deployWithVolume(allocator, namespace, settings, volume_name, volume_created, null, "Restored", null);
        } else |err| {
            if (volume_created) docker.removeVolume(allocator, volume_name) catch {};
            return err;
        }
    } else |err| {
        if (volume_created) docker.removeVolume(allocator, volume_name) catch {};
        return err;
    }
}

fn populateVolume(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    settings: model.AppSettings,
    volume_name: []const u8,
    backup_path: []const u8,
) !void {
    const container_name = try std.fmt.allocPrint(allocator, "{s}-restore-temp-{s}", .{ namespace.name, try randomId(allocator) });
    const id = try docker.createContainer(allocator, .{
        .image = settings.image,
        .name = container_name,
        .mounts = &.{.{ .source = volume_name, .target = "/data" }},
        .restart_always = false,
        .log_limit = false,
    });
    const result = backup_mod.dataArchive(allocator, backup_path);
    if (result) |archive| {
        const uploaded = docker.uploadArchive(allocator, id, "/", archive);
        docker.removeContainer(allocator, id) catch {};
        return uploaded;
    } else |err| {
        docker.removeContainer(allocator, id) catch {};
        return err;
    }
}

fn runPostRestoreHook(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    settings: model.AppSettings,
    volume_name: []const u8,
) !void {
    const container_name = try std.fmt.allocPrint(allocator, "{s}-restore-hook-temp-{s}", .{ namespace.name, try randomId(allocator) });
    const env = try settings.buildEnv(allocator, namespace.proxy_settings);
    const id = try docker.createContainer(allocator, .{
        .image = settings.image,
        .name = container_name,
        .command = &.{ "sleep", "infinity" },
        .entrypoint_empty = true,
        .env = env,
        .mounts = &.{
            .{ .source = volume_name, .target = "/storage" },
            .{ .source = volume_name, .target = "/rails/storage" },
        },
        .restart_always = false,
        .log_limit = false,
    });
    if (!try docker.containerPathExists(allocator, id, "/hooks/post-restore")) {
        docker.removeContainer(allocator, id) catch {};
        return;
    }
    const result = runHook(allocator, id);
    docker.removeContainer(allocator, id) catch {};
    return result;
}

fn runHook(allocator: std.mem.Allocator, id: []const u8) !void {
    try docker.start(allocator, id);
    const result = try docker.execCapture(allocator, id, &.{"/hooks/post-restore"});
    if (result.code != 0) return util.fail("post-restore hook failed with status {d}: {s}", .{ result.code, result.stdout });
}

pub fn remove(allocator: std.mem.Allocator, namespace: *Namespace, host: []const u8, remove_data: bool, print_result: bool) !void {
    const app = try namespace.findHost(host);
    const app_name = app.settings.name;
    if (namespace.proxy_settings != null) {
        proxy.remove(allocator, namespace, app_name) catch {};
    }
    const prefix = try std.fmt.allocPrint(allocator, "{s}-app-{s}-", .{ namespace.name, app_name });
    const containers = try docker.listContainers(allocator);
    for (containers) |container| {
        if (util.startsWith(container.name, prefix)) {
            try docker.removeContainer(allocator, container.id);
        }
    }
    if (remove_data) {
        const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, app_name });
        const volumes = try docker.listVolumeNames(allocator);
        for (volumes) |volume| {
            if (util.eql(volume, volume_name)) try docker.removeVolume(allocator, volume_name);
        }
    }
    try namespace.refresh(allocator);
    if (print_result) util.printOut("Removed {s}\n", .{host});
}

pub fn teardown(allocator: std.mem.Allocator, namespace: *Namespace, remove_data: bool) !void {
    const containers = try docker.listContainers(allocator);
    for (namespace.applications.items) |app| {
        const prefix = try std.fmt.allocPrint(allocator, "{s}-app-{s}-", .{ namespace.name, app.settings.name });
        for (containers) |container| {
            if (util.startsWith(container.name, prefix)) try docker.removeContainer(allocator, container.id);
        }
    }
    const proxy_name = try std.fmt.allocPrint(allocator, "{s}-proxy", .{namespace.name});
    for (containers) |container| {
        if (util.eql(container.name, proxy_name)) try docker.removeContainer(allocator, container.id);
    }
    const volumes = try docker.listVolumeNames(allocator);
    for (volumes) |volume| {
        const is_proxy = util.eql(volume, proxy_name);
        var is_app = false;
        if (remove_data) {
            for (namespace.applications.items) |app| {
                const expected = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, app.settings.name });
                if (util.eql(volume, expected)) is_app = true;
            }
        }
        if (is_proxy or is_app) try docker.removeVolume(allocator, volume);
    }
    try docker.removeNetwork(allocator, namespace.name);
    namespace.applications.clearRetainingCapacity();
    namespace.proxy_settings = null;
    util.printOut("Teardown complete\n", .{});
}

pub fn exec(allocator: std.mem.Allocator, namespace: *Namespace, host: []const u8, arguments: []const []const u8) !void {
    const app = try namespace.findHost(host);
    var command = arguments;
    if (command.len > 0 and util.eql(command[0], "--")) command = command[1..];
    if (command.len == 0) return util.fail("exec requires a command", .{});
    const code = try docker.execInteractive(allocator, app.container_id, command);
    if (code != 0) return util.failExit(code, "command exited with status {d}", .{code});
}

pub fn execCaptureApi(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    host: []const u8,
    command: []const []const u8,
    max_bytes: usize,
) !docker.ExecResult {
    const app = try namespace.findHost(host);
    if (command.len == 0 or command[0].len == 0) return util.fail("exec requires a command", .{});
    return docker.execCaptureBounded(allocator, app.container_id, command, max_bytes);
}

pub fn logsApi(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    host: []const u8,
    tail: u16,
    max_bytes: usize,
) !docker.BoundedLogs {
    const app = try namespace.findHost(host);
    return docker.logsBounded(allocator, app.container_id, tail, max_bytes);
}

pub fn deploy(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    image: []const u8,
    flags: settings_mod.SettingsFlags,
    print_result: bool,
) !void {
    if (image.len == 0) return util.fail("image is required", .{});
    try namespace.setup(allocator);
    const base_name = imageName(image);
    const name = try uniqueAppName(allocator, namespace, base_name);
    const host = flags.host orelse try std.fmt.allocPrint(allocator, "{s}.localhost", .{base_name});
    for (namespace.applications.items) |app| {
        if (util.eql(app.settings.host, host)) return util.fail("hostname already in use: {s}", .{host});
    }
    var settings = try settings_mod.buildSettings(allocator, flags, name, image, host);
    try keys_mod.regenerate(allocator, &settings.keys, true, true);
    const registry: ?docker.RegistryCredentials = if (settings.registry.username.len > 0) .{
        .host = settings.registry.host,
        .username = settings.registry.username,
        .password = settings.registry.password,
    } else null;
    try docker.pullImage(allocator, image, registry);

    const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, name });
    const keys_json = try model.stringifyKeys(allocator, settings.keys);
    const volume_created = try docker.ensureVolume(allocator, volume_name, &.{.{ model.ONCE_LABEL, keys_json }});
    try deployWithVolume(allocator, namespace, settings, volume_name, volume_created, null, if (print_result) "Deployed" else null, null);
}

pub fn setupServer(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    image: []const u8,
    host: []const u8,
    port: u16,
    api_key: []const u8,
) !void {
    if (image.len == 0 or host.len == 0 or port == 0 or api_key.len == 0) {
        return util.fail("server image, host, port, and API key are required", .{});
    }
    var previous: ?Application = null;
    for (namespace.applications.items) |*app| {
        if (app.is_server) previous = app.*;
        if ((util.eql(app.settings.name, model.SERVER_APP_NAME) or util.eql(app.settings.host, host)) and !app.is_server) {
            return util.fail("hostname already in use: {s}", .{host});
        }
    }
    try namespace.setup(allocator);

    var settings = if (previous) |app| app.settings else model.AppSettings.init(allocator);
    settings.name = model.SERVER_APP_NAME;
    settings.image = image;
    settings.host = host;
    settings.auto_update = false;
    _ = settings.env_vars.remove("INO_API_KEY");
    const port_text = try std.fmt.allocPrint(allocator, "{d}", .{port});
    try settings.env_vars.put("PORT", port_text);
    if (settings.keys.isEmpty()) try keys_mod.regenerate(allocator, &settings.keys, true, true);

    if (!try docker.imageExists(allocator, image)) try docker.pullImage(allocator, image, null);
    const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, model.SERVER_APP_NAME });
    const keys_json = try model.stringifyKeys(allocator, settings.keys);
    const volume_created = try docker.ensureVolume(allocator, volume_name, &.{.{ model.ONCE_LABEL, keys_json }});
    try deployWithVolume(allocator, namespace, settings, volume_name, volume_created, previous, "Configured server", api_key);
}

pub fn update(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    current_host: []const u8,
    flags: settings_mod.SettingsFlags,
    new_image: ?[]const u8,
    print_result: bool,
) !void {
    const previous = (try namespace.findHost(current_host)).*;
    try namespace.setup(allocator);
    var settings = try settings_mod.applyChanges(allocator, flags, previous.settings, new_image);
    var server_key: ?[]const u8 = null;
    if (previous.is_server) {
        settings.auto_update = false;
        const containers = try docker.listContainers(allocator);
        for (containers) |container| {
            if (!util.eql(container.id, previous.container_id)) continue;
            for (container.env.items) |entry| {
                if (util.startsWith(entry, "INO_API_KEY=")) server_key = entry["INO_API_KEY=".len..];
            }
        }
        if (server_key == null or server_key.?.len == 0) return util.fail("server runtime API key is unavailable", .{});
    }
    for (namespace.applications.items) |app| {
        if (util.eql(app.settings.host, settings.host) and !util.eql(app.settings.name, previous.settings.name)) {
            return util.fail("hostname already in use: {s}", .{settings.host});
        }
    }
    const registry: ?docker.RegistryCredentials = if (settings.registry.username.len > 0) .{
        .host = settings.registry.host,
        .username = settings.registry.username,
        .password = settings.registry.password,
    } else null;
    try docker.pullImage(allocator, settings.image, registry);
    const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, settings.name });
    const keys_json = try model.stringifyKeys(allocator, settings.keys);
    const volume_created = try docker.ensureVolume(allocator, volume_name, &.{.{ model.ONCE_LABEL, keys_json }});
    const result = deployWithVolume(allocator, namespace, settings, volume_name, volume_created, previous, if (print_result) "Updated" else null, server_key);
    if (proxy.loadState(allocator, namespace)) |state_value| {
        var state = state_value;
        state.recordUpdate(allocator, settings.name, if (result) |_| null else |err| errorText(err)) catch {};
        proxy.saveState(allocator, namespace, state) catch {};
    } else |_| {}
    try result;
}

pub fn autoUpdate(allocator: std.mem.Allocator, namespace: *Namespace, app_name: []const u8) !bool {
    const previous = (try namespace.findName(app_name)).*;
    if (previous.is_server or !previous.running or !previous.settings.auto_update) return false;
    try namespace.setup(allocator);
    const registry: ?docker.RegistryCredentials = if (previous.settings.registry.username.len > 0) .{
        .host = previous.settings.registry.host,
        .username = previous.settings.registry.username,
        .password = previous.settings.registry.password,
    } else null;
    try docker.pullImage(allocator, previous.settings.image, registry);
    const new_image_id = try docker.imageId(allocator, previous.settings.image);
    var running_image_id: []const u8 = "";
    const containers = try docker.listContainers(allocator);
    for (containers) |container| {
        if (util.eql(container.id, previous.container_id)) running_image_id = container.image_id;
    }
    if (util.eql(new_image_id, running_image_id)) return false;
    const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, app_name });
    const keys_json = try model.stringifyKeys(allocator, previous.settings.keys);
    const volume_created = try docker.ensureVolume(allocator, volume_name, &.{.{ model.ONCE_LABEL, keys_json }});
    try deployWithVolume(allocator, namespace, previous.settings, volume_name, volume_created, previous, "Updated", null);
    return true;
}

pub fn resetKeys(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    host: []const u8,
    secret_key_base: bool,
    vapid: bool,
) !void {
    if (!secret_key_base and !vapid) return util.fail("at least one of --secret-key-base or --vapid is required", .{});
    const app = (try namespace.findHost(host)).*;
    if (!app.running) return util.fail("application is not running: {s}", .{host});
    try namespace.setup(allocator);
    var settings = app.settings;
    try keys_mod.regenerate(allocator, &settings.keys, secret_key_base, vapid);
    try redeployKeys(allocator, namespace, app, settings, "Reset keys for");
}

pub fn setKeys(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    host: []const u8,
    secret_key_base: ?[]const u8,
    vapid: ?[]const u8,
) !void {
    if (secret_key_base == null and vapid == null) return util.fail("at least one of --secret-key-base or --vapid is required", .{});
    if (secret_key_base != null and secret_key_base.?.len == 0) return util.fail("secret key base must not be empty", .{});
    const app = (try namespace.findHost(host)).*;
    if (!app.running) return util.fail("application is not running: {s}", .{host});
    try namespace.setup(allocator);
    var settings = app.settings;
    if (secret_key_base) |value| settings.keys.secret_key_base = value;
    if (vapid) |value| try keys_mod.setVapid(allocator, &settings.keys, value);
    try redeployKeys(allocator, namespace, app, settings, "Set keys for");
}

fn redeployKeys(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    previous: Application,
    settings: model.AppSettings,
    action: []const u8,
) !void {
    const volume_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}", .{ namespace.name, settings.name });
    const keys_json = try model.stringifyKeys(allocator, settings.keys);
    const volume_created = try docker.ensureVolume(allocator, volume_name, &.{.{ model.ONCE_LABEL, keys_json }});
    try deployWithVolume(allocator, namespace, settings, volume_name, volume_created, previous, action, null);
}

fn deployWithVolume(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    settings: model.AppSettings,
    volume_name: []const u8,
    volume_created: bool,
    previous: ?Application,
    action: ?[]const u8,
    server_api_key: ?[]const u8,
) !void {
    const name = settings.name;
    const host = settings.host;
    const container_name = try std.fmt.allocPrint(allocator, "{s}-app-{s}-{s}", .{ namespace.name, name, try randomId(allocator) });
    var config = try appContainerConfig(allocator, namespace, settings, volume_name, server_api_key);
    config.name = container_name;
    const container_id = docker.createContainer(allocator, config) catch |err| {
        if (volume_created) docker.removeVolume(allocator, volume_name) catch {};
        return err;
    };
    const app = Application{
        .container_id = container_id,
        .settings = settings,
        .running = false,
        .created = "",
        .is_server = server_api_key != null,
    };

    const deployment = deployStart(allocator, namespace, &app);
    if (deployment) |_| {} else |err| {
        if (previous) |old| {
            proxy.deploy(allocator, namespace, &old, old.container_id) catch {};
        } else {
            proxy.remove(allocator, namespace, name) catch {};
        }
        docker.removeContainer(allocator, container_id) catch {};
        if (volume_created) docker.removeVolume(allocator, volume_name) catch {};
        return err;
    }

    const prefix = try std.fmt.allocPrint(allocator, "{s}-app-{s}-", .{ namespace.name, name });
    const containers = try docker.listContainers(allocator);
    for (containers) |old| {
        if (!util.eql(old.id, container_id) and util.startsWith(old.name, prefix)) {
            docker.removeContainer(allocator, old.id) catch {};
        }
    }
    try namespace.refresh(allocator);
    if (action) |text| util.printOut("{s} {s}\n", .{ text, host });
}

fn deployStart(allocator: std.mem.Allocator, namespace: *Namespace, app: *const Application) !void {
    try docker.start(allocator, app.container_id);
    if (app.is_server) {
        try verifyHttpWithRetry(allocator, app, namespace.proxy_settings);
    } else {
        try proxy.deploy(allocator, namespace, app, app.container_id);
        try verifyHttp(allocator, app, namespace.proxy_settings);
    }
}

fn appContainerConfig(
    allocator: std.mem.Allocator,
    namespace: *Namespace,
    settings: model.AppSettings,
    volume_name: []const u8,
    server_api_key: ?[]const u8,
) !docker.CreateConfig {
    const settings_json = try model.stringifyAppSettings(allocator, settings);
    var labels = std.ArrayList([]const u8).init(allocator);
    try labels.append(try std.fmt.allocPrint(allocator, "{s}={s}", .{ model.ONCE_LABEL, settings_json }));
    var env = std.ArrayList([]const u8).init(allocator);
    const built_env = try settings.buildEnv(allocator, namespace.proxy_settings);
    try env.appendSlice(built_env);
    var mounts = std.ArrayList(docker.Mount).init(allocator);
    try mounts.append(.{ .source = volume_name, .target = "/storage" });
    try mounts.append(.{ .source = volume_name, .target = "/rails/storage" });
    var command: []const []const u8 = &.{};
    if (server_api_key) |key| {
        try labels.append(try std.fmt.allocPrint(allocator, "{s}=true", .{model.SERVER_LABEL}));
        try env.append(try std.fmt.allocPrint(allocator, "INO_API_KEY={s}", .{key}));
        try mounts.append(.{ .source = "/var/run/docker.sock", .target = "/var/run/docker.sock" });
        command = try allocator.dupe([]const u8, &.{ "once", "--namespace", namespace.name, "server", "serve" });
    }
    return .{
        .image = settings.image,
        .name = "",
        .command = command,
        .env = env.items,
        .labels = labels.items,
        .mounts = mounts.items,
        .network = namespace.name,
        .memory_mb = settings.resources.memory_mb,
        .cpus = settings.resources.cpus,
    };
}

fn verifyHttp(allocator: std.mem.Allocator, app: *const Application, proxy_settings: ?model.ProxySettings) !void {
    const url = app.url(proxy_settings);
    if (url.len == 0) return;
    const target = try std.fmt.allocPrint(allocator, "{s}/up", .{url});
    const response = util.httpFetch(allocator, .GET, target, &.{}, null) catch {
        return util.fail("verification failed for {s}", .{target});
    };
    if (response.status < 200 or response.status >= 300) {
        return util.fail("verification failed: unexpected HTTP status {d} from {s}", .{ response.status, url });
    }
}

fn verifyHttpWithRetry(allocator: std.mem.Allocator, app: *const Application, proxy_settings: ?model.ProxySettings) !void {
    const url = app.url(proxy_settings);
    if (url.len == 0) return;
    const target = try std.fmt.allocPrint(allocator, "{s}/up", .{url});
    var attempts: usize = 0;
    while (attempts < 240) : (attempts += 1) {
        if (util.httpFetch(allocator, .GET, target, &.{}, null)) |response| {
            if (response.status >= 200 and response.status < 300) return;
        } else |_| {}
        std.time.sleep(500 * std.time.ns_per_ms);
    }
    return util.fail("server readiness verification failed for {s}", .{url});
}

pub fn imageName(image: []const u8) []const u8 {
    const without_digest = if (std.mem.indexOfScalar(u8, image, '@')) |index| image[0..index] else image;
    const leaf = if (std.mem.lastIndexOfScalar(u8, without_digest, '/')) |index| without_digest[index + 1 ..] else without_digest;
    return if (std.mem.indexOfScalar(u8, leaf, ':')) |index| leaf[0..index] else leaf;
}

fn uniqueAppName(allocator: std.mem.Allocator, namespace: *Namespace, base: []const u8) ![]const u8 {
    var normalized = std.ArrayList(u8).init(allocator);
    for (base) |byte| {
        try normalized.append(if (std.ascii.isAlphanumeric(byte)) std.ascii.toLower(byte) else '-');
    }
    const trimmed = std.mem.trim(u8, normalized.items, "-");
    while (true) {
        const candidate = try std.fmt.allocPrint(allocator, "{s}.{s}", .{ trimmed, try randomId(allocator) });
        var found = false;
        for (namespace.applications.items) |app| {
            if (util.eql(app.settings.name, candidate)) found = true;
        }
        if (!found) return candidate;
    }
}

fn randomId(allocator: std.mem.Allocator) ![]const u8 {
    const alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";
    var bytes: [6]u8 = undefined;
    std.crypto.random.bytes(&bytes);
    const out = try allocator.alloc(u8, 6);
    for (bytes, 0..) |byte, index| out[index] = alphabet[byte % alphabet.len];
    return out;
}

fn errorText(err: anyerror) []const u8 {
    return if (err == error.Ino) util.lastError() else @errorName(err);
}

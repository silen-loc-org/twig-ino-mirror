const std = @import("std");
const util = @import("../util.zig");

pub const Container = struct {
    id: []const u8,
    name: []const u8,
    running: bool,
    created: []const u8,
    labels: std.StringHashMap([]const u8),
    image_id: []const u8,
    image_ref: []const u8,
    env: std.ArrayList([]const u8),
};

pub const Mount = struct {
    source: []const u8,
    target: []const u8,
};

pub const CreateConfig = struct {
    image: []const u8,
    name: []const u8,
    command: []const []const u8 = &.{},
    entrypoint_empty: bool = false,
    env: []const []const u8 = &.{},
    labels: []const []const u8 = &.{},
    mounts: []const Mount = &.{},
    network: ?[]const u8 = null,
    memory_mb: u32 = 0,
    cpus: u32 = 0,
    restart_always: bool = true,
    log_limit: bool = true,
    ports: []const []const u8 = &.{},
};

pub const RegistryCredentials = struct {
    host: []const u8,
    username: []const u8,
    password: []const u8,
};

pub const BoundedLogs = struct {
    output: []u8,
    truncated: bool,
};

pub const ExecResult = struct {
    code: u8,
    stdout: []u8,
    stderr: []u8,
    truncated: bool = false,
};

fn docker(allocator: std.mem.Allocator, args: []const []const u8) !util.RunResult {
    var argv = std.ArrayList([]const u8).init(allocator);
    try argv.append("docker");
    try argv.appendSlice(args);
    const result = util.run(allocator, argv.items) catch |err| {
        return util.fail("starting `docker`: {s}", .{@errorName(err)});
    };
    if (result.code != 0) {
        return util.fail("running `docker {s}` failed: {s}", .{
            try std.mem.join(allocator, " ", args),
            util.trim(result.stderr),
        });
    }
    return result;
}

fn dockerStatus(allocator: std.mem.Allocator, args: []const []const u8) !u8 {
    var argv = std.ArrayList([]const u8).init(allocator);
    try argv.append("docker");
    try argv.appendSlice(args);
    const result = util.run(allocator, argv.items) catch |err| {
        return util.fail("starting `docker`: {s}", .{@errorName(err)});
    };
    return result.code;
}

fn objectGet(value: std.json.Value, key: []const u8) ?std.json.Value {
    return switch (value) {
        .object => |object| object.get(key),
        else => null,
    };
}

fn stringValue(value: ?std.json.Value) []const u8 {
    const item = value orelse return "";
    return switch (item) {
        .string => |text| text,
        else => "",
    };
}

fn boolValue(value: ?std.json.Value) bool {
    const item = value orelse return false;
    return switch (item) {
        .bool => |flag| flag,
        else => false,
    };
}

fn intValue(value: ?std.json.Value) i64 {
    const item = value orelse return 0;
    return switch (item) {
        .integer => |number| number,
        else => 0,
    };
}

pub fn listContainers(allocator: std.mem.Allocator) ![]Container {
    const ids_result = try docker(allocator, &.{ "ps", "-aq" });
    var ids = std.mem.tokenizeAny(u8, ids_result.stdout, " \r\n\t");
    var argv = std.ArrayList([]const u8).init(allocator);
    try argv.appendSlice(&.{"inspect"});
    var count: usize = 0;
    while (ids.next()) |id| {
        try argv.append(id);
        count += 1;
    }
    if (count == 0) return &.{};

    const result = try docker(allocator, argv.items);
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, result.stdout, .{}) catch {
        return util.fail("Docker returned invalid container metadata", .{});
    };
    const items = switch (parsed.value) {
        .array => |array| array.items,
        else => return util.fail("Docker returned invalid container metadata", .{}),
    };
    var containers = std.ArrayList(Container).init(allocator);
    for (items) |item| {
        const config = objectGet(item, "Config") orelse std.json.Value{ .null = {} };
        var labels = std.StringHashMap([]const u8).init(allocator);
        if (objectGet(config, "Labels")) |labels_value| {
            switch (labels_value) {
                .object => |object| {
                    var iterator = object.iterator();
                    while (iterator.next()) |entry| {
                        try labels.put(entry.key_ptr.*, stringValue(entry.value_ptr.*));
                    }
                },
                else => {},
            }
        }
        var env = std.ArrayList([]const u8).init(allocator);
        if (objectGet(config, "Env")) |env_value| {
            switch (env_value) {
                .array => |array| for (array.items) |entry| {
                    if (entry == .string) try env.append(entry.string);
                },
                else => {},
            }
        }
        const name_value = stringValue(objectGet(item, "Name"));
        try containers.append(.{
            .id = stringValue(objectGet(item, "Id")),
            .name = std.mem.trimLeft(u8, name_value, "/"),
            .running = boolValue(objectGet(objectGet(item, "State") orelse std.json.Value{ .null = {} }, "Running")),
            .created = stringValue(objectGet(item, "Created")),
            .labels = labels,
            .image_id = stringValue(objectGet(item, "Image")),
            .image_ref = stringValue(objectGet(config, "Image")),
            .env = env,
        });
    }
    return containers.items;
}

pub fn containerPathExists(allocator: std.mem.Allocator, id: []const u8, path: []const u8) !bool {
    const source = try std.fmt.allocPrint(allocator, "{s}:{s}", .{ id, path });
    const code = try dockerStatus(allocator, &.{ "cp", source, "-" });
    return code == 0;
}

pub fn downloadPath(allocator: std.mem.Allocator, id: []const u8, path: []const u8) ![]u8 {
    const source = try std.fmt.allocPrint(allocator, "{s}:{s}", .{ id, path });
    const result = try docker(allocator, &.{ "cp", source, "-" });
    return result.stdout;
}

pub fn uploadArchive(allocator: std.mem.Allocator, id: []const u8, destination: []const u8, archive: []const u8) !void {
    const target = try std.fmt.allocPrint(allocator, "{s}:{s}", .{ id, destination });
    const result = try util.runInput(allocator, &.{ "docker", "cp", "-", target }, archive);
    if (result.code != 0) {
        return util.fail("uploading an archive to container failed: {s}", .{util.trim(result.stderr)});
    }
}

pub fn pause(allocator: std.mem.Allocator, id: []const u8) !void {
    _ = try docker(allocator, &.{ "pause", id });
}

pub fn unpause(allocator: std.mem.Allocator, id: []const u8) !void {
    _ = try docker(allocator, &.{ "unpause", id });
}

pub fn start(allocator: std.mem.Allocator, id: []const u8) !void {
    _ = try docker(allocator, &.{ "start", id });
}

pub fn stop(allocator: std.mem.Allocator, id: []const u8) !void {
    _ = try docker(allocator, &.{ "stop", id });
}

pub fn removeContainer(allocator: std.mem.Allocator, id: []const u8) !void {
    _ = try docker(allocator, &.{ "rm", "-f", id });
}

pub fn ensureNetwork(allocator: std.mem.Allocator, name: []const u8) !void {
    const code = try dockerStatus(allocator, &.{ "network", "inspect", name });
    if (code == 0) return;
    _ = try docker(allocator, &.{ "network", "create", "--driver", "bridge", name });
}

pub fn removeNetwork(allocator: std.mem.Allocator, name: []const u8) !void {
    const code = try dockerStatus(allocator, &.{ "network", "rm", name });
    if (code != 0) return;
}

pub fn listVolumeNames(allocator: std.mem.Allocator) ![][]const u8 {
    const result = try docker(allocator, &.{ "volume", "ls", "-q" });
    var names = std.ArrayList([]const u8).init(allocator);
    var lines = std.mem.tokenizeAny(u8, result.stdout, " \r\n\t");
    while (lines.next()) |name| try names.append(name);
    return names.items;
}

pub fn volumeLabel(allocator: std.mem.Allocator, name: []const u8, label: []const u8) !?[]const u8 {
    const result = util.run(allocator, &.{ "docker", "volume", "inspect", name }) catch return null;
    if (result.code != 0) return null;
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, result.stdout, .{}) catch return null;
    const items = switch (parsed.value) {
        .array => |array| array.items,
        else => return null,
    };
    if (items.len == 0) return null;
    const labels = objectGet(items[0], "Labels") orelse return null;
    const value = objectGet(labels, label) orelse return null;
    return switch (value) {
        .string => |text| text,
        else => null,
    };
}

pub fn ensureVolume(
    allocator: std.mem.Allocator,
    name: []const u8,
    labels: []const [2][]const u8,
) !bool {
    const code = try dockerStatus(allocator, &.{ "volume", "inspect", name });
    if (code == 0) return false;
    var argv = std.ArrayList([]const u8).init(allocator);
    try argv.appendSlice(&.{ "volume", "create" });
    for (labels) |label| {
        try argv.append("--label");
        try argv.append(try std.fmt.allocPrint(allocator, "{s}={s}", .{ label[0], label[1] }));
    }
    try argv.append(name);
    _ = try docker(allocator, argv.items);
    return true;
}

pub fn removeVolume(allocator: std.mem.Allocator, name: []const u8) !void {
    _ = try docker(allocator, &.{ "volume", "rm", "-f", name });
}

pub fn pullImage(allocator: std.mem.Allocator, image: []const u8, registry: ?RegistryCredentials) !void {
    if (registry) |credentials| {
        const temporary = try std.fmt.allocPrint(allocator, "/tmp/ino-docker-config-{d}", .{std.crypto.random.int(u32)});
        defer std.fs.deleteTreeAbsolute(temporary) catch {};
        std.fs.makeDirAbsolute(temporary) catch |err| {
            return util.fail("preparing registry credentials: {s}", .{@errorName(err)});
        };
        const auth = try std.fmt.allocPrint(allocator, "{s}:{s}", .{ credentials.username, credentials.password });
        const encoded = try allocator.alloc(u8, std.base64.standard.Encoder.calcSize(auth.len));
        _ = std.base64.standard.Encoder.encode(encoded, auth);
        const config = try std.fmt.allocPrint(
            allocator,
            "{{\"auths\":{{\"{s}\":{{\"auth\":\"{s}\"}}}}}}",
            .{ credentials.host, encoded },
        );
        const path = try std.fmt.allocPrint(allocator, "{s}/config.json", .{temporary});
        const file = std.fs.createFileAbsolute(path, .{}) catch |err| {
            return util.fail("preparing registry credentials: {s}", .{@errorName(err)});
        };
        defer file.close();
        file.writeAll(config) catch |err| {
            return util.fail("preparing registry credentials: {s}", .{@errorName(err)});
        };
        var env = try std.process.getEnvMap(allocator);
        try env.put("DOCKER_CONFIG", temporary);
        const result = std.process.Child.run(.{
            .allocator = allocator,
            .argv = &.{ "docker", "pull", image },
            .env_map = &env,
            .max_output_bytes = 16 * 1024 * 1024,
        }) catch |err| return util.fail("starting `docker pull`: {s}", .{@errorName(err)});
        if (util.termCode(result.term) != 0) {
            return util.fail("pulling image `{s}` failed: {s}", .{ image, util.trim(result.stderr) });
        }
        return;
    }
    _ = try docker(allocator, &.{ "pull", image });
}

pub fn imageExists(allocator: std.mem.Allocator, image: []const u8) !bool {
    return (try dockerStatus(allocator, &.{ "image", "inspect", image })) == 0;
}

pub fn imageId(allocator: std.mem.Allocator, image: []const u8) ![]const u8 {
    const result = try docker(allocator, &.{ "image", "inspect", image });
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, result.stdout, .{}) catch {
        return util.fail("Docker returned invalid image metadata", .{});
    };
    const items = switch (parsed.value) {
        .array => |array| array.items,
        else => return util.fail("Docker returned invalid image metadata", .{}),
    };
    if (items.len == 0) return util.fail("Docker returned no image metadata", .{});
    return stringValue(objectGet(items[0], "Id"));
}

pub fn createContainer(allocator: std.mem.Allocator, config: CreateConfig) ![]const u8 {
    var argv = std.ArrayList([]const u8).init(allocator);
    try argv.appendSlice(&.{ "create", "--name", config.name });
    for (config.labels) |label| {
        try argv.append("--label");
        try argv.append(label);
    }
    for (config.env) |entry| {
        try argv.append("--env");
        try argv.append(entry);
    }
    for (config.mounts) |mount| {
        try argv.append("-v");
        try argv.append(try std.fmt.allocPrint(allocator, "{s}:{s}", .{ mount.source, mount.target }));
    }
    for (config.ports) |port| {
        try argv.append("-p");
        try argv.append(port);
    }
    if (config.network) |network| {
        try argv.append("--network");
        try argv.append(network);
    }
    if (config.restart_always) try argv.appendSlice(&.{ "--restart", "always" });
    if (config.log_limit) try argv.appendSlice(&.{ "--log-opt", "max-size=10m", "--log-opt", "max-file=1" });
    if (config.memory_mb > 0) {
        try argv.append("--memory");
        try argv.append(try std.fmt.allocPrint(allocator, "{d}m", .{config.memory_mb}));
    }
    if (config.cpus > 0) {
        try argv.append("--cpus");
        try argv.append(try std.fmt.allocPrint(allocator, "{d}", .{config.cpus}));
    }
    if (config.entrypoint_empty) try argv.appendSlice(&.{ "--entrypoint", "" });
    try argv.append(config.image);
    try argv.appendSlice(config.command);
    const result = try docker(allocator, argv.items);
    return util.trim(result.stdout);
}

pub fn execInteractive(allocator: std.mem.Allocator, id: []const u8, command: []const []const u8) !u8 {
    var argv = std.ArrayList([]const u8).init(allocator);
    try argv.appendSlice(&.{ "docker", "exec" });
    if (util.isTerminal()) {
        try argv.append("-it");
    } else {
        try argv.append("-i");
    }
    try argv.append(id);
    try argv.appendSlice(command);
    return util.runInherit(allocator, argv.items) catch |err| {
        return util.fail("starting `docker exec`: {s}", .{@errorName(err)});
    };
}

pub fn execCapture(allocator: std.mem.Allocator, id: []const u8, command: []const []const u8) !ExecResult {
    var argv = std.ArrayList([]const u8).init(allocator);
    try argv.appendSlice(&.{ "docker", "exec", id });
    try argv.appendSlice(command);
    const result = util.run(allocator, argv.items) catch |err| {
        return util.fail("starting `docker exec`: {s}", .{@errorName(err)});
    };
    return .{ .code = result.code, .stdout = result.stdout, .stderr = result.stderr };
}

fn capOutput(allocator: std.mem.Allocator, stdout: []const u8, stderr: []const u8, max_bytes: usize) !ExecResult {
    var out = std.ArrayList(u8).init(allocator);
    var err = std.ArrayList(u8).init(allocator);
    var remaining = max_bytes;
    var truncated = false;
    const out_len = @min(stdout.len, remaining);
    try out.appendSlice(stdout[0..out_len]);
    remaining -= out_len;
    if (out_len < stdout.len) truncated = true;
    const err_len = @min(stderr.len, remaining);
    try err.appendSlice(stderr[0..err_len]);
    remaining -= err_len;
    if (err_len < stderr.len) truncated = true;
    return .{ .code = 0, .stdout = out.items, .stderr = err.items, .truncated = truncated };
}

pub fn execCaptureBounded(
    allocator: std.mem.Allocator,
    id: []const u8,
    command: []const []const u8,
    max_bytes: usize,
) !ExecResult {
    const result = try execCapture(allocator, id, command);
    const capped = try capOutput(allocator, result.stdout, result.stderr, max_bytes);
    return .{
        .code = result.code,
        .stdout = capped.stdout,
        .stderr = capped.stderr,
        .truncated = capped.truncated,
    };
}

pub fn logsBounded(
    allocator: std.mem.Allocator,
    id: []const u8,
    tail: u16,
    max_bytes: usize,
) !BoundedLogs {
    const tail_text = try std.fmt.allocPrint(allocator, "{d}", .{@max(tail, 1)});
    const result = util.run(allocator, &.{ "docker", "logs", "--tail", tail_text, id }) catch |err| {
        return util.fail("starting `docker logs`: {s}", .{@errorName(err)});
    };
    if (result.code != 0) return util.fail("reading container logs failed: {s}", .{util.trim(result.stderr)});
    var combined = std.ArrayList(u8).init(allocator);
    try combined.appendSlice(result.stdout);
    try combined.appendSlice(result.stderr);
    const length = @min(combined.items.len, max_bytes);
    return .{
        .output = combined.items[0..length],
        .truncated = length < combined.items.len,
    };
}

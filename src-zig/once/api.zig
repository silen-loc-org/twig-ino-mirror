const std = @import("std");
const util = @import("../util.zig");
const ns = @import("namespace.zig");
const operations = @import("operations.zig");
const settings_mod = @import("settings.zig");
const server_mod = @import("server.zig");

const MAX_API_OUTPUT_BYTES: usize = 1_048_576;
const MAX_API_REQUEST_BYTES: usize = 131_072;
const MAX_EXEC_ARGS: usize = 128;
const MAX_EXEC_COMMAND_BYTES: usize = 65_536;
const DEFAULT_LOG_TAIL: u16 = 100;
const MAX_LOG_TAIL: u16 = 500;

pub fn serve(allocator: std.mem.Allocator, port: u16, api_key: []const u8, namespace_name: []const u8) !void {
    const address = std.net.Address.parseIp4("0.0.0.0", port) catch {
        return util.fail("binding Actix Web server: invalid address", .{});
    };
    var listener = address.listen(.{ .reuse_address = true }) catch |err| {
        return util.fail("binding Actix Web server: {s}", .{@errorName(err)});
    };
    while (true) {
        const connection = listener.accept() catch continue;
        handleConnection(allocator, connection, api_key, namespace_name) catch {};
        connection.stream.close();
    }
}

fn handleConnection(
    allocator: std.mem.Allocator,
    connection: std.net.Server.Connection,
    api_key: []const u8,
    namespace_name: []const u8,
) !void {
    var arena = std.heap.ArenaAllocator.init(allocator);
    defer arena.deinit();
    const request_allocator = arena.allocator();
    var read_buffer: [32 * 1024]u8 = undefined;
    var http = std.http.Server.init(connection, &read_buffer);
    var request = http.receiveHead() catch return;
    const target = request.head.target;
    const method = request.head.method;
    const path_end = std.mem.indexOfScalar(u8, target, '?') orelse target.len;
    const path = target[0..path_end];
    const query = if (path_end < target.len) target[path_end + 1 ..] else "";

    if (util.eql(path, "/up") and method == .GET) {
        return respond(&request, .ok, "{\"status\":\"ok\"}");
    }
    if (!util.startsWith(path, "/api/v1/")) {
        return respond(&request, .not_found, errorJson("not_found", "route not found"));
    }
    if (!authorized(&request, api_key)) {
        return respond(&request, .unauthorized, errorJson("unauthorized", "a valid bearer token is required"));
    }

    var parts = std.mem.tokenizeScalar(u8, path, '/');
    const api_part = parts.next() orelse return respond(&request, .not_found, errorJson("not_found", "route not found"));
    const version = parts.next() orelse return respond(&request, .not_found, errorJson("not_found", "route not found"));
    if (!util.eql(api_part, "api") or !util.eql(version, "v1")) return respond(&request, .not_found, errorJson("not_found", "route not found"));
    const resource = parts.next() orelse return respond(&request, .not_found, errorJson("not_found", "route not found"));
    if (!util.eql(resource, "apps")) return respond(&request, .not_found, errorJson("not_found", "route not found"));

    const host = parts.next();
    const action = parts.next();

    if (host == null) {
        if (method == .GET) return listApps(request_allocator, &request, namespace_name);
        if (method == .POST) return deployApp(request_allocator, &request, namespace_name);
        return respond(&request, .bad_request, errorJson("invalid_request", "method not allowed"));
    }
    const host_name = host.?;
    if (action == null) {
        if (method == .PATCH) return updateApp(request_allocator, &request, namespace_name, host_name);
        if (method == .DELETE) return removeApp(request_allocator, &request, namespace_name, host_name, query);
        return respond(&request, .bad_request, errorJson("invalid_request", "method not allowed"));
    }
    if (util.eql(action.?, "start")) return lifecycle(request_allocator, &request, namespace_name, host_name, .start);
    if (util.eql(action.?, "stop")) return lifecycle(request_allocator, &request, namespace_name, host_name, .stop);
    if (util.eql(action.?, "restart")) return lifecycle(request_allocator, &request, namespace_name, host_name, .restart);
    if (util.eql(action.?, "exec")) return execApp(request_allocator, &request, namespace_name, host_name);
    if (util.eql(action.?, "logs")) return logsApp(request_allocator, &request, namespace_name, host_name, query);
    return respond(&request, .not_found, errorJson("not_found", "route not found"));
}

fn respond(request: *std.http.Server.Request, status: std.http.Status, body: []const u8) void {
    const headers = [_]std.http.Header{.{ .name = "content-type", .value = "application/json" }};
    request.respond(body, .{ .status = status, .extra_headers = &headers, .keep_alive = false }) catch {};
}

fn errorJson(code: []const u8, message: []const u8) []const u8 {
    return std.fmt.allocPrint(
        std.heap.page_allocator,
        "{{\"error\":{{\"code\":{s},\"message\":{s}}}}}",
        .{ jsonLiteral(code), jsonLiteral(message) },
    ) catch "{\"error\":{\"code\":\"invalid_request\",\"message\":\"request failed\"}}";
}

fn jsonLiteral(value: []const u8) []const u8 {
    var out = std.ArrayList(u8).init(std.heap.page_allocator);
    std.json.stringify(value, .{}, out.writer()) catch return "\"\"";
    return out.items;
}

fn authorized(request: *std.http.Server.Request, api_key: []const u8) bool {
    var iterator = request.iterateHeaders();
    while (iterator.next()) |header| {
        if (!std.ascii.eqlIgnoreCase(header.name, "authorization")) continue;
        if (!util.startsWith(header.value, "Bearer ")) return false;
        return constantTimeEqual(header.value["Bearer ".len..], api_key);
    }
    return false;
}

fn constantTimeEqual(a: []const u8, b: []const u8) bool {
    if (a.len != b.len) return false;
    var difference: u8 = 0;
    for (a, b) |left, right| difference |= left ^ right;
    return difference == 0;
}

fn readBody(allocator: std.mem.Allocator, request: *std.http.Server.Request) ![]u8 {
    var reader = try request.reader();
    return reader.readAllAlloc(allocator, MAX_API_REQUEST_BYTES) catch {
        return util.fail("payload_too_large", .{});
    };
}

fn listApps(allocator: std.mem.Allocator, request: *std.http.Server.Request, namespace_name: []const u8) !void {
    var namespace = ns.Namespace.restore(allocator, namespace_name) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "unable to read applications from Docker"));
    };
    namespace.refresh(allocator) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "unable to read applications from Docker"));
    };
    const summaries = operations.appSummaries(allocator, &namespace) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "unable to read applications from Docker"));
    };
    var out = std.ArrayList(u8).init(allocator);
    try out.append('[');
    for (summaries, 0..) |summary, index| {
        if (index > 0) try out.append(',');
        try writeSummary(out.writer(), summary);
    }
    try out.append(']');
    respond(request, .ok, out.items);
}

fn writeSummary(writer: anytype, summary: operations.Summary) !void {
    try writer.writeAll("{\"name\":");
    try std.json.stringify(summary.name, .{}, writer);
    try writer.writeAll(",\"host\":");
    try std.json.stringify(summary.host, .{}, writer);
    try writer.writeAll(",\"image\":");
    try std.json.stringify(summary.image, .{}, writer);
    try writer.print(",\"running\":{}", .{summary.running});
    if (summary.url) |url| {
        try writer.writeAll(",\"url\":");
        try std.json.stringify(url, .{}, writer);
    } else {
        try writer.writeAll(",\"url\":null");
    }
    try writer.writeByte('}');
}

fn deployApp(allocator: std.mem.Allocator, request: *std.http.Server.Request, namespace_name: []const u8) !void {
    const body = readBody(allocator, request) catch {
        return respond(request, .payload_too_large, errorJson("payload_too_large", "request body exceeds the size limit"));
    };
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, body, .{}) catch {
        return respond(request, .bad_request, errorJson("invalid_request", "invalid JSON request body"));
    };
    const image = stringField(parsed.value, "image");
    if (util.trim(image).len == 0) return respond(request, .bad_request, errorJson("invalid_request", "image is required"));
    const settings_value = objectField(parsed.value, "settings") orelse {
        return respond(request, .bad_request, errorJson("invalid_request", "settings are required"));
    };
    const flags = settingsFlagsFromValue(allocator, settings_value, true, image) catch |err| {
        return respond(request, .bad_request, errorJson("invalid_request", errorMessage(err)));
    };
    const host = flags.host orelse return respond(request, .bad_request, errorJson("invalid_request", "invalid hostname"));
    var namespace = ns.Namespace.restore(allocator, namespace_name) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    };
    namespace.refresh(allocator) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    };
    const result = operations.deploy(allocator, &namespace, image, flags, false);
    if (result) |_| {} else |err| return respondError(request, err);
    namespace.refresh(allocator) catch {};
    const summary = findSummary(allocator, &namespace, host) orelse {
        return respond(request, .not_found, errorJson("application_not_found", "application was not found"));
    };
    var out = std.ArrayList(u8).init(allocator);
    try writeSummary(out.writer(), summary);
    respond(request, .created, out.items);
}

fn updateApp(
    allocator: std.mem.Allocator,
    request: *std.http.Server.Request,
    namespace_name: []const u8,
    host: []const u8,
) !void {
    const body = readBody(allocator, request) catch {
        return respond(request, .payload_too_large, errorJson("payload_too_large", "request body exceeds the size limit"));
    };
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, body, .{}) catch {
        return respond(request, .bad_request, errorJson("invalid_request", "invalid JSON request body"));
    };
    const image = stringField(parsed.value, "image");
    if (image.len > 0 and util.trim(image).len == 0) {
        return respond(request, .bad_request, errorJson("invalid_request", "image must not be empty"));
    }
    var namespace = ns.Namespace.restore(allocator, namespace_name) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    };
    namespace.refresh(allocator) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    };
    const previous = namespace.findHost(host) catch {
        return respond(request, .not_found, errorJson("application_not_found", "application was not found"));
    };
    const effective_image = if (image.len > 0) image else previous.settings.image;
    const settings_value = objectField(parsed.value, "settings") orelse std.json.Value{ .object = std.json.ObjectMap.init(allocator) };
    const flags = settingsFlagsFromValue(allocator, settings_value, false, effective_image) catch |err| {
        return respond(request, .bad_request, errorJson("invalid_request", errorMessage(err)));
    };
    const result_host = flags.host orelse host;
    const result = operations.update(allocator, &namespace, host, flags, if (image.len > 0) image else null, false);
    if (result) |_| {} else |err| return respondError(request, err);
    namespace.refresh(allocator) catch {};
    const summary = findSummary(allocator, &namespace, result_host) orelse {
        return respond(request, .not_found, errorJson("application_not_found", "application was not found"));
    };
    var out = std.ArrayList(u8).init(allocator);
    try writeSummary(out.writer(), summary);
    respond(request, .ok, out.items);
}

const Lifecycle = enum { start, stop, restart };

fn lifecycle(
    allocator: std.mem.Allocator,
    request: *std.http.Server.Request,
    namespace_name: []const u8,
    host: []const u8,
    action: Lifecycle,
) !void {
    var namespace = ns.Namespace.restore(allocator, namespace_name) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    };
    namespace.refresh(allocator) catch {};
    const app = namespace.findHost(host) catch {
        return respond(request, .not_found, errorJson("application_not_found", "application was not found"));
    };
    if (app.is_server) return respond(request, .conflict, errorJson("server_protected", "the server app cannot be controlled through its own API"));
    const result = switch (action) {
        .start => operations.start(allocator, &namespace, host, false),
        .stop => operations.stop(allocator, &namespace, host, false),
        .restart => operations.restart(allocator, &namespace, host),
    };
    if (result) |_| {} else |err| return respondError(request, err);
    namespace.refresh(allocator) catch {};
    const summary = findSummary(allocator, &namespace, host) orelse {
        return respond(request, .not_found, errorJson("application_not_found", "application was not found"));
    };
    var out = std.ArrayList(u8).init(allocator);
    try writeSummary(out.writer(), summary);
    respond(request, .ok, out.items);
}

fn removeApp(
    allocator: std.mem.Allocator,
    request: *std.http.Server.Request,
    namespace_name: []const u8,
    host: []const u8,
    query: []const u8,
) !void {
    var remove_data = false;
    var params = std.mem.splitScalar(u8, query, '&');
    while (params.next()) |param| {
        if (util.splitOnce(param, "=")) |pair| {
            if (util.eql(pair[0], "remove_data") or util.eql(pair[0], "removeData")) {
                remove_data = util.parseBool(pair[1]) orelse false;
            }
        }
    }
    var namespace = ns.Namespace.restore(allocator, namespace_name) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    };
    namespace.refresh(allocator) catch {};
    const app = namespace.findHost(host) catch {
        return respond(request, .not_found, errorJson("application_not_found", "application was not found"));
    };
    if (app.is_server) return respond(request, .conflict, errorJson("server_protected", "the server app cannot be controlled through its own API"));
    const result = operations.remove(allocator, &namespace, host, remove_data, false);
    if (result) |_| {} else |err| return respondError(request, err);
    respond(request, .no_content, "");
}

fn execApp(
    allocator: std.mem.Allocator,
    request: *std.http.Server.Request,
    namespace_name: []const u8,
    host: []const u8,
) !void {
    const body = readBody(allocator, request) catch {
        return respond(request, .payload_too_large, errorJson("payload_too_large", "request body exceeds the size limit"));
    };
    const parsed = std.json.parseFromSlice(std.json.Value, allocator, body, .{}) catch {
        return respond(request, .bad_request, errorJson("invalid_request", "invalid JSON request body"));
    };
    const command_value = objectField(parsed.value, "command") orelse {
        return respond(request, .bad_request, errorJson("invalid_request", "command is empty or exceeds the command limits"));
    };
    if (command_value != .array) return respond(request, .bad_request, errorJson("invalid_request", "command is empty or exceeds the command limits"));
    var command = std.ArrayList([]const u8).init(allocator);
    var total_bytes: usize = 0;
    for (command_value.array.items) |item| {
        if (item != .string) return respond(request, .bad_request, errorJson("invalid_request", "command is empty or exceeds the command limits"));
        if (std.mem.indexOfScalar(u8, item.string, 0) != null) {
            return respond(request, .bad_request, errorJson("invalid_request", "command is empty or exceeds the command limits"));
        }
        total_bytes += item.string.len;
        try command.append(item.string);
    }
    if (command.items.len == 0 or command.items[0].len == 0 or command.items.len > MAX_EXEC_ARGS or total_bytes > MAX_EXEC_COMMAND_BYTES) {
        return respond(request, .bad_request, errorJson("invalid_request", "command is empty or exceeds the command limits"));
    }
    var namespace = ns.Namespace.restore(allocator, namespace_name) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    };
    namespace.refresh(allocator) catch {};
    const output = operations.execCaptureApi(allocator, &namespace, host, command.items, MAX_API_OUTPUT_BYTES) catch |err| {
        return respondError(request, err);
    };
    var out = std.ArrayList(u8).init(allocator);
    try out.writer().print("{{\"exitCode\":{d},\"stdout\":", .{output.code});
    try std.json.stringify(output.stdout, .{}, out.writer());
    try out.writer().writeAll(",\"stderr\":");
    try std.json.stringify(output.stderr, .{}, out.writer());
    try out.writer().print(",\"truncated\":{}}}", .{output.truncated});
    respond(request, .ok, out.items);
}

fn logsApp(
    allocator: std.mem.Allocator,
    request: *std.http.Server.Request,
    namespace_name: []const u8,
    host: []const u8,
    query: []const u8,
) !void {
    var tail: u16 = DEFAULT_LOG_TAIL;
    var params = std.mem.splitScalar(u8, query, '&');
    while (params.next()) |param| {
        if (util.splitOnce(param, "=")) |pair| {
            if (util.eql(pair[0], "tail")) {
                tail = std.fmt.parseInt(u16, pair[1], 10) catch {
                    return respond(request, .bad_request, errorJson("invalid_request", "invalid query parameters"));
                };
            }
        }
    }
    tail = @max(1, @min(tail, MAX_LOG_TAIL));
    var namespace = ns.Namespace.restore(allocator, namespace_name) catch {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    };
    namespace.refresh(allocator) catch {};
    const output = operations.logsApi(allocator, &namespace, host, tail, MAX_API_OUTPUT_BYTES) catch |err| {
        return respondError(request, err);
    };
    var out = std.ArrayList(u8).init(allocator);
    try out.writer().writeAll("{\"output\":");
    try std.json.stringify(output.output, .{}, out.writer());
    try out.writer().print(",\"truncated\":{}}}", .{output.truncated});
    respond(request, .ok, out.items);
}

fn findSummary(allocator: std.mem.Allocator, namespace: *ns.Namespace, host: []const u8) ?operations.Summary {
    const summaries = operations.appSummaries(allocator, namespace) catch return null;
    for (summaries) |summary| {
        if (util.eql(summary.host, host)) return summary;
    }
    return null;
}

fn respondError(request: *std.http.Server.Request, err: anyerror) void {
    if (err != error.Ino) {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    }
    const message = util.lastError();
    if (std.mem.indexOf(u8, message, "not found") != null) {
        return respond(request, .not_found, errorJson("application_not_found", "application was not found"));
    }
    if (std.mem.indexOf(u8, message, "already in use") != null) {
        return respond(request, .conflict, errorJson("host_conflict", "an application already uses this hostname"));
    }
    if (std.mem.indexOf(u8, message, "not running") != null) {
        return respond(request, .conflict, errorJson("application_state_conflict", "the application is not in a state for this operation"));
    }
    if (std.mem.indexOf(u8, message, "server app") != null) {
        return respond(request, .conflict, errorJson("server_protected", "the server app cannot be controlled through its own API"));
    }
    if (std.mem.indexOf(u8, message, "Docker") != null or std.mem.indexOf(u8, message, "docker") != null) {
        return respond(request, .bad_gateway, errorJson("backend_unavailable", "the Docker deployment operation failed"));
    }
    return respond(request, .bad_request, errorJson("invalid_request", "the deployment request could not be applied"));
}

fn errorMessage(err: anyerror) []const u8 {
    return if (err == error.Ino) util.lastError() else @errorName(err);
}

fn objectField(value: std.json.Value, key: []const u8) ?std.json.Value {
    return switch (value) {
        .object => |object| object.get(key),
        else => null,
    };
}

fn stringField(value: std.json.Value, key: []const u8) []const u8 {
    const item = objectField(value, key) orelse return "";
    return switch (item) {
        .string => |text| text,
        else => "",
    };
}

fn boolField(value: std.json.Value, key: []const u8) ?bool {
    const item = objectField(value, key) orelse return null;
    return switch (item) {
        .bool => |flag| flag,
        else => null,
    };
}

fn intField(value: std.json.Value, key: []const u8) ?u32 {
    const item = objectField(value, key) orelse return null;
    return switch (item) {
        .integer => |number| if (number >= 0) @intCast(number) else null,
        else => null,
    };
}

fn settingsFlagsFromValue(
    allocator: std.mem.Allocator,
    value: std.json.Value,
    require_host: bool,
    image: []const u8,
) !settings_mod.SettingsFlags {
    var flags = settings_mod.SettingsFlags{};
    const host = stringField(value, "host");
    if (require_host and host.len == 0) return util.fail("invalid hostname", .{});
    if (host.len > 0) {
        server_mod.validateHost(host) catch return util.fail("invalid hostname", .{});
        flags.host = host;
    }
    flags.disable_tls = boolField(value, "disableTLS");
    if (objectField(value, "env")) |env_value| {
        if (env_value != .object) return util.fail("invalid environment variable", .{});
        var env = std.ArrayList([]const u8).init(allocator);
        var iterator = env_value.object.iterator();
        while (iterator.next()) |entry| {
            if (entry.key_ptr.*.len == 0 or std.mem.indexOfScalar(u8, entry.key_ptr.*, '=') != null or std.mem.indexOfScalar(u8, entry.key_ptr.*, 0) != null) {
                return util.fail("invalid environment variable", .{});
            }
            const entry_value = switch (entry.value_ptr.*) {
                .string => |text| text,
                else => return util.fail("invalid environment variable", .{}),
            };
            if (std.mem.indexOfScalar(u8, entry_value, 0) != null) return util.fail("invalid environment variable", .{});
            try env.append(try std.fmt.allocPrint(allocator, "{s}={s}", .{ entry.key_ptr.*, entry_value }));
        }
        flags.env = env.items;
        flags.env_provided = true;
    }
    if (objectField(value, "smtp")) |smtp| {
        if (smtp != .object) return util.fail("invalid request", .{});
        flags.smtp_server = optionalString(smtp, "server");
        flags.smtp_port = optionalString(smtp, "port");
        flags.smtp_username = optionalString(smtp, "username");
        flags.smtp_password = optionalString(smtp, "password");
        flags.smtp_from = optionalString(smtp, "from");
    }
    if (objectField(value, "resources")) |resources| {
        flags.cpus = intField(resources, "cpus");
        flags.memory = intField(resources, "memoryMB");
    }
    flags.auto_update = boolField(value, "autoUpdate");
    if (objectField(value, "backup")) |backup| {
        flags.backup_path = optionalString(backup, "path");
        flags.auto_backup = boolField(backup, "autoBackup");
    }
    if (objectField(value, "registry")) |registry| {
        const registry_host = stringField(registry, "host");
        if (registry_host.len > 0 and !util.eql(registry_host, settings_mod.registryHost(image))) {
            return util.fail("registry host must match the image reference", .{});
        }
        flags.registry_username = optionalString(registry, "username");
        flags.registry_password = optionalString(registry, "password");
    }
    return flags;
}

fn optionalString(value: std.json.Value, key: []const u8) ?[]const u8 {
    const item = objectField(value, key) orelse return null;
    return switch (item) {
        .string => |text| text,
        else => null,
    };
}

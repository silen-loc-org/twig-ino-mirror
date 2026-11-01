const std = @import("std");
const util = @import("../util.zig");
const build_options = @import("build_options");
const ns = @import("namespace.zig");
const operations = @import("operations.zig");
const proxy = @import("proxy.zig");
const api = @import("api.zig");

pub fn run(allocator: std.mem.Allocator, namespace_name: []const u8, args: []const []const u8) !void {
    if (args.len == 0) return util.fail("server requires setup or serve", .{});
    if (util.eql(args[0], "setup")) return setup(allocator, namespace_name, args[1..]);
    if (util.eql(args[0], "serve")) return serve(allocator, namespace_name);
    return util.fail("server requires setup or serve", .{});
}

fn setup(allocator: std.mem.Allocator, namespace_name: []const u8, args: []const []const u8) !void {
    var host: ?[]const u8 = null;
    var image_version: ?[]const u8 = null;
    var port: u16 = 80;
    var index: usize = 0;
    while (index < args.len) : (index += 1) {
        const arg = args[index];
        if (util.eql(arg, "--host")) {
            index += 1;
            if (index < args.len) host = args[index];
        } else if (util.startsWith(arg, "--host=")) {
            host = arg["--host=".len..];
        } else if (util.eql(arg, "--version")) {
            index += 1;
            if (index < args.len) image_version = args[index];
        } else if (util.startsWith(arg, "--version=")) {
            image_version = arg["--version=".len..];
        } else if (util.eql(arg, "--port")) {
            index += 1;
            if (index < args.len) port = std.fmt.parseInt(u16, args[index], 10) catch 0;
        } else if (util.startsWith(arg, "--port=")) {
            port = std.fmt.parseInt(u16, arg["--port=".len..], 10) catch 0;
        }
    }
    const host_value = host orelse return util.fail("--host is required", .{});
    try validateHost(host_value);
    if (port == 0) return util.fail("server port must be between 1 and 65535", .{});
    const version = image_version orelse build_options.version;
    try validateImageTag(version);
    const api_key = util.env("INO_API_KEY") orelse return util.fail("INO_API_KEY must be set to a non-empty value", .{});
    if (api_key.len == 0) return util.fail("INO_API_KEY must be set to a non-empty value", .{});
    const image = try std.fmt.allocPrint(allocator, "silenloc/ino:{s}", .{version});

    var namespace = try ns.Namespace.restore(allocator, namespace_name);
    try operations.setupServer(allocator, &namespace, image, host_value, port, api_key);
}

fn serve(allocator: std.mem.Allocator, namespace_name: []const u8) !void {
    const api_key = util.env("INO_API_KEY") orelse return util.fail("INO_API_KEY must be set to a non-empty value", .{});
    if (api_key.len == 0) return util.fail("INO_API_KEY must be set to a non-empty value", .{});
    const port_text = util.env("PORT") orelse "80";
    const port = std.fmt.parseInt(u16, port_text, 10) catch 0;
    if (port == 0) return util.fail("PORT must be an integer between 1 and 65535", .{});

    var namespace = try ns.Namespace.restore(allocator, namespace_name);
    try namespace.setup(allocator);
    const server_app = namespace.findServer() orelse return util.fail("no configured Ino server app found in this namespace", .{});
    const thread = std.Thread.spawn(.{}, api.serve, .{ std.heap.page_allocator, port, api_key, namespace_name }) catch |err| {
        return util.fail("starting the Ino management server: {s}", .{@errorName(err)});
    };
    try proxy.deploy(allocator, &namespace, server_app, server_app.container_id);
    thread.join();
}

pub fn validateHost(host: []const u8) !void {
    if (host.len == 0 or host.len > 253) return util.fail("invalid server hostname {s}", .{host});
    var labels = std.mem.splitScalar(u8, host, '.');
    while (labels.next()) |label| {
        if (label.len == 0 or label.len > 63) return util.fail("invalid server hostname {s}", .{host});
        if (!std.ascii.isAlphanumeric(label[0]) or !std.ascii.isAlphanumeric(label[label.len - 1])) {
            return util.fail("invalid server hostname {s}", .{host});
        }
        for (label) |byte| {
            if (!std.ascii.isAlphanumeric(byte) and byte != '-') return util.fail("invalid server hostname {s}", .{host});
        }
    }
}

fn validateImageTag(tag: []const u8) !void {
    if (tag.len == 0 or tag.len > 128 or !std.ascii.isAlphanumeric(tag[0])) {
        return util.fail("invalid server image version tag", .{});
    }
    for (tag) |byte| {
        if (!std.ascii.isAlphanumeric(byte) and byte != '_' and byte != '.' and byte != '-') {
            return util.fail("invalid server image version tag", .{});
        }
    }
}

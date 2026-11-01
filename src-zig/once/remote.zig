const std = @import("std");
const util = @import("../util.zig");
const release = @import("../release.zig");
const version = @import("../version.zig");

pub fn create(allocator: std.mem.Allocator) !void {
    const dockerfile = util.readFile(allocator, "Dockerfile") catch {
        return util.fail("reading Dockerfile", .{});
    };
    const metadata = try release.parseImageMetadata(allocator, dockerfile);
    const target = metadata.deployment orelse
        return util.fail("Dockerfile must declare ino.deploy.server and ino.deploy.host labels for a remote app", .{});
    const api_key = try readApiKey(allocator);
    const hosts = try release.deployedHosts(allocator, target, api_key);
    if (containsHost(hosts, target.host)) {
        return util.fail("app {s} already exists on {s}; release with `ino` to update it", .{ target.host, target.server });
    }
    if (!hostResolves(target.host)) {
        const answer = try prompt(allocator, try std.fmt.allocPrint(
            allocator,
            "{s} does not resolve yet, so the first health check will likely fail and roll back. Continue? [y/N] ",
            .{target.host},
        ));
        if (!isYes(answer)) return util.fail("app creation cancelled", .{});
    }
    const env = try readEnvironment(allocator);
    const answer = try prompt(allocator, try std.fmt.allocPrint(
        allocator,
        "Release {s} and create {s} on {s}? This commits and pushes Git and the image. [y/N] ",
        .{ metadata.remote, target.host, target.server },
    ));
    if (!isYes(answer)) return util.fail("app creation cancelled", .{});
    return release.runRelease(allocator, .auto, .{ .create = .{ .api_key = api_key, .env = env } });
}

fn readApiKey(allocator: std.mem.Allocator) ![]const u8 {
    if (util.env("INO_API_KEY")) |key| {
        if (key.len > 0) return key;
    }
    const key = try promptSecret(allocator, "Ino server API key: ");
    if (key.len == 0) return util.fail("an Ino server API key is required", .{});
    return key;
}

fn readEnvironment(allocator: std.mem.Allocator) !std.StringHashMap([]const u8) {
    var env = std.StringHashMap([]const u8).init(allocator);
    std.debug.print("App environment variables as KEY=VALUE, one per line. Enter a blank line to finish.\n", .{});
    while (true) {
        const line = try prompt(allocator, "env> ");
        if (line.len == 0) return env;
        if (util.splitOnce(line, "=")) |pair| {
            if (pair[0].len > 0) try env.put(util.trim(pair[0]), util.trim(pair[1]));
        } else {
            std.debug.print("expected KEY=VALUE\n", .{});
        }
    }
}

fn prompt(allocator: std.mem.Allocator, text: []const u8) ![]const u8 {
    std.debug.print("{s}", .{text});
    const stdin = std.io.getStdIn();
    const line = stdin.reader().readUntilDelimiterOrEofAlloc(allocator, '\n', 64 * 1024) catch {
        return util.fail("reading input", .{});
    };
    return util.trim(line orelse "");
}

fn promptSecret(allocator: std.mem.Allocator, text: []const u8) ![]const u8 {
    const hidden = util.isTerminal();
    if (hidden) _ = util.runInherit(allocator, &.{ "stty", "-echo" }) catch 0;
    const answer = prompt(allocator, text) catch |err| {
        if (hidden) _ = util.runInherit(allocator, &.{ "stty", "echo" }) catch 0;
        return err;
    };
    if (hidden) {
        _ = util.runInherit(allocator, &.{ "stty", "echo" }) catch 0;
        std.debug.print("\n", .{});
    }
    return answer;
}

fn isYes(answer: []const u8) bool {
    return util.eql(answer, "y") or util.eql(answer, "yes") or util.eql(answer, "Y") or util.eql(answer, "YES");
}

fn containsHost(hosts: []const u8, host: []const u8) bool {
    var lines = std.mem.splitScalar(u8, hosts, '\n');
    while (lines.next()) |line| {
        if (util.eql(line, host)) return true;
    }
    return false;
}

fn hostResolves(host: []const u8) bool {
    const allocator = std.heap.page_allocator;
    const list = std.net.getAddressList(allocator, host, 443) catch return false;
    defer list.deinit();
    return list.addrs.len > 0;
}

const std = @import("std");
const util = @import("util.zig");
const version = @import("version.zig");

pub const VersionInfo = struct {
    semver: version.Semver,
    autoincrement: usize,
    commit_date: []const u8,
    commit_hash: []const u8,
};

fn git(allocator: std.mem.Allocator, args: []const []const u8) !util.RunResult {
    var argv = std.ArrayList([]const u8).init(allocator);
    try argv.append("git");
    try argv.appendSlice(args);
    const result = util.run(allocator, argv.items) catch |err| {
        return util.fail("starting `git`: {s}", .{@errorName(err)});
    };
    if (result.code != 0) {
        return util.fail("running `git {s}` failed: {s}", .{
            try std.mem.join(allocator, " ", args),
            util.trim(result.stderr),
        });
    }
    return result;
}

pub fn info(allocator: std.mem.Allocator) !VersionInfo {
    const count = try git(allocator, &.{ "rev-list", "--count", "HEAD" });
    const date = try git(allocator, &.{ "log", "-1", "--format=%cs" });
    const hash = try git(allocator, &.{ "log", "-1", "--format=%H" });
    return .{
        .semver = try version.currentVersion(allocator),
        .autoincrement = std.fmt.parseInt(usize, util.trim(count.stdout), 10) catch 0,
        .commit_date = util.trim(date.stdout),
        .commit_hash = util.trim(hash.stdout),
    };
}

pub fn headMessage(allocator: std.mem.Allocator) ![]const u8 {
    const result = try git(allocator, &.{ "log", "-1", "--format=%B" });
    return util.trim(result.stdout);
}

pub fn inferBump(message: []const u8) version.Bump {
    const newline = std.mem.indexOfScalar(u8, message, '\n') orelse message.len;
    const header = util.trim(message[0..newline]);
    const body = if (newline < message.len) message[newline + 1 ..] else "";
    const prefix = if (std.mem.indexOfScalar(u8, header, ':')) |index| header[0..index] else header;
    if (util.endsWith(prefix, "!")) return .major;
    var lines = std.mem.splitScalar(u8, body, '\n');
    while (lines.next()) |line| {
        if (util.startsWith(line, "BREAKING CHANGE:")) return .major;
    }
    var kind = prefix;
    if (util.endsWith(kind, "!")) kind = kind[0 .. kind.len - 1];
    if (std.mem.indexOfScalar(u8, kind, '(')) |index| kind = kind[0..index];
    if (util.eql(kind, "feat") or util.eql(kind, "perf")) return .minor;
    return .patch;
}

pub fn stageAndCommit(allocator: std.mem.Allocator, kind: version.ProjectKind, new_version: []const u8) !void {
    switch (kind) {
        .rust => _ = try git(allocator, &.{ "add", "-A", "--", ".", ":(exclude)Cargo.lock" }),
        .zig => _ = try git(allocator, &.{ "add", "-A" }),
    }
    const message = try std.fmt.allocPrint(allocator, "chore: release {s}", .{new_version});
    switch (kind) {
        .rust => _ = try git(allocator, &.{ "commit", "-m", message, "--", ".", ":(exclude)Cargo.lock" }),
        .zig => _ = try git(allocator, &.{ "commit", "-m", message }),
    }
}

pub fn push(allocator: std.mem.Allocator) !void {
    _ = try git(allocator, &.{"push"});
}

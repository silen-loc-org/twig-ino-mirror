//! End-to-end checks for the CLI's output streams. The Zig port originally
//! printed everything with `std.debug.print`, which writes to stderr, so
//! `ino once version | awk ...` and any captured output came back empty.
//! These run the built binary and assert that normal output is on stdout while
//! diagnostics stay on stderr.

const std = @import("std");

const RunResult = std.process.Child.RunResult;

fn run(allocator: std.mem.Allocator, argv: []const []const u8) !RunResult {
    return std.process.Child.run(.{
        .allocator = allocator,
        .argv = argv,
        .max_output_bytes = 1024 * 1024,
    });
}

fn expect(ok: bool, comptime message: []const u8, args: anytype) !void {
    if (ok) return;
    std.debug.print("FAIL: " ++ message ++ "\n", args);
    return error.CliTestFailed;
}

fn expectSuccess(result: RunResult) !void {
    try expect(result.term == .Exited and result.term.Exited == 0, "expected exit 0, got {any}", .{result.term});
}

pub fn main() !void {
    var arena = std.heap.ArenaAllocator.init(std.heap.page_allocator);
    defer arena.deinit();
    const allocator = arena.allocator();

    const args = try std.process.argsAlloc(allocator);
    if (args.len < 2) {
        std.debug.print("usage: {s} <path-to-ino>\n", .{args[0]});
        return error.MissingInoPath;
    }
    const ino = args[1];

    try onceWithoutCommandPrintsHelpToStdout(allocator, ino);
    try onceVersionIsPipeable(allocator, ino);
    try onceHelpListsCommandsOnStdout(allocator, ino);
    try topLevelVersionIsOnStdout(allocator, ino);
    try errorsStayOnStderr(allocator, ino);
}

fn onceWithoutCommandPrintsHelpToStdout(allocator: std.mem.Allocator, ino: []const u8) !void {
    const result = try run(allocator, &.{ ino, "once" });
    try expectSuccess(result);
    try expect(std.mem.indexOf(u8, result.stdout, "Usage: ino once") != null, "`ino once` should print help to stdout, got stdout `{s}`", .{result.stdout});
    try expect(result.stderr.len == 0, "`ino once` should not write to stderr, got `{s}`", .{result.stderr});
}

fn onceVersionIsPipeable(allocator: std.mem.Allocator, ino: []const u8) !void {
    const result = try run(allocator, &.{ ino, "once", "version" });
    try expectSuccess(result);
    try expect(std.mem.indexOf(u8, result.stdout, "Once compatibility v0.3.4") != null, "`ino once version` should print to stdout, got `{s}`", .{result.stdout});
    try expect(result.stderr.len == 0, "`ino once version` should not write to stderr, got `{s}`", .{result.stderr});
}

fn onceHelpListsCommandsOnStdout(allocator: std.mem.Allocator, ino: []const u8) !void {
    const result = try run(allocator, &.{ ino, "once", "--help" });
    try expectSuccess(result);
    try expect(std.mem.indexOf(u8, result.stdout, "deploy") != null, "`ino once --help` should list commands on stdout, got `{s}`", .{result.stdout});
    try expect(result.stderr.len == 0, "`ino once --help` should not write to stderr, got `{s}`", .{result.stderr});
}

fn topLevelVersionIsOnStdout(allocator: std.mem.Allocator, ino: []const u8) !void {
    const result = try run(allocator, &.{ ino, "--version" });
    try expectSuccess(result);
    try expect(std.mem.startsWith(u8, result.stdout, "ino "), "`ino --version` should print to stdout, got `{s}`", .{result.stdout});
    try expect(result.stderr.len == 0, "`ino --version` should not write to stderr, got `{s}`", .{result.stderr});
}

fn errorsStayOnStderr(allocator: std.mem.Allocator, ino: []const u8) !void {
    const result = try run(allocator, &.{ ino, "not-a-command" });
    try expect(result.term == .Exited and result.term.Exited != 0, "expected failure for an unknown command", .{});
    try expect(std.mem.indexOf(u8, result.stderr, "unrecognized command") != null, "error should be on stderr, got `{s}`", .{result.stderr});
    try expect(result.stdout.len == 0, "errors should not write to stdout, got `{s}`", .{result.stdout});
}

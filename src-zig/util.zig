const std = @import("std");

pub var error_message: [4096]u8 = undefined;
pub var error_length: usize = 0;
pub var requested_exit_code: ?u8 = null;

pub fn fail(comptime fmt: []const u8, args: anytype) anyerror {
    const text = std.fmt.bufPrint(&error_message, fmt, args) catch error_message[0..0];
    error_length = text.len;
    return error.Ino;
}

pub fn failExit(code: u8, comptime fmt: []const u8, args: anytype) anyerror {
    requested_exit_code = code;
    return fail(fmt, args);
}

pub fn lastError() []const u8 {
    return error_message[0..error_length];
}

pub fn resetError() void {
    error_length = 0;
    requested_exit_code = null;
}

/// Print command output to stdout. Use this for help, versions, and operation
/// results so they can be piped or captured; diagnostics stay on stderr.
pub fn printOut(comptime fmt: []const u8, args: anytype) void {
    std.io.getStdOut().writer().print(fmt, args) catch {};
}

pub const RunResult = struct {
    stdout: []u8,
    stderr: []u8,
    code: u8,
};

pub fn run(allocator: std.mem.Allocator, argv: []const []const u8) !RunResult {
    const result = try std.process.Child.run(.{
        .allocator = allocator,
        .argv = argv,
        .max_output_bytes = 64 * 1024 * 1024,
    });
    return .{
        .stdout = result.stdout,
        .stderr = result.stderr,
        .code = termCode(result.term),
    };
}

pub fn runCwd(
    allocator: std.mem.Allocator,
    argv: []const []const u8,
    cwd: []const u8,
) !RunResult {
    const result = try std.process.Child.run(.{
        .allocator = allocator,
        .argv = argv,
        .cwd = cwd,
        .max_output_bytes = 64 * 1024 * 1024,
    });
    return .{
        .stdout = result.stdout,
        .stderr = result.stderr,
        .code = termCode(result.term),
    };
}

pub fn runEnv(
    allocator: std.mem.Allocator,
    argv: []const []const u8,
    extra_env: []const [2][]const u8,
) !RunResult {
    var env_map = try std.process.getEnvMap(allocator);
    for (extra_env) |entry| {
        try env_map.put(entry[0], entry[1]);
    }
    const result = try std.process.Child.run(.{
        .allocator = allocator,
        .argv = argv,
        .env_map = &env_map,
        .max_output_bytes = 64 * 1024 * 1024,
    });
    return .{
        .stdout = result.stdout,
        .stderr = result.stderr,
        .code = termCode(result.term),
    };
}

pub fn runInput(
    allocator: std.mem.Allocator,
    argv: []const []const u8,
    input: []const u8,
) !RunResult {
    var child = std.process.Child.init(argv, allocator);
    child.stdin_behavior = .Pipe;
    child.stdout_behavior = .Pipe;
    child.stderr_behavior = .Pipe;
    try child.spawn();
    try child.stdin.?.writeAll(input);
    child.stdin.?.close();
    child.stdin = null;
    const stdout = try child.stdout.?.readToEndAlloc(allocator, 64 * 1024 * 1024);
    const stderr = try child.stderr.?.readToEndAlloc(allocator, 64 * 1024 * 1024);
    const term = try child.wait();
    return .{ .stdout = stdout, .stderr = stderr, .code = termCode(term) };
}

pub fn runInherit(allocator: std.mem.Allocator, argv: []const []const u8) !u8 {
    var child = std.process.Child.init(argv, allocator);
    child.stdin_behavior = .Inherit;
    child.stdout_behavior = .Inherit;
    child.stderr_behavior = .Inherit;
    const term = try child.spawnAndWait();
    return termCode(term);
}

pub fn runInheritEnv(
    allocator: std.mem.Allocator,
    argv: []const []const u8,
    extra_env: []const [2][]const u8,
) !u8 {
    var env_map = try std.process.getEnvMap(allocator);
    for (extra_env) |entry| {
        try env_map.put(entry[0], entry[1]);
    }
    var child = std.process.Child.init(argv, allocator);
    child.env_map = &env_map;
    child.stdin_behavior = .Inherit;
    child.stdout_behavior = .Inherit;
    child.stderr_behavior = .Inherit;
    const term = try child.spawnAndWait();
    return termCode(term);
}

pub fn termCode(term: std.process.Child.Term) u8 {
    return switch (term) {
        .Exited => |code| @intCast(@min(code, 255)),
        .Signal => |signal| @intCast(@min(signal + 128, 255)),
        .Stopped => |signal| @intCast(@min(signal + 128, 255)),
        .Unknown => 1,
    };
}

pub fn readFile(allocator: std.mem.Allocator, path: []const u8) ![]u8 {
    return std.fs.cwd().readFileAlloc(allocator, path, 16 * 1024 * 1024) catch |err| {
        return fail("reading `{s}`: {s}", .{ path, @errorName(err) });
    };
}

pub fn writeFile(path: []const u8, contents: []const u8) !void {
    std.fs.cwd().writeFile(.{ .sub_path = path, .data = contents }) catch |err| {
        return fail("writing `{s}`: {s}", .{ path, @errorName(err) });
    };
}

pub fn writeFileAtomic(path: []const u8, contents: []const u8) !void {
    const temporary = try std.fmt.allocPrint(std.heap.page_allocator, "{s}.tmp", .{path});
    defer std.heap.page_allocator.free(temporary);
    try writeFile(temporary, contents);
    std.fs.cwd().rename(temporary, path) catch |err| {
        return fail("replacing `{s}`: {s}", .{ path, @errorName(err) });
    };
}

pub fn env(name: []const u8) ?[]const u8 {
    return std.posix.getenv(name);
}

pub fn eql(a: []const u8, b: []const u8) bool {
    return std.mem.eql(u8, a, b);
}

pub fn startsWith(haystack: []const u8, needle: []const u8) bool {
    return std.mem.startsWith(u8, haystack, needle);
}

pub fn endsWith(haystack: []const u8, needle: []const u8) bool {
    return std.mem.endsWith(u8, haystack, needle);
}

pub fn trim(value: []const u8) []const u8 {
    return std.mem.trim(u8, value, " \t\r\n");
}

pub fn trimStart(value: []const u8, characters: []const u8) []const u8 {
    return std.mem.trimLeft(u8, value, characters);
}

pub fn splitOnce(value: []const u8, delimiter: []const u8) ?struct { []const u8, []const u8 } {
    const index = std.mem.indexOf(u8, value, delimiter) orelse return null;
    return .{ value[0..index], value[index + delimiter.len ..] };
}

pub fn parseBool(value: []const u8) ?bool {
    if (eql(value, "true") or eql(value, "1") or eql(value, "yes")) return true;
    if (eql(value, "false") or eql(value, "0") or eql(value, "no")) return false;
    return null;
}

pub fn allocPrint(allocator: std.mem.Allocator, comptime fmt: []const u8, args: anytype) ![]u8 {
    return std.fmt.allocPrint(allocator, fmt, args);
}

pub fn isTerminal() bool {
    return std.posix.isatty(std.posix.STDIN_FILENO);
}

pub fn sleepSeconds(seconds: u64) void {
    std.time.sleep(seconds * std.time.ns_per_s);
}

pub const HttpResult = struct {
    status: u16,
    body: []u8,
};

pub fn httpFetch(
    allocator: std.mem.Allocator,
    method: std.http.Method,
    url: []const u8,
    headers: []const std.http.Header,
    payload: ?[]const u8,
) !HttpResult {
    var client: std.http.Client = .{ .allocator = allocator };
    defer client.deinit();
    var body = std.ArrayList(u8).init(allocator);
    var header_buffer: [16 * 1024]u8 = undefined;
    const result = client.fetch(.{
        .location = .{ .url = url },
        .method = method,
        .payload = payload,
        .extra_headers = headers,
        .response_storage = .{ .dynamic = &body },
        .server_header_buffer = &header_buffer,
        .max_append_size = 4 * 1024 * 1024,
    }) catch |err| {
        return fail("HTTP request to `{s}` failed: {s}", .{ url, @errorName(err) });
    };
    return .{ .status = @intFromEnum(result.status), .body = try body.toOwnedSlice() };
}

pub fn hexLower(allocator: std.mem.Allocator, bytes: []const u8) ![]u8 {
    const alphabet = "0123456789abcdef";
    const out = try allocator.alloc(u8, bytes.len * 2);
    for (bytes, 0..) |byte, index| {
        out[index * 2] = alphabet[byte >> 4];
        out[index * 2 + 1] = alphabet[byte & 0x0f];
    }
    return out;
}

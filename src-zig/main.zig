const std = @import("std");
const build_options = @import("build_options");
const util = @import("util.zig");
const version = @import("version.zig");
const git = @import("git.zig");
const release = @import("release.zig");
const once = @import("once/mod.zig");

const skill_text = build_options.skill;

pub fn main() void {
    var arena = std.heap.ArenaAllocator.init(std.heap.page_allocator);
    defer arena.deinit();
    const allocator = arena.allocator();

    run(allocator) catch |err| {
        if (err == error.Ino) {
            std.debug.print("ino: {s}\n", .{util.lastError()});
            std.process.exit(util.requested_exit_code orelse 1);
        }
        std.debug.print("ino: {s}\n", .{@errorName(err)});
        std.process.exit(1);
    };
}

fn run(allocator: std.mem.Allocator) !void {
    const raw = try std.process.argsAlloc(allocator);
    var args = std.ArrayList([]const u8).init(allocator);
    for (raw[1..]) |argument| try args.append(argument);

    if (args.items.len == 0) return release.runReleaseCommand(allocator, .auto, &.{});
    const command = args.items[0];
    if (util.eql(command, "--help") or util.eql(command, "-h")) return printUsage();
    if (util.eql(command, "--version") or util.eql(command, "-V")) {
        util.printOut("ino {s}\n", .{build_options.version});
        return;
    }
    if (util.eql(command, "new")) return newCommand(allocator);
    if (util.eql(command, "skill")) {
        util.printOut("{s}", .{skill_text});
        return;
    }
    if (util.eql(command, "exec")) return execCommand(allocator, args.items[1..]);
    if (util.eql(command, "auto") or util.eql(command, "release")) return release.runReleaseCommand(allocator, .auto, args.items[1..]);
    if (util.eql(command, "patch")) return release.runReleaseCommand(allocator, .patch, args.items[1..]);
    if (util.eql(command, "minor")) return release.runReleaseCommand(allocator, .minor, args.items[1..]);
    if (util.eql(command, "major")) return release.runReleaseCommand(allocator, .major, args.items[1..]);
    if (util.eql(command, "once")) return once.run(allocator, args.items[1..]);
    return util.fail("unrecognized command `{s}`; run `ino --help`", .{command});
}

fn newCommand(allocator: std.mem.Allocator) !void {
    const info = try git.info(allocator);
    util.printOut("semver: {d}.{d}.{d}\n", .{ info.semver.major, info.semver.minor, info.semver.patch });
    util.printOut("autoincrement: {d}\n", .{info.autoincrement});
    util.printOut("commit date: {s}\n", .{info.commit_date});
    util.printOut("commit hash: {s}\n", .{info.commit_hash});
}

fn execCommand(allocator: std.mem.Allocator, arguments: []const []const u8) !void {
    if (arguments.len == 0) return util.fail("ino exec requires a command to run", .{});
    const info = try git.info(allocator);
    const semver = try std.fmt.allocPrint(allocator, "{d}.{d}.{d}", .{
        info.semver.major, info.semver.minor, info.semver.patch,
    });
    const autoincrement = try std.fmt.allocPrint(allocator, "{d}", .{info.autoincrement});
    const env = [_][2][]const u8{
        .{ "INO_VERSION", semver },
        .{ "INO_SEMVER", semver },
        .{ "INO_AUTOINCREMENT", autoincrement },
        .{ "INO_COMMIT_DATE", info.commit_date },
        .{ "INO_COMMIT_HASH", info.commit_hash },
        .{ "VERSION", semver },
        .{ "VERSION_SEMVER", semver },
        .{ "VERSION_AUTOINCREMENT", autoincrement },
        .{ "VERSION_COMMIT_DATE", info.commit_date },
        .{ "VERSION_COMMIT_HASH", info.commit_hash },
    };
    const code = util.runInheritEnv(allocator, arguments, &env) catch |err| {
        return util.fail("starting executable `{s}` for `ino exec`: {s}", .{ arguments[0], @errorName(err) });
    };
    if (code != 0) util.requested_exit_code = code;
    if (code != 0) std.process.exit(code);
}

fn printUsage() void {
    util.printOut(
        \\Ino {s}
        \\
        \\Usage: ino [COMMAND]
        \\
        \\Commands:
        \\  new       Output all determined versions
        \\  skill     Print guidance for creating a Dockerfile
        \\  exec      Execute a command with versions injected as environment variables
        \\  auto      Automatically bump the version from the latest conventional commit and release
        \\  release   Same as auto; add --repo <url> to clone and release a remote repository
        \\  patch     Bump the patch version and release
        \\  minor     Bump the minor version and release
        \\  major     Bump the major version and release
        \\  once      Manage Once-compatible applications
        \\
    , .{build_options.version});
}

test {
    _ = version;
}

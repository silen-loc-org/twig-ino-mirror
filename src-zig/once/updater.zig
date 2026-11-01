const std = @import("std");
const util = @import("../util.zig");
const build_options = @import("build_options");

pub fn run(allocator: std.mem.Allocator) !void {
    if (util.env("INO_SELF_UPDATE_SCRIPT")) |script| {
        const code = util.runInherit(allocator, &.{script}) catch |err| {
            return util.fail("starting self-update script `{s}`: {s}", .{ script, @errorName(err) });
        };
        if (code != 0) return util.failExit(code, "self-update script exited with status {d}", .{code});
        std.debug.print("Ino updated\n", .{});
        return;
    }

    const temporary = try std.fmt.allocPrint(allocator, "/tmp/ino-self-update-{d}", .{std.crypto.random.int(u32)});
    defer std.fs.deleteTreeAbsolute(temporary) catch {};
    const clone = util.run(allocator, &.{ "git", "clone", "--depth", "1", build_options.repository, temporary }) catch |err| {
        return util.fail("starting `git` to update Ino: {s}", .{@errorName(err)});
    };
    if (clone.code != 0) return util.fail("cloning Ino for self-update failed: {s}", .{util.trim(clone.stderr)});
    const build = util.runCwd(allocator, &.{ "zig", "build", "-Doptimize=ReleaseSafe" }, temporary) catch |err| {
        return util.fail("starting `zig build` to update Ino: {s}", .{@errorName(err)});
    };
    if (build.code != 0) return util.fail("building Ino for self-update failed: {s}", .{util.trim(build.stderr)});
    const executable = try std.fs.selfExePathAlloc(allocator);
    const built = try std.fs.path.join(allocator, &.{ temporary, "zig-out", "bin", "ino" });
    std.fs.copyFileAbsolute(built, executable, .{}) catch |err| {
        return util.fail("replacing the Ino executable: {s}", .{@errorName(err)});
    };
    std.debug.print("Ino updated\n", .{});
}

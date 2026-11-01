const std = @import("std");
const util = @import("util.zig");

pub const Semver = struct {
    major: u32,
    minor: u32,
    patch: u32,

    pub fn parse(value: []const u8) !Semver {
        var text = util.trim(value);
        if (text.len > 0 and (text[0] == 'v' or text[0] == 'V')) text = text[1..];
        if (std.mem.indexOfAny(u8, text, "-+")) |index| text = text[0..index];
        var parts = std.mem.splitScalar(u8, text, '.');
        const major = parts.next() orelse return util.fail("missing major version", .{});
        const minor = parts.next() orelse return util.fail("missing minor version", .{});
        const patch = parts.next() orelse return util.fail("missing patch version", .{});
        if (parts.next() != null) return util.fail("version must contain three numeric components", .{});
        return .{
            .major = std.fmt.parseInt(u32, major, 10) catch return util.fail("invalid major version", .{}),
            .minor = std.fmt.parseInt(u32, minor, 10) catch return util.fail("invalid minor version", .{}),
            .patch = std.fmt.parseInt(u32, patch, 10) catch return util.fail("invalid patch version", .{}),
        };
    }

    pub fn bump(self: *Semver, kind: Bump) void {
        switch (kind) {
            .major => {
                self.major += 1;
                self.minor = 0;
                self.patch = 0;
            },
            .minor => {
                self.minor += 1;
                self.patch = 0;
            },
            .patch, .auto => self.patch += 1,
        }
    }

    pub fn format(self: Semver, writer: anytype) !void {
        try writer.print("{d}.{d}.{d}", .{ self.major, self.minor, self.patch });
    }
};

pub const Bump = enum { auto, major, minor, patch };

pub const ProjectKind = enum {
    rust,
    zig,

    pub fn detect() !ProjectKind {
        if (exists("build.zig.zon")) return .zig;
        if (exists("Cargo.toml")) return .rust;
        return util.fail("no supported project manifest found; expected `Cargo.toml` or `build.zig.zon`", .{});
    }

    pub fn manifestPath(self: ProjectKind) []const u8 {
        return switch (self) {
            .rust => "Cargo.toml",
            .zig => "build.zig.zon",
        };
    }
};

fn exists(path: []const u8) bool {
    std.fs.cwd().access(path, .{}) catch return false;
    return true;
}

pub fn currentVersion(allocator: std.mem.Allocator) !Semver {
    const kind = try ProjectKind.detect();
    return switch (kind) {
        .rust => currentRustVersion(allocator),
        .zig => currentZigVersion(allocator),
    };
}

fn currentRustVersion(allocator: std.mem.Allocator) !Semver {
    const manifest = util.readFile(allocator, "Cargo.toml") catch return util.fail(
        "reading project manifest `Cargo.toml`; run this command from a Rust project directory containing Cargo.toml",
        .{},
    );
    var in_package = false;
    var lines = std.mem.splitScalar(u8, manifest, '\n');
    while (lines.next()) |line| {
        const trimmed = util.trim(line);
        if (util.eql(trimmed, "[package]")) {
            in_package = true;
            continue;
        }
        if (util.startsWith(trimmed, "[")) in_package = false;
        if (in_package and util.startsWith(trimmed, "version")) {
            const rest = util.trim(trimmed["version".len..]);
            if (!util.startsWith(rest, "=")) continue;
            const value = util.trim(rest[1..]);
            if (value.len >= 2 and value[0] == '"' and value[value.len - 1] == '"') {
                return Semver.parse(value[1 .. value.len - 1]) catch |err| {
                    return util.fail("invalid [package].version in `Cargo.toml`: {s}", .{@errorName(err)});
                };
            }
        }
    }
    return util.fail("Cargo.toml has no [package].version", .{});
}

fn currentZigVersion(allocator: std.mem.Allocator) !Semver {
    const manifest = util.readFile(allocator, "build.zig.zon") catch return util.fail(
        "reading project manifest `build.zig.zon`; run this command from a Zig project directory containing build.zig.zon",
        .{},
    );
    const value = zigVersion(manifest) orelse return util.fail("build.zig.zon has no .version", .{});
    return Semver.parse(value) catch |err| {
        return util.fail("invalid .version in `build.zig.zon`: {s}", .{@errorName(err)});
    };
}

pub fn zigVersion(manifest: []const u8) ?[]const u8 {
    var lines = std.mem.splitScalar(u8, manifest, '\n');
    while (lines.next()) |raw| {
        const line = util.trim(raw);
        if (!util.startsWith(line, ".version")) continue;
        const rest = util.trim(line[".version".len..]);
        if (!util.startsWith(rest, "=")) continue;
        const value = util.trim(rest[1..]);
        if (value.len < 2 or value[0] != '"') continue;
        const end = std.mem.indexOfScalar(u8, value[1..], '"') orelse continue;
        return value[1 .. 1 + end];
    }
    return null;
}

pub fn updateManifest(allocator: std.mem.Allocator, kind: ProjectKind, version: []const u8) !void {
    switch (kind) {
        .rust => try updateRustManifest(allocator, version),
        .zig => try updateZigManifest(allocator, version),
    }
}

fn updateRustManifest(allocator: std.mem.Allocator, version: []const u8) !void {
    const manifest = try util.readFile(allocator, "Cargo.toml");
    var out = std.ArrayList(u8).init(allocator);
    var in_package = false;
    var updated = false;
    var lines = std.mem.splitScalar(u8, manifest, '\n');
    while (lines.next()) |line| {
        const trimmed = util.trimStart(line, " \t");
        if (util.eql(util.trim(line), "[package]")) {
            in_package = true;
        } else if (util.startsWith(trimmed, "[")) {
            in_package = false;
        }
        if (in_package and !updated and util.startsWith(trimmed, "version")) {
            const rest = util.trim(trimmed["version".len..]);
            if (util.startsWith(rest, "=")) {
                const indentation = line[0 .. line.len - trimmed.len];
                try out.writer().print("{s}version = \"{s}\"", .{ indentation, version });
                updated = true;
                try out.append('\n');
                continue;
            }
        }
        try out.appendSlice(line);
        try out.append('\n');
    }
    if (!updated) return util.fail("Cargo.toml has no [package].version", .{});
    if (!util.endsWith(manifest, "\n") and out.items.len > 0 and out.items[out.items.len - 1] == '\n') {
        out.items.len -= 1;
    }
    try util.writeFileAtomic("Cargo.toml", out.items);
}

fn updateZigManifest(allocator: std.mem.Allocator, version: []const u8) !void {
    const manifest = try util.readFile(allocator, "build.zig.zon");
    var out = std.ArrayList(u8).init(allocator);
    var updated = false;
    var lines = std.mem.splitScalar(u8, manifest, '\n');
    while (lines.next()) |line| {
        const trimmed = util.trimStart(line, " \t");
        if (!updated and util.startsWith(trimmed, ".version")) {
            const rest = util.trim(trimmed[".version".len..]);
            if (util.startsWith(rest, "=")) {
                const indentation = line[0 .. line.len - trimmed.len];
                const comma: []const u8 = if (util.endsWith(trimmed, ",")) "," else "";
                try out.writer().print("{s}.version = \"{s}\"{s}", .{ indentation, version, comma });
                updated = true;
                try out.append('\n');
                continue;
            }
        }
        try out.appendSlice(line);
        try out.append('\n');
    }
    if (!updated) return util.fail("build.zig.zon has no .version", .{});
    if (!util.endsWith(manifest, "\n") and out.items.len > 0 and out.items[out.items.len - 1] == '\n') {
        out.items.len -= 1;
    }
    try util.writeFileAtomic("build.zig.zon", out.items);
}

test "parses and bumps semantic versions" {
    var value = try Semver.parse("v1.2.3-rc.1+build");
    try std.testing.expectEqual(@as(u32, 1), value.major);
    try std.testing.expectEqual(@as(u32, 2), value.minor);
    try std.testing.expectEqual(@as(u32, 3), value.patch);
    value.bump(.minor);
    try std.testing.expectEqual(@as(u32, 1), value.major);
    try std.testing.expectEqual(@as(u32, 3), value.minor);
    try std.testing.expectEqual(@as(u32, 0), value.patch);
}

test "reads zig manifest versions" {
    const manifest =
        \\.{
        \\    .name = .sample,
        \\    .version = "0.4.2",
        \\    .dependencies = .{},
        \\}
    ;
    try std.testing.expectEqualStrings("0.4.2", zigVersion(manifest).?);
}

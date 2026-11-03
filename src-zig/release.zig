const std = @import("std");
const util = @import("util.zig");
const version = @import("version.zig");
const git = @import("git.zig");

pub const DeploymentTarget = struct {
    server: []const u8,
    host: []const u8,
};

pub const ImageMetadata = struct {
    remote: []const u8,
    deployment: ?DeploymentTarget,
};

pub const DeployAction = union(enum) {
    update,
    create: CreateAction,
};

pub const CreateAction = struct {
    api_key: []const u8,
    env: std.StringHashMap([]const u8),
};

const AppStatus = struct {
    host: []const u8 = "",
    image: []const u8 = "",
    running: bool = false,
};

pub fn parseImageMetadata(allocator: std.mem.Allocator, dockerfile: []const u8) !ImageMetadata {
    var labels = std.StringHashMap([]const u8).init(allocator);
    var instruction = std.ArrayList(u8).init(allocator);
    var lines = std.mem.splitScalar(u8, dockerfile, '\n');
    while (lines.next()) |raw| {
        const line = util.trim(raw);
        if (instruction.items.len == 0 and (line.len == 0 or line[0] == '#')) continue;
        const continued = util.endsWith(line, "\\");
        try instruction.appendSlice(if (continued) line[0 .. line.len - 1] else line);
        try instruction.append(' ');
        if (continued) continue;
        var tokens = std.mem.tokenizeAny(u8, instruction.items, " \t\r");
        const directive = tokens.next() orelse {
            instruction.clearRetainingCapacity();
            continue;
        };
        if (std.ascii.eqlIgnoreCase(directive, "LABEL")) {
            while (tokens.next()) |token| {
                const pair = util.splitOnce(token, "=") orelse continue;
                const key = pair[0];
                const value = std.mem.trim(u8, pair[1], "\"'");
                if (util.eql(key, "remote") or util.eql(key, "ino.deploy.server") or util.eql(key, "ino.deploy.host")) {
                    try labels.put(try allocator.dupe(u8, key), try allocator.dupe(u8, value));
                }
            }
        }
        instruction.clearRetainingCapacity();
    }

    const remote = labels.get("remote") orelse return util.fail(
        "Dockerfile must define an image name with LABEL remote=<image>",
        .{},
    );
    if (remote.len == 0) return util.fail("Dockerfile must define an image name with LABEL remote=<image>", .{});
    const server = labels.get("ino.deploy.server");
    const host = labels.get("ino.deploy.host");
    const has_server = server != null and server.?.len > 0;
    const has_host = host != null and host.?.len > 0;
    const deployment: ?DeploymentTarget = if (!has_server and !has_host)
        null
    else if (has_server and has_host)
        .{
            .server = try validateServer(allocator, server.?),
            .host = try validateHost(host.?),
        }
    else
        return util.fail("Dockerfile deployment opt-in requires both ino.deploy.server and ino.deploy.host", .{});
    return .{ .remote = remote, .deployment = deployment };
}

fn validateServer(allocator: std.mem.Allocator, value: []const u8) ![]const u8 {
    const scheme_end = std.mem.indexOf(u8, value, "://") orelse return util.fail("deployment server URL requires a scheme", .{});
    const scheme = value[0..scheme_end];
    var rest = value[scheme_end + 3 ..];
    if (std.mem.indexOfAny(u8, rest, "?#") != null) return util.fail("deployment server URL must be an origin", .{});
    if (std.mem.indexOfScalar(u8, rest, '/')) |index| {
        if (index != rest.len - 1) return util.fail("deployment server URL must be an origin", .{});
        rest = rest[0..index];
    }
    if (std.mem.indexOfScalar(u8, rest, '@') != null) return util.fail("deployment server URL must not include credentials", .{});
    const local = util.startsWith(rest, "localhost") or util.startsWith(rest, "127.0.0.1") or util.startsWith(rest, "[::1]");
    if (!util.eql(scheme, "https") and !(util.eql(scheme, "http") and local)) {
        return util.fail("deployment server URL must use HTTPS (HTTP is allowed only for loopback)", .{});
    }
    return std.fmt.allocPrint(allocator, "{s}://{s}", .{ scheme, rest });
}

fn validateHost(value: []const u8) ![]const u8 {
    if (value.len == 0 or value.len > 253) return util.fail("deployment target host is invalid", .{});
    var labels = std.mem.splitScalar(u8, value, '.');
    while (labels.next()) |label| {
        if (label.len == 0 or label.len > 63) return util.fail("deployment target host is invalid", .{});
        if (!std.ascii.isAlphanumeric(label[0]) or !std.ascii.isAlphanumeric(label[label.len - 1])) {
            return util.fail("deployment target host is invalid", .{});
        }
        for (label) |byte| {
            if (!std.ascii.isAlphanumeric(byte) and byte != '-') return util.fail("deployment target host is invalid", .{});
        }
    }
    return value;
}

fn authHeaders(api_key: []const u8) [1]std.http.Header {
    return .{.{ .name = "authorization", .value = api_key }};
}

fn bearer(allocator: std.mem.Allocator, api_key: []const u8) ![]const u8 {
    return std.fmt.allocPrint(allocator, "Bearer {s}", .{api_key});
}

pub fn deployedHosts(
    allocator: std.mem.Allocator,
    target: DeploymentTarget,
    api_key: []const u8,
) ![]const u8 {
    const url = try std.fmt.allocPrint(allocator, "{s}/api/v1/apps", .{target.server});
    const headers = [_]std.http.Header{.{ .name = "authorization", .value = try bearer(allocator, api_key) }};
    const response = try util.httpFetch(allocator, .GET, url, &headers, null);
    if (response.status < 200 or response.status >= 300) {
        return util.fail("deployment server rejected the app list (HTTP {d})", .{response.status});
    }
    const parsed = std.json.parseFromSlice([]AppStatus, allocator, response.body, .{
        .ignore_unknown_fields = true,
    }) catch return util.fail("deployment server returned an invalid app list", .{});
    var hosts = std.ArrayList(u8).init(allocator);
    for (parsed.value) |app| {
        try hosts.appendSlice(app.host);
        try hosts.append('\n');
    }
    return hosts.items;
}

fn hasHost(hosts: []const u8, host: []const u8) bool {
    var lines = std.mem.splitScalar(u8, hosts, '\n');
    while (lines.next()) |line| {
        if (util.eql(line, host)) return true;
    }
    return false;
}

pub fn checkAppPresence(
    allocator: std.mem.Allocator,
    target: DeploymentTarget,
    api_key: []const u8,
    action: DeployAction,
) !void {
    const hosts = try deployedHosts(allocator, target, api_key);
    const present = hasHost(hosts, target.host);
    switch (action) {
        .update => if (!present) return util.fail(
            "app {s} does not exist on {s}; create it first with `ino once remote create`",
            .{ target.host, target.server },
        ),
        .create => if (present) return util.fail(
            "app {s} already exists on {s}; release with `ino` to update it",
            .{ target.host, target.server },
        ),
    }
}

pub fn updateDeployment(
    allocator: std.mem.Allocator,
    target: DeploymentTarget,
    api_key: []const u8,
    image: []const u8,
) !void {
    const url = try std.fmt.allocPrint(allocator, "{s}/api/v1/apps/{s}", .{ target.server, target.host });
    var body = std.ArrayList(u8).init(allocator);
    try body.appendSlice("{\"image\":");
    try std.json.stringify(image, .{}, body.writer());
    try body.append('}');
    const headers = [_]std.http.Header{
        .{ .name = "authorization", .value = try bearer(allocator, api_key) },
        .{ .name = "content-type", .value = "application/json" },
    };
    const response = try util.httpFetch(allocator, .PATCH, url, &headers, body.items);
    if (response.status >= 200 and response.status < 300) return;
    if (response.status >= 400 and response.status < 500) {
        return util.fail("deployment server rejected the update (HTTP {d})", .{response.status});
    }
    return confirmDeployment(allocator, target, api_key, image);
}

fn confirmDeployment(
    allocator: std.mem.Allocator,
    target: DeploymentTarget,
    api_key: []const u8,
    image: []const u8,
) !void {
    const url = try std.fmt.allocPrint(allocator, "{s}/api/v1/apps", .{target.server});
    const headers = [_]std.http.Header{.{ .name = "authorization", .value = try bearer(allocator, api_key) }};
    var elapsed: u64 = 0;
    while (elapsed < 120) : (elapsed += 1) {
        if (util.httpFetch(allocator, .GET, url, &headers, null)) |response| {
            if (response.status == 401 or response.status == 403) {
                return util.fail("deployment server rejected credentials while confirming the update", .{});
            }
            if (response.status >= 200 and response.status < 300) {
                if (std.json.parseFromSlice([]AppStatus, allocator, response.body, .{ .ignore_unknown_fields = true })) |parsed| {
                    for (parsed.value) |app| {
                        if (util.eql(app.host, target.host) and util.eql(app.image, image) and app.running) return;
                    }
                } else |_| {}
            }
        } else |_| {}
        util.sleepSeconds(1);
    }
    return util.fail("deployment server did not confirm the requested image is running", .{});
}

pub fn createApp(
    allocator: std.mem.Allocator,
    target: DeploymentTarget,
    api_key: []const u8,
    image: []const u8,
    env: std.StringHashMap([]const u8),
) !void {
    const url = try std.fmt.allocPrint(allocator, "{s}/api/v1/apps", .{target.server});
    var body = std.ArrayList(u8).init(allocator);
    try body.appendSlice("{\"image\":");
    try std.json.stringify(image, .{}, body.writer());
    try body.appendSlice(",\"settings\":{\"host\":");
    try std.json.stringify(target.host, .{}, body.writer());
    try body.appendSlice(",\"env\":{");
    var first = true;
    var iterator = env.iterator();
    while (iterator.next()) |entry| {
        if (!first) try body.append(',');
        first = false;
        try std.json.stringify(entry.key_ptr.*, .{}, body.writer());
        try body.append(':');
        try std.json.stringify(entry.value_ptr.*, .{}, body.writer());
    }
    try body.appendSlice("}}}");
    const headers = [_]std.http.Header{
        .{ .name = "authorization", .value = try bearer(allocator, api_key) },
        .{ .name = "content-type", .value = "application/json" },
    };
    const response = try util.httpFetch(allocator, .POST, url, &headers, body.items);
    if (response.status >= 200 and response.status < 300) return;
    return util.fail("deployment server could not create the app (HTTP {d})", .{response.status});
}

pub const ReleaseOptions = struct {
    repository: ?[]const u8 = null,
};

/// Parse the arguments of a release command. An empty list keeps the existing
/// "release the current directory" behavior; `--repo <url>` (or `--repo=<url>`)
/// selects a repository to clone first.
pub fn parseReleaseArguments(arguments: []const []const u8) !ReleaseOptions {
    var options = ReleaseOptions{};
    var index: usize = 0;
    while (index < arguments.len) : (index += 1) {
        const argument = arguments[index];
        if (util.eql(argument, "--repo") or util.eql(argument, "-r")) {
            index += 1;
            if (index >= arguments.len or arguments[index].len == 0) {
                return util.fail("`--repo` requires a repository URL", .{});
            }
            if (options.repository != null) return util.fail("`--repo` may be given only once", .{});
            options.repository = arguments[index];
        } else if (util.startsWith(argument, "--repo=")) {
            const value = argument["--repo=".len..];
            if (value.len == 0) return util.fail("`--repo` requires a repository URL", .{});
            if (options.repository != null) return util.fail("`--repo` may be given only once", .{});
            options.repository = value;
        } else {
            return util.fail("unrecognized release argument `{s}`; supported: --repo <url>", .{argument});
        }
    }
    return options;
}

pub fn runReleaseCommand(
    allocator: std.mem.Allocator,
    requested_bump: version.Bump,
    arguments: []const []const u8,
) !void {
    const options = try parseReleaseArguments(arguments);
    if (options.repository) |repository| {
        return runReleaseFromRepo(allocator, requested_bump, .update, repository);
    }
    return runRelease(allocator, requested_bump, .update);
}

/// Clone `repository` into a temporary directory and run the normal release
/// flow there. The API key is checked before cloning so an unattended CI run
/// fails before it mutates or publishes anything.
pub fn runReleaseFromRepo(
    allocator: std.mem.Allocator,
    requested_bump: version.Bump,
    action: DeployAction,
    repository: []const u8,
) !void {
    const api_key = util.env("INO_API_KEY") orelse return util.fail(
        "INO_API_KEY must be set before `ino release --repo`",
        .{},
    );
    if (api_key.len == 0) return util.fail(
        "INO_API_KEY must be set before `ino release --repo`",
        .{},
    );

    const original = try std.process.getCwdAlloc(allocator);
    const temporary = try temporaryDirectory(allocator);
    std.posix.chdir(temporary) catch |err| {
        std.fs.deleteTreeAbsolute(temporary) catch {};
        return util.fail("entering temporary clone `{s}`: {s}", .{ temporary, @errorName(err) });
    };
    defer {
        std.posix.chdir(original) catch {};
        std.fs.deleteTreeAbsolute(temporary) catch {};
    }

    util.printOut("cloning {s}\n", .{repository});
    const clone = util.run(allocator, &.{ "git", "clone", "--", repository, "." }) catch |err| {
        return util.fail("starting `git clone`: {s}", .{@errorName(err)});
    };
    if (clone.code != 0) {
        return util.fail("cloning `{s}` failed: {s}", .{ repository, util.trim(clone.stderr) });
    }

    return runRelease(allocator, requested_bump, action);
}

fn temporaryDirectory(allocator: std.mem.Allocator) ![]const u8 {
    const configured = util.env("TMPDIR") orelse util.env("TEMP") orelse "/tmp";
    const base = if (configured.len == 0) "/tmp" else std.mem.trimRight(u8, configured, "/");
    const path = try std.fmt.allocPrint(allocator, "{s}/ino-release-{d}", .{ base, std.crypto.random.int(u64) });
    std.fs.makeDirAbsolute(path) catch |err| {
        return util.fail("creating temporary directory `{s}`: {s}", .{ path, @errorName(err) });
    };
    return path;
}

pub fn runRelease(
    allocator: std.mem.Allocator,
    requested_bump: version.Bump,
    action: DeployAction,
) !void {
    const bump: version.Bump = switch (requested_bump) {
        .auto => git.inferBump(try git.headMessage(allocator)),
        else => requested_bump,
    };
    const project = try version.ProjectKind.detect();
    var current = try version.currentVersion(allocator);
    current.bump(bump);
    const new_version = try std.fmt.allocPrint(allocator, "{d}.{d}.{d}", .{ current.major, current.minor, current.patch });

    const metadata: ?ImageMetadata = if (std.fs.cwd().access("Dockerfile", .{})) |_| blk: {
        const dockerfile = try util.readFile(allocator, "Dockerfile");
        break :blk try parseImageMetadata(allocator, dockerfile);
    } else |_| null;
    const docker_image = if (metadata) |value| value.remote else null;
    const target = if (metadata) |value| value.deployment else null;
    if (target == null and action == .create) {
        return util.fail("creating a remote app requires ino.deploy.server and ino.deploy.host labels in the Dockerfile", .{});
    }
    const deployment_key: ?[]const u8 = if (target) |_| blk: {
        const key = switch (action) {
            .update => util.env("INO_API_KEY") orelse return util.fail("INO_API_KEY must be set for an opted-in deployment", .{}),
            .create => |create| create.api_key,
        };
        if (key.len == 0) return util.fail("INO_API_KEY must be set for an opted-in deployment", .{});
        break :blk key;
    } else null;

    try version.updateManifest(allocator, project, new_version);
    if (project == .rust) try updateLockfilePackageVersion(allocator, new_version);

    if (docker_image) |image| {
        const tagged = try std.fmt.allocPrint(allocator, "{s}:{s}", .{ image, new_version });
        const latest = try std.fmt.allocPrint(allocator, "{s}:latest", .{image});
        const code = util.runInherit(allocator, &.{
            "docker", "buildx", "build", "--provenance=false", "--push",
            "-t",     tagged,   "-t",    latest,               ".",
        }) catch return util.fail("starting `docker` for release", .{});
        if (code != 0) return util.fail("running `docker` for release failed with status {d}", .{code});
    }

    try git.stageAndCommit(allocator, project, new_version);
    try git.push(allocator);

    if (target) |deployment_target| {
        const key = deployment_key.?;
        try checkAppPresence(allocator, deployment_target, key, action);
        const image = try std.fmt.allocPrint(allocator, "{s}:{s}", .{ docker_image.?, new_version });
        switch (action) {
            .update => try updateDeployment(allocator, deployment_target, key, image),
            .create => |create| try createApp(allocator, deployment_target, key, image, create.env),
        }
        const outcome = if (action == .update) "deployed" else "created";
        util.printOut("bumped {s} to {s}; released {s}; {s} {s}\n", .{
            project.manifestPath(), new_version, image, outcome, deployment_target.host,
        });
        return;
    }

    if (docker_image) |image| {
        util.printOut("bumped {s} to {s}; released {s}:{s}\n", .{ project.manifestPath(), new_version, image, new_version });
    } else {
        util.printOut("bumped {s} to {s}; skipped Docker build (no Dockerfile found)\n", .{ project.manifestPath(), new_version });
    }
}

fn updateLockfilePackageVersion(allocator: std.mem.Allocator, new_version: []const u8) !void {
    const manifest = try util.readFile(allocator, "Cargo.toml");
    const package_name = try manifestPackageName(manifest);
    const lockfile = util.readFile(allocator, "Cargo.lock") catch return util.fail("reading `Cargo.lock` for release", .{});
    var out = std.ArrayList(u8).init(allocator);
    var block = std.ArrayList([]const u8).init(allocator);
    var updated = false;
    var lines = std.mem.splitScalar(u8, lockfile, '\n');
    while (lines.next()) |line| {
        if (util.eql(util.trim(line), "[[package]]")) {
            if (block.items.len > 0 and try emitLockBlock(&out, block.items, package_name, new_version)) updated = true;
            block.clearRetainingCapacity();
            try out.appendSlice(line);
            try out.append('\n');
        } else {
            try block.append(line);
        }
    }
    if (block.items.len > 0 and try emitLockBlock(&out, block.items, package_name, new_version)) updated = true;
    if (!updated) return util.fail("Cargo.lock has no workspace package named `{s}`", .{package_name});
    if (!util.endsWith(lockfile, "\n") and out.items.len > 0 and out.items[out.items.len - 1] == '\n') {
        out.items.len -= 1;
    }
    try util.writeFileAtomic("Cargo.lock", out.items);
}

fn emitLockBlock(
    out: *std.ArrayList(u8),
    block: []const []const u8,
    package_name: []const u8,
    new_version: []const u8,
) !bool {
    var name: ?[]const u8 = null;
    var has_source = false;
    var version_line: ?usize = null;
    for (block, 0..) |line, index| {
        const trimmed = util.trim(line);
        if (util.startsWith(trimmed, "name = ")) {
            name = std.mem.trim(u8, trimmed["name = ".len..], "\"");
        } else if (util.startsWith(trimmed, "source = ")) {
            has_source = true;
        } else if (util.startsWith(trimmed, "version = ")) {
            version_line = index;
        }
    }
    const matches = name != null and util.eql(name.?, package_name) and !has_source and version_line != null;
    for (block, 0..) |line, index| {
        if (matches and index == version_line.?) {
            try out.appendSlice("version = \"");
            try out.appendSlice(new_version);
            try out.appendSlice("\"\n");
        } else {
            try out.appendSlice(line);
            try out.append('\n');
        }
    }
    return matches;
}

fn manifestPackageName(manifest: []const u8) ![]const u8 {
    var in_package = false;
    var lines = std.mem.splitScalar(u8, manifest, '\n');
    while (lines.next()) |raw| {
        const line = util.trim(if (std.mem.indexOfScalar(u8, raw, '#')) |index| raw[0..index] else raw);
        if (util.startsWith(line, "[")) {
            in_package = util.eql(line, "[package]");
            continue;
        }
        if (in_package and util.startsWith(line, "name")) {
            const rest = util.trim(line["name".len..]);
            if (!util.startsWith(rest, "=")) continue;
            const value = std.mem.trim(u8, util.trim(rest[1..]), "\"'");
            if (value.len > 0) return value;
            return util.fail("Cargo.toml [package].name is empty", .{});
        }
    }
    return util.fail("Cargo.toml has no [package].name", .{});
}

test "parses dockerfile image and deployment labels" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const metadata = try parseImageMetadata(
        arena.allocator(),
        "FROM scratch\nLABEL remote=\"owner/app\" \\\n      ino.deploy.server=\"https://ino.example.test\" \\\n      ino.deploy.host=\"app.example.test\"\n",
    );
    try std.testing.expectEqualStrings("owner/app", metadata.remote);
    try std.testing.expectEqualStrings("https://ino.example.test", metadata.deployment.?.server);
    try std.testing.expectEqualStrings("app.example.test", metadata.deployment.?.host);
}

test "rejects incomplete deployment labels" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    try std.testing.expectError(
        error.Ino,
        parseImageMetadata(arena.allocator(), "LABEL remote=owner/app ino.deploy.server=https://ino.example.test\n"),
    );
}

test "parses release arguments with and without --repo" {
    const local = try parseReleaseArguments(&.{});
    try std.testing.expect(local.repository == null);

    const separate = try parseReleaseArguments(&.{ "--repo", "https://example.test/app.git" });
    try std.testing.expectEqualStrings("https://example.test/app.git", separate.repository.?);

    const joined = try parseReleaseArguments(&.{"--repo=https://example.test/app.git"});
    try std.testing.expectEqualStrings("https://example.test/app.git", joined.repository.?);

    const short = try parseReleaseArguments(&.{ "-r", "https://example.test/app.git" });
    try std.testing.expectEqualStrings("https://example.test/app.git", short.repository.?);
}

test "rejects incomplete release arguments" {
    try std.testing.expectError(error.Ino, parseReleaseArguments(&.{"--repo"}));
    try std.testing.expectError(error.Ino, parseReleaseArguments(&.{"--repo="}));
    try std.testing.expectError(error.Ino, parseReleaseArguments(&.{ "--repo", "a", "--repo", "b" }));
    try std.testing.expectError(error.Ino, parseReleaseArguments(&.{"--unknown"}));
}

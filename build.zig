const std = @import("std");

const manifest = @embedFile("build.zig.zon");

fn manifestVersion() []const u8 {
    const marker = ".version = \"";
    const start = std.mem.indexOf(u8, manifest, marker) orelse return "0.0.0";
    const rest = manifest[start + marker.len ..];
    const end = std.mem.indexOfScalar(u8, rest, '"') orelse return "0.0.0";
    return rest[0..end];
}

pub fn build(b: *std.Build) void {
    const target = b.standardTargetOptions(.{});
    const optimize = b.option(std.builtin.OptimizeMode, "optimize", "Prioritize performance, safety, or binary size") orelse .ReleaseSafe;

    const options = b.addOptions();
    options.addOption([]const u8, "version", manifestVersion());
    options.addOption([]const u8, "repository", "https://twig.silenlocatelli.ch/twig/ino");
    options.addOption([]const u8, "skill", @embedFile("skills/ino-once/SKILL.md"));

    const exe = b.addExecutable(.{
        .name = "ino",
        .root_source_file = b.path("src-zig/main.zig"),
        .target = target,
        .optimize = optimize,
    });
    exe.root_module.addOptions("build_options", options);
    b.installArtifact(exe);

    const run_step = b.step("run", "Run ino");
    const run_cmd = b.addRunArtifact(exe);
    if (b.args) |args| run_cmd.addArgs(args);
    run_step.dependOn(&run_cmd.step);

    const tests = b.addTest(.{
        .root_source_file = b.path("src-zig/main.zig"),
        .target = target,
        .optimize = optimize,
    });
    tests.root_module.addOptions("build_options", options);
    const run_tests = b.addRunArtifact(tests);
    const test_step = b.step("test", "Run tests");
    test_step.dependOn(&run_tests.step);

    // End-to-end CLI checks; the test harness needs the built binary's path.
    const cli_test_exe = b.addExecutable(.{
        .name = "ino-cli-test",
        .root_source_file = b.path("src-zig/cli_test.zig"),
        .target = b.graph.host,
        .optimize = optimize,
    });
    const run_cli_test = b.addRunArtifact(cli_test_exe);
    run_cli_test.addArtifactArg(exe);
    test_step.dependOn(&run_cli_test.step);
}

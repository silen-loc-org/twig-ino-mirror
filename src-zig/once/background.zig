const std = @import("std");
const util = @import("../util.zig");
const ns = @import("namespace.zig");
const operations = @import("operations.zig");
const proxy = @import("proxy.zig");
const backup_mod = @import("backup.zig");
const model = @import("model.zig");
const updater = @import("updater.zig");

pub fn run(allocator: std.mem.Allocator, namespace_name: []const u8, args: []const []const u8) !void {
    if (args.len == 0) return util.fail("background requires install, uninstall, or run", .{});
    const command = args[0];
    if (util.eql(command, "install")) return install(allocator, namespace_name, args[1..]);
    if (util.eql(command, "uninstall")) return uninstall(namespace_name);
    if (util.eql(command, "run")) return runForeground(allocator, namespace_name, args[1..]);
    return util.fail("background requires install, uninstall, or run", .{});
}

fn install(allocator: std.mem.Allocator, namespace_name: []const u8, args: []const []const u8) !void {
    if (std.os.linux.geteuid() != 0) return util.fail("background service install/uninstall must be run as root", .{});
    const take_over = for (args) |arg| {
        if (util.eql(arg, "--take-over-once")) break true;
    } else false;
    const upstream = try std.fmt.allocPrint(allocator, "{s}-background", .{namespace_name});
    const service_name = try std.fmt.allocPrint(allocator, "ino-{s}-background", .{namespace_name});
    const systemd_path = try std.fmt.allocPrint(allocator, "/etc/systemd/system/{s}.service", .{service_name});
    if (std.fs.accessAbsolute(systemd_path, .{})) |_| {
        std.debug.print("Ino background service is already installed\n", .{});
        return;
    } else |_| {}
    const upstream_path = try std.fmt.allocPrint(allocator, "/etc/systemd/system/{s}.service", .{upstream});
    if (std.fs.accessAbsolute(upstream_path, .{})) |_| {
        if (!take_over) return util.fail("Once background service is installed; rerun with --take-over-once to hand it to Ino", .{});
        _ = util.run(allocator, &.{ "systemctl", "disable", "--now", try std.fmt.allocPrint(allocator, "{s}.service", .{upstream}) }) catch {};
    } else |_| {}

    const executable = try std.fs.selfExePathAlloc(allocator);
    const unit = try std.fmt.allocPrint(allocator,
        \\[Unit]
        \\Description=Ino background tasks ({s})
        \\After=network.target docker.service
        \\
        \\[Service]
        \\Type=simple
        \\ExecStart={s} once --namespace {s} background run
        \\Restart=always
        \\RestartSec=5
        \\
        \\[Install]
        \\WantedBy=multi-user.target
        \\
    , .{ namespace_name, executable, namespace_name });
    std.fs.makeDirAbsolute("/etc/systemd/system") catch {};
    const file = std.fs.createFileAbsolute(systemd_path, .{}) catch |err| {
        return util.fail("writing service file `{s}`: {s}", .{ systemd_path, @errorName(err) });
    };
    defer file.close();
    file.writeAll(unit) catch |err| {
        return util.fail("writing service file `{s}`: {s}", .{ systemd_path, @errorName(err) });
    };
    _ = util.run(allocator, &.{ "systemctl", "daemon-reload" }) catch {};
    const enabled = util.run(allocator, &.{ "systemctl", "enable", "--now", try std.fmt.allocPrint(allocator, "{s}.service", .{service_name}) }) catch |err| {
        return util.fail("starting service manager `systemctl`: {s}", .{@errorName(err)});
    };
    if (enabled.code != 0) return util.fail("running service manager `systemctl`: {s}", .{util.trim(enabled.stderr)});
    std.debug.print("Installed and started Ino background service\n", .{});
}

fn uninstall(namespace_name: []const u8) !void {
    if (std.os.linux.geteuid() != 0) return util.fail("background service install/uninstall must be run as root", .{});
    const allocator = std.heap.page_allocator;
    const service_name = try std.fmt.allocPrint(allocator, "ino-{s}-background", .{namespace_name});
    const path = try std.fmt.allocPrint(allocator, "/etc/systemd/system/{s}.service", .{service_name});
    if (std.fs.accessAbsolute(path, .{})) |_| {} else |_| {
        std.debug.print("Ino background service is not installed\n", .{});
        return;
    }
    _ = util.run(allocator, &.{ "systemctl", "disable", "--now", try std.fmt.allocPrint(allocator, "{s}.service", .{service_name}) }) catch {};
    std.fs.deleteFileAbsolute(path) catch {};
    _ = util.run(allocator, &.{ "systemctl", "daemon-reload" }) catch {};
    std.debug.print("Uninstalled Ino background service\n", .{});
}

fn runForeground(allocator: std.mem.Allocator, namespace_name: []const u8, args: []const []const u8) !void {
    var once = false;
    var no_self_update = false;
    for (args) |arg| {
        if (util.eql(arg, "--once")) once = true;
        if (util.eql(arg, "--no-self-update")) no_self_update = true;
    }
    while (true) {
        const updated = checkOnce(allocator, namespace_name, no_self_update) catch |err| blk: {
            if (once) return err;
            std.debug.print("ino: background check failed: {s}\n", .{errorText(err)});
            break :blk false;
        };
        if (updated) return;
        if (once) return;
        std.time.sleep(5 * 60 * std.time.ns_per_s);
    }
}

fn checkOnce(allocator: std.mem.Allocator, namespace_name: []const u8, no_self_update: bool) !bool {
    var namespace = try ns.Namespace.restore(allocator, namespace_name);
    const has_proxy = namespace.proxy_settings != null;
    var state = if (has_proxy) try proxy.loadState(allocator, &namespace) else model.OnceState.init(allocator);

    if (!no_self_update and util.env("INO_NO_SELF_UPDATE") == null and state.selfUpdateDue()) {
        const result = updater.run(allocator);
        state.recordSelfUpdate(allocator, if (result) |_| null else |err| errorText(err));
        if (has_proxy) proxy.saveState(allocator, &namespace, state) catch {};
        if (result) |_| return true else |_| {}
    }

    var app_names = std.ArrayList([]const u8).init(allocator);
    for (namespace.applications.items) |app| {
        if (app.running) try app_names.append(app.settings.name);
    }
    for (app_names.items) |app_name| {
        const app = namespace.findName(app_name) catch continue;
        if (app.settings.auto_update and state.updateDue(app_name)) {
            if (operations.autoUpdate(allocator, &namespace, app_name)) |_| {
                state.recordUpdate(allocator, app_name, null) catch {};
            } else |err| {
                state.recordUpdate(allocator, app_name, errorText(err)) catch {};
                std.debug.print("ino: automatic update failed: {s}\n", .{errorText(err)});
            }
        }
        const current = namespace.findName(app_name) catch continue;
        if (current.settings.backup.auto_backup and state.backupDue(app_name)) {
            const filename = try std.fmt.allocPrint(allocator, "{s}/{s}-{s}.tar.gz", .{ current.settings.backup.path, app_name, backupTimestamp(allocator) });
            if (backup_mod.create(allocator, &namespace, current, filename)) |_| {
                state.recordBackup(allocator, app_name, null) catch {};
            } else |err| {
                state.recordBackup(allocator, app_name, errorText(err)) catch {};
                std.debug.print("ino: automatic backup failed: {s}\n", .{errorText(err)});
            }
            backup_mod.trimOldBackups(allocator, app_name, current.settings.backup.path) catch {};
        }
    }
    if (has_proxy) try proxy.saveState(allocator, &namespace, state);
    return false;
}

fn backupTimestamp(allocator: std.mem.Allocator) []const u8 {
    const seconds = std.time.timestamp();
    const epoch = std.time.epoch.EpochSeconds{ .secs = @intCast(seconds) };
    const day = epoch.getEpochDay().calculateYearDay();
    const month_day = day.calculateMonthDay();
    const seconds_day = epoch.getDaySeconds();
    return std.fmt.allocPrint(allocator, "{d:0>4}{d:0>2}{d:0>2}-{d:0>2}{d:0>2}{d:0>2}", .{
        day.year,
        month_day.month.numeric(),
        month_day.day_index + 1,
        seconds_day.getHoursIntoDay(),
        seconds_day.getMinutesIntoHour(),
        seconds_day.getSecondsIntoMinute(),
    }) catch "";
}

fn errorText(err: anyerror) []const u8 {
    return if (err == error.Ino) util.lastError() else @errorName(err);
}

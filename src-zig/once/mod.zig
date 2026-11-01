const std = @import("std");
const util = @import("../util.zig");
const build_options = @import("build_options");
const ns = @import("namespace.zig");
const docker = @import("docker.zig");
const model = @import("model.zig");
const operations = @import("operations.zig");
const settings_mod = @import("settings.zig");
const proxy = @import("proxy.zig");
const backup_mod = @import("backup.zig");
const server = @import("server.zig");
const background = @import("background.zig");
const remote = @import("remote.zig");
const updater = @import("updater.zig");

pub fn run(allocator: std.mem.Allocator, args: []const []const u8) !void {
    var namespace_name: []const u8 = "once";
    var command_args = std.ArrayList([]const u8).init(allocator);
    var index: usize = 0;
    while (index < args.len) : (index += 1) {
        const arg = args[index];
        if (util.eql(arg, "-n") or util.eql(arg, "--namespace")) {
            index += 1;
            if (index >= args.len) return util.fail("--namespace requires a value", .{});
            namespace_name = args[index];
        } else if (util.startsWith(arg, "--namespace=")) {
            namespace_name = arg["--namespace=".len..];
        } else {
            try command_args.append(arg);
        }
    }
    if (command_args.items.len == 0) return printHelp();
    const command = command_args.items[0];
    if (util.eql(command, "--help") or util.eql(command, "-h")) return printHelp();
    if (util.eql(command, "version")) {
        std.debug.print("ino {s} (Once compatibility v0.3.4)\n", .{build_options.version});
        return;
    }
    if (util.eql(command, "self-update")) return updater.run(allocator);
    if (util.eql(command, "remote")) {
        if (command_args.items.len < 2 or !util.eql(command_args.items[1], "create")) return util.fail("expected `ino once remote create`", .{});
        return remote.create(allocator);
    }
    if (util.eql(command, "background")) return background.run(allocator, namespace_name, command_args.items[1..]);
    if (util.eql(command, "server")) return server.run(allocator, namespace_name, command_args.items[1..]);

    var namespace = try ns.Namespace.restore(allocator, namespace_name);
    const rest = command_args.items[1..];

    if (util.eql(command, "list") or util.eql(command, "ls")) {
        operations.list(&namespace);
        return;
    }
    if (util.eql(command, "start")) {
        if (rest.len < 1) return util.fail("start requires an application hostname", .{});
        return operations.start(allocator, &namespace, rest[0], true);
    }
    if (util.eql(command, "stop")) {
        if (rest.len < 1) return util.fail("stop requires an application hostname", .{});
        return operations.stop(allocator, &namespace, rest[0], true);
    }
    if (util.eql(command, "remove") or util.eql(command, "rm")) {
        if (rest.len < 1) return util.fail("remove requires an application hostname", .{});
        var remove_data = false;
        for (rest[1..]) |arg| if (util.eql(arg, "--remove-data")) {
            remove_data = true;
        };
        return operations.remove(allocator, &namespace, rest[0], remove_data, true);
    }
    if (util.eql(command, "teardown")) {
        var remove_data = false;
        for (rest) |arg| if (util.eql(arg, "--remove-data")) {
            remove_data = true;
        };
        return operations.teardown(allocator, &namespace, remove_data);
    }
    if (util.eql(command, "exec")) {
        if (rest.len < 2) return util.fail("exec requires an application hostname and a command", .{});
        return operations.exec(allocator, &namespace, rest[0], rest[1..]);
    }
    if (util.eql(command, "deploy")) {
        if (rest.len < 1) return util.fail("deploy requires an image", .{});
        const flags = try parseSettings(allocator, rest);
        return operations.deploy(allocator, &namespace, rest[0], flags, true);
    }
    if (util.eql(command, "backup")) {
        if (rest.len < 2) return util.fail("backup requires an application hostname and a filename", .{});
        return operations.backup(allocator, &namespace, rest[0], rest[1]);
    }
    if (util.eql(command, "restore")) {
        if (rest.len < 1) return util.fail("restore requires a filename", .{});
        return operations.restore(allocator, &namespace, rest[0]);
    }
    if (util.eql(command, "update")) {
        if (rest.len < 1) return util.fail("update requires an application hostname", .{});
        const flags = try parseSettings(allocator, rest);
        const image = optionValue(rest, "--image");
        return operations.update(allocator, &namespace, rest[0], flags, image, true);
    }
    if (util.eql(command, "keys")) {
        if (rest.len < 2) return util.fail("keys requires reset or set and an application hostname", .{});
        const action = rest[0];
        if (util.eql(action, "reset")) {
            var secret = false;
            var vapid = false;
            for (rest[2..]) |arg| {
                if (util.eql(arg, "--secret-key-base")) secret = true;
                if (util.eql(arg, "--vapid")) vapid = true;
            }
            return operations.resetKeys(allocator, &namespace, rest[1], secret, vapid);
        }
        if (util.eql(action, "set")) {
            return operations.setKeys(allocator, &namespace, rest[1], optionValue(rest, "--secret-key-base"), optionValue(rest, "--vapid"));
        }
        return util.fail("keys requires reset or set", .{});
    }
    return util.fail("unrecognized `ino once {s}` command; run `ino once --help`", .{command});
}

fn optionValue(args: []const []const u8, name: []const u8) ?[]const u8 {
    for (args, 0..) |arg, index| {
        if (util.eql(arg, name)) {
            if (index + 1 < args.len) return args[index + 1];
            return null;
        }
        if (util.startsWith(arg, name) and arg.len > name.len and arg[name.len] == '=') {
            return arg[name.len + 1 ..];
        }
    }
    return null;
}

fn boolOption(args: []const []const u8, name: []const u8) ?bool {
    for (args) |arg| {
        if (util.eql(arg, name)) return true;
        if (util.startsWith(arg, name) and arg.len > name.len and arg[name.len] == '=') {
            return util.parseBool(arg[name.len + 1 ..]) orelse true;
        }
    }
    return null;
}

pub fn parseSettings(allocator: std.mem.Allocator, args: []const []const u8) !settings_mod.SettingsFlags {
    var flags = settings_mod.SettingsFlags{};
    var env = std.ArrayList([]const u8).init(allocator);
    var index: usize = 0;
    while (index < args.len) : (index += 1) {
        const arg = args[index];
        if (util.eql(arg, "--env")) {
            index += 1;
            if (index >= args.len) return util.fail("--env requires a value", .{});
            try env.append(args[index]);
        } else if (util.startsWith(arg, "--env=")) {
            try env.append(arg["--env=".len..]);
        } else if (util.eql(arg, "--host")) {
            index += 1;
            if (index < args.len) flags.host = args[index];
        } else if (util.startsWith(arg, "--host=")) {
            flags.host = arg["--host=".len..];
        } else if (util.eql(arg, "--disable-tls")) {
            flags.disable_tls = true;
        } else if (util.startsWith(arg, "--disable-tls=")) {
            flags.disable_tls = util.parseBool(arg["--disable-tls=".len..]) orelse true;
        } else if (util.eql(arg, "--auto-update")) {
            flags.auto_update = true;
        } else if (util.startsWith(arg, "--auto-update=")) {
            flags.auto_update = util.parseBool(arg["--auto-update=".len..]) orelse true;
        } else if (util.eql(arg, "--auto-backup")) {
            flags.auto_backup = true;
        } else if (util.startsWith(arg, "--auto-backup=")) {
            flags.auto_backup = util.parseBool(arg["--auto-backup=".len..]) orelse true;
        } else if (util.eql(arg, "--smtp-server")) {
            index += 1;
            if (index < args.len) flags.smtp_server = args[index];
        } else if (util.startsWith(arg, "--smtp-server=")) {
            flags.smtp_server = arg["--smtp-server=".len..];
        } else if (util.eql(arg, "--smtp-port")) {
            index += 1;
            if (index < args.len) flags.smtp_port = args[index];
        } else if (util.startsWith(arg, "--smtp-port=")) {
            flags.smtp_port = arg["--smtp-port=".len..];
        } else if (util.eql(arg, "--smtp-username")) {
            index += 1;
            if (index < args.len) flags.smtp_username = args[index];
        } else if (util.startsWith(arg, "--smtp-username=")) {
            flags.smtp_username = arg["--smtp-username=".len..];
        } else if (util.eql(arg, "--smtp-password")) {
            index += 1;
            if (index < args.len) flags.smtp_password = args[index];
        } else if (util.startsWith(arg, "--smtp-password=")) {
            flags.smtp_password = arg["--smtp-password=".len..];
        } else if (util.eql(arg, "--smtp-from")) {
            index += 1;
            if (index < args.len) flags.smtp_from = args[index];
        } else if (util.startsWith(arg, "--smtp-from=")) {
            flags.smtp_from = arg["--smtp-from=".len..];
        } else if (util.eql(arg, "--cpus")) {
            index += 1;
            if (index < args.len) flags.cpus = std.fmt.parseInt(u32, args[index], 10) catch null;
        } else if (util.startsWith(arg, "--cpus=")) {
            flags.cpus = std.fmt.parseInt(u32, arg["--cpus=".len..], 10) catch null;
        } else if (util.eql(arg, "--memory")) {
            index += 1;
            if (index < args.len) flags.memory = std.fmt.parseInt(u32, args[index], 10) catch null;
        } else if (util.startsWith(arg, "--memory=")) {
            flags.memory = std.fmt.parseInt(u32, arg["--memory=".len..], 10) catch null;
        } else if (util.eql(arg, "--backup-path")) {
            index += 1;
            if (index < args.len) flags.backup_path = args[index];
        } else if (util.startsWith(arg, "--backup-path=")) {
            flags.backup_path = arg["--backup-path=".len..];
        } else if (util.eql(arg, "--registry-username")) {
            index += 1;
            if (index < args.len) flags.registry_username = args[index];
        } else if (util.startsWith(arg, "--registry-username=")) {
            flags.registry_username = arg["--registry-username=".len..];
        } else if (util.eql(arg, "--registry-password")) {
            index += 1;
            if (index < args.len) flags.registry_password = args[index];
        } else if (util.startsWith(arg, "--registry-password=")) {
            flags.registry_password = arg["--registry-password=".len..];
        } else if (util.eql(arg, "--registry-password-stdin")) {
            flags.registry_password_stdin = true;
        }
    }
    if (env.items.len > 0) {
        flags.env = env.items;
        flags.env_provided = true;
    }
    return flags;
}

fn printHelp() void {
    std.debug.print(
        \\Usage: ino once [OPTIONS] <COMMAND>
        \\
        \\Options:
        \\  -n, --namespace <NAMESPACE>  namespace for containers [default: once]
        \\  -h, --help                   Print help
        \\
        \\Commands:
        \\  list     List installed applications
        \\  start    Start an application
        \\  stop     Stop an application
        \\  remove   Remove an application
        \\  teardown Remove all applications and the proxy
        \\  exec     Execute a command in an application container
        \\  deploy   Deploy an application from a Docker image
        \\  backup   Backup an application to a new archive
        \\  restore  Restore an application from a backup archive
        \\  update   Update an application's image or settings
        \\  keys     Manage application secret keys
        \\  self-update Update Ino using Zig or INO_SELF_UPDATE_SCRIPT
        \\  background Manage scheduled backups and updates
        \\  version  Print Ino and Once compatibility versions
        \\  server   Run or set up the Ino VPS management server
        \\  remote   Manage the app on the remote Ino server
        \\
    , .{});
}

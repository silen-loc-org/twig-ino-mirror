const std = @import("std");
const util = @import("util.zig");

const block_size = 512;

fn writeOctal(field: []u8, value: u64) void {
    var buffer: [32]u8 = undefined;
    const text = std.fmt.bufPrint(&buffer, "{o}", .{value}) catch "0";
    const width = field.len - 1;
    @memset(field, '0');
    const start = width - @min(width, text.len);
    @memcpy(field[start..width], text[text.len - @min(width, text.len) ..]);
    field[width] = 0;
}

pub fn appendFile(out: *std.ArrayList(u8), name: []const u8, data: []const u8, mode: u32) !void {
    if (name.len >= 100) return util.fail("tar entry name is too long", .{});
    var header = [_]u8{0} ** block_size;
    @memcpy(header[0..name.len], name);
    writeOctal(header[100..108], mode);
    writeOctal(header[108..116], 0);
    writeOctal(header[116..124], 0);
    writeOctal(header[124..136], data.len);
    writeOctal(header[136..148], @intCast(std.time.timestamp()));
    @memset(header[148..156], ' ');
    header[156] = '0';
    @memcpy(header[257..263], "ustar\x00");
    @memcpy(header[263..265], "00");
    @memset(header[265..297], 0);
    @memset(header[297..329], 0);
    writeOctal(header[329..337], 0);
    writeOctal(header[337..345], 0);
    var checksum: u64 = 0;
    for (header) |byte| checksum += byte;
    var checksum_buffer: [8]u8 = undefined;
    const checksum_text = std.fmt.bufPrint(&checksum_buffer, "{o:0>6}", .{checksum}) catch "000000";
    @memcpy(header[148..154], checksum_text);
    header[154] = 0;
    header[155] = ' ';
    try out.appendSlice(&header);
    try out.appendSlice(data);
    const padding = (block_size - (data.len % block_size)) % block_size;
    try out.appendNTimes(0, padding);
}

pub fn finish(out: *std.ArrayList(u8)) !void {
    try out.appendNTimes(0, block_size * 2);
}

pub fn extract(
    allocator: std.mem.Allocator,
    archive: []const u8,
    target: []const u8,
) !?[]u8 {
    var stream = std.io.fixedBufferStream(archive);
    var name_buffer: [256]u8 = undefined;
    var link_buffer: [256]u8 = undefined;
    var iterator = std.tar.iterator(stream.reader(), .{
        .file_name_buffer = &name_buffer,
        .link_name_buffer = &link_buffer,
    });
    while (iterator.next() catch return util.fail("invalid tar archive", .{})) |file| {
        if (util.eql(file.name, target)) {
            var data = std.ArrayList(u8).init(allocator);
            file.writeAll(data.writer()) catch return util.fail("reading tar entry failed", .{});
            return data.items;
        }
    }
    return null;
}

test "round trips a tar entry" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const allocator = arena.allocator();
    var archive = std.ArrayList(u8).init(allocator);
    try appendFile(&archive, "once-state.json", "{\"ok\":true}", 0o644);
    try finish(&archive);
    const extracted = (try extract(allocator, archive.items, "once-state.json")).?;
    try std.testing.expectEqualStrings("{\"ok\":true}", extracted);
}

const std = @import("std");
const util = @import("../util.zig");
const model = @import("model.zig");

pub fn regenerate(allocator: std.mem.Allocator, keys: *model.Keys, secret_key_base: bool, vapid: bool) !void {
    if (secret_key_base) {
        var bytes: [32]u8 = undefined;
        std.crypto.random.bytes(&bytes);
        keys.secret_key_base = try util.hexLower(allocator, &bytes);
    }
    if (vapid) {
        const secret = std.crypto.ecc.P256.scalar.random(.big);
        const public = std.crypto.ecc.P256.basePoint.mul(secret, .big) catch return util.fail("generating VAPID key failed", .{});
        const public_sec1 = public.toUncompressedSec1();
        const public_buffer = try allocator.alloc(u8, std.base64.url_safe_no_pad.Encoder.calcSize(public_sec1.len));
        _ = std.base64.url_safe_no_pad.Encoder.encode(public_buffer, &public_sec1);
        keys.vapid_public_key = public_buffer;
        const private_buffer = try allocator.alloc(u8, std.base64.url_safe_no_pad.Encoder.calcSize(secret.len));
        _ = std.base64.url_safe_no_pad.Encoder.encode(private_buffer, &secret);
        keys.vapid_private_key = private_buffer;
    }
}

pub fn setVapid(allocator: std.mem.Allocator, keys: *model.Keys, private_key: []const u8) !void {
    var normalized = std.ArrayList(u8).init(allocator);
    for (util.trim(private_key)) |byte| {
        try normalized.append(switch (byte) {
            '+' => '-',
            '/' => '_',
            '=' => continue,
            else => byte,
        });
    }
    const decoded_len = std.base64.url_safe_no_pad.Decoder.calcSizeForSlice(normalized.items) catch {
        return util.fail("invalid VAPID private key", .{});
    };
    if (decoded_len != 32) return util.fail("invalid VAPID private key", .{});
    var secret: [32]u8 = undefined;
    std.base64.url_safe_no_pad.Decoder.decode(&secret, normalized.items) catch {
        return util.fail("invalid VAPID private key", .{});
    };
    const public = std.crypto.ecc.P256.basePoint.mul(secret, .big) catch {
        return util.fail("invalid VAPID private key", .{});
    };
    const public_sec1 = public.toUncompressedSec1();
    const private_buffer = try allocator.alloc(u8, std.base64.url_safe_no_pad.Encoder.calcSize(secret.len));
    _ = std.base64.url_safe_no_pad.Encoder.encode(private_buffer, &secret);
    keys.vapid_private_key = private_buffer;
    const public_buffer = try allocator.alloc(u8, std.base64.url_safe_no_pad.Encoder.calcSize(public_sec1.len));
    _ = std.base64.url_safe_no_pad.Encoder.encode(public_buffer, &public_sec1);
    keys.vapid_public_key = public_buffer;
}

test "generates stable once key encodings" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    var keys = model.Keys{};
    try regenerate(arena.allocator(), &keys, true, true);
    try std.testing.expectEqual(@as(usize, 64), keys.secret_key_base.len);
    try std.testing.expectEqual(@as(usize, 87), keys.vapid_public_key.len);
    try std.testing.expectEqual(@as(usize, 43), keys.vapid_private_key.len);
}

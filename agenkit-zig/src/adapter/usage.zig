//! Typed token usage for LLM adapter responses.
//!
//! Adapters record token counts in `Message.metadata["usage"]` as a
//! `std.json.Value` object, but key names differ between providers: the
//! prompt_tokens/completion_tokens convention (OpenAI, LiteLLM), the Anthropic
//! input_tokens/output_tokens convention (Anthropic, and Anthropic models on
//! Bedrock InvokeModel), and Gemini's camelCase usageMetadata
//! (promptTokenCount/candidatesTokenCount). `usageFromMessage` normalizes all
//! of them into one struct so cost-metering and budgeting layers consume a
//! single shape.
//!
//! Mirrors the Go reference (agenkit-go/agenkit/usage.go).

const std = @import("std");
const Allocator = std.mem.Allocator;
const Message = @import("../message.zig").Message;

/// Normalized, typed token usage.
///
/// Fields are 0 when the provider does not report them. The cache fields are
/// provider-dependent (e.g. Anthropic prompt caching, including via Bedrock) and
/// are 0 when caching is inactive. Anthropic and Bedrock report prompt_tokens
/// excluding cache tokens; OpenAI and Gemini include cached tokens in the
/// prompt count and report them only in nested or Gemini-specific fields,
/// which are not read, so those cached tokens are counted (and priced) as
/// ordinary prompt tokens.
pub const Usage = struct {
    prompt_tokens: i64 = 0,
    completion_tokens: i64 = 0,
    total_tokens: i64 = 0,
    /// Prompt tokens served from a provider cache (billed at a reduced rate).
    cache_read_tokens: i64 = 0,
    /// Prompt tokens written to a provider cache on this request.
    cache_creation_tokens: i64 = 0,
};

/// Key names accepted for each `Usage` field, in priority order.
const prompt_keys = [_][]const u8{ "prompt_tokens", "input_tokens", "promptTokenCount" };
const completion_keys = [_][]const u8{ "completion_tokens", "output_tokens", "candidatesTokenCount" };
const total_keys = [_][]const u8{ "total_tokens", "totalTokenCount" };
const cache_read_keys = [_][]const u8{ "cache_read_tokens", "cache_read_input_tokens" };
const cache_creation_keys = [_][]const u8{ "cache_creation_tokens", "cache_creation_input_tokens", "cache_write_tokens" };

/// Clamp a float to i64, truncating toward zero; 0 for NaN and infinities.
fn floatToI64(f: f64) i64 {
    if (!std.math.isFinite(f)) return 0;
    // 2^63 is exactly representable; anything at or beyond it saturates.
    const limit: f64 = 9223372036854775808.0;
    if (f >= limit) return std.math.maxInt(i64);
    if (f <= -limit) return std.math.minInt(i64);
    return @intFromFloat(f);
}

/// Coerce a json.Value number to i64; 0 for non-numbers.
///
/// Accepts every numeric representation `std.json` produces: `.integer`,
/// `.float` (a JSON round-trip through a remote agent, or `1e6`), and
/// `.number_string` (an integer too large for i64, or a float the parser kept
/// as text).
fn toI64(value: std.json.Value) i64 {
    return switch (value) {
        .integer => |n| n,
        .float => |f| floatToI64(f),
        .number_string => |s| std.fmt.parseInt(i64, s, 10) catch
            floatToI64(std.fmt.parseFloat(f64, s) catch 0),
        else => 0,
    };
}

/// Return the first present, non-zero numeric key in `obj`, or 0.
fn pick(obj: std.json.ObjectMap, keys: []const []const u8) i64 {
    for (keys) |key| {
        if (obj.get(key)) |value| {
            const n = toI64(value);
            if (n != 0) return n;
        }
    }
    return 0;
}

/// Extract normalized token usage from an adapter response message.
///
/// Reads the `metadata["usage"]` object, normalizing the naming conventions
/// (prompt_tokens/completion_tokens, Anthropic input_tokens/output_tokens, and
/// Gemini promptTokenCount/candidatesTokenCount/totalTokenCount) and the cache
/// keys (cache_read_tokens/cache_creation_tokens, plus the raw provider aliases
/// cache_read_input_tokens/cache_creation_input_tokens/cache_write_tokens).
/// Values may be any JSON number representation (see `toI64`).
///
/// Returns null when the message carries no usage metadata. When total_tokens is
/// absent it is derived as prompt + completion.
pub fn usageFromMessage(message: *const Message) ?Usage {
    const usage_value = message.getMetadata("usage") orelse return null;
    return usageFromValue(usage_value);
}

/// Like `usageFromMessage`, for a usage object that is not (yet) on a message.
pub fn usageFromValue(usage_value: std.json.Value) ?Usage {
    const obj = switch (usage_value) {
        .object => |o| o,
        else => return null,
    };

    var result = Usage{
        .prompt_tokens = pick(obj, &prompt_keys),
        .completion_tokens = pick(obj, &completion_keys),
        .total_tokens = pick(obj, &total_keys),
        .cache_read_tokens = pick(obj, &cache_read_keys),
        .cache_creation_tokens = pick(obj, &cache_creation_keys),
    };

    if (result.total_tokens == 0) {
        result.total_tokens = result.prompt_tokens +| result.completion_tokens;
    }

    return result;
}

/// Every key `usageFromValue` reads. `cloneUsageValue` copies only these.
const known_keys = prompt_keys ++ completion_keys ++ total_keys ++ cache_read_keys ++ cache_creation_keys;

/// Copy a provider's raw usage object into memory owned by `allocator`, ready
/// for `Message.setMetadata("usage", ...)`.
///
/// Adapters parse the HTTP body with `std.json.parseFromSlice` and free the
/// parse arena before returning, so storing the parsed usage object directly
/// leaves the message pointing at freed memory: reading it crashed, and
/// `Message.deinit` freed arena memory with the wrong allocator. The copy keeps
/// the provider's key names (static literals, which `Message.deinit` does not
/// free) for the numeric fields `usageFromValue` reads, so the stored shape is
/// what the provider reported. Other fields (nested details) are dropped.
///
/// Returns null when `raw` is not an object.
pub fn cloneUsageValue(allocator: Allocator, raw: std.json.Value) Allocator.Error!?std.json.Value {
    const src = switch (raw) {
        .object => |o| o,
        else => return null,
    };

    var out = std.json.ObjectMap.empty;
    errdefer out.deinit(allocator);
    for (known_keys) |key| {
        if (src.get(key)) |value| {
            switch (value) {
                .integer, .float => try out.put(allocator, key, value),
                .number_string => try out.put(allocator, key, .{ .integer = toI64(value) }),
                else => {},
            }
        }
    }
    return .{ .object = out };
}

const testing = std.testing;

/// Build a Message carrying a usage metadata object. Ownership of the object
/// transfers to the message, so the caller frees only via `msg.deinit()`.
fn msgWithUsage(allocator: std.mem.Allocator, pairs: []const struct { []const u8, std.json.Value }) !Message {
    var obj = std.json.ObjectMap.empty;
    for (pairs) |pair| {
        try obj.put(allocator, pair[0], pair[1]);
    }
    var msg = try Message.withText(allocator, .assistant, "hi");
    try msg.setMetadata("usage", .{ .object = obj });
    return msg;
}

test "null when no usage" {
    const allocator = testing.allocator;
    var msg = try Message.withText(allocator, .assistant, "hi");
    defer msg.deinit();
    try testing.expect(usageFromMessage(&msg) == null);
}

test "prompt/completion convention" {
    const allocator = testing.allocator;
    var msg = try msgWithUsage(allocator, &.{
        .{ "prompt_tokens", .{ .integer = 10 } },
        .{ "completion_tokens", .{ .integer = 5 } },
        .{ "total_tokens", .{ .integer = 15 } },
    });
    defer msg.deinit();

    const result = usageFromMessage(&msg).?;
    try testing.expectEqual(@as(i64, 10), result.prompt_tokens);
    try testing.expectEqual(@as(i64, 5), result.completion_tokens);
    try testing.expectEqual(@as(i64, 15), result.total_tokens);
}

test "anthropic convention derives total" {
    const allocator = testing.allocator;
    var msg = try msgWithUsage(allocator, &.{
        .{ "input_tokens", .{ .integer = 30 } },
        .{ "output_tokens", .{ .integer = 7 } },
    });
    defer msg.deinit();

    const result = usageFromMessage(&msg).?;
    try testing.expectEqual(@as(i64, 30), result.prompt_tokens);
    try testing.expectEqual(@as(i64, 7), result.completion_tokens);
    try testing.expectEqual(@as(i64, 37), result.total_tokens);
}

test "cache tokens normalized keys" {
    const allocator = testing.allocator;
    var msg = try msgWithUsage(allocator, &.{
        .{ "prompt_tokens", .{ .integer = 1000 } },
        .{ "completion_tokens", .{ .integer = 50 } },
        .{ "cache_read_tokens", .{ .integer = 900 } },
        .{ "cache_creation_tokens", .{ .integer = 100 } },
    });
    defer msg.deinit();

    const result = usageFromMessage(&msg).?;
    try testing.expectEqual(@as(i64, 900), result.cache_read_tokens);
    try testing.expectEqual(@as(i64, 100), result.cache_creation_tokens);
}

test "cache tokens raw provider aliases" {
    const allocator = testing.allocator;
    var msg = try msgWithUsage(allocator, &.{
        .{ "cache_read_input_tokens", .{ .integer = 15 } },
        .{ "cache_creation_input_tokens", .{ .integer = 5 } },
    });
    defer msg.deinit();

    const result = usageFromMessage(&msg).?;
    try testing.expectEqual(@as(i64, 15), result.cache_read_tokens);
    try testing.expectEqual(@as(i64, 5), result.cache_creation_tokens);
}

test "ignores non-numeric" {
    const allocator = testing.allocator;
    var msg = try msgWithUsage(allocator, &.{
        .{ "prompt_tokens", .{ .string = "x" } },
        .{ "completion_tokens", .{ .integer = 5 } },
    });
    defer msg.deinit();

    const result = usageFromMessage(&msg).?;
    try testing.expectEqual(@as(i64, 0), result.prompt_tokens);
    try testing.expectEqual(@as(i64, 5), result.completion_tokens);
}

test "gemini usageMetadata keys" {
    // gemini.zig stores the response's usageMetadata object under "usage".
    const allocator = testing.allocator;
    var msg = try msgWithUsage(allocator, &.{
        .{ "promptTokenCount", .{ .integer = 1_000_000 } },
        .{ "candidatesTokenCount", .{ .integer = 250 } },
        .{ "totalTokenCount", .{ .integer = 1_000_250 } },
    });
    defer msg.deinit();

    const result = usageFromMessage(&msg).?;
    try testing.expectEqual(@as(i64, 1_000_000), result.prompt_tokens);
    try testing.expectEqual(@as(i64, 250), result.completion_tokens);
    try testing.expectEqual(@as(i64, 1_000_250), result.total_tokens);
}

test "float and number_string values" {
    // A remote agent's JSON round-trip can yield floats (1e6), and std.json keeps
    // integers beyond i64 as number_string.
    const allocator = testing.allocator;
    var msg = try msgWithUsage(allocator, &.{
        .{ "prompt_tokens", .{ .float = 1e6 } },
        .{ "completion_tokens", .{ .number_string = "2000000" } },
        .{ "cache_read_tokens", .{ .number_string = "1.5e3" } },
        .{ "cache_creation_tokens", .{ .float = std.math.nan(f64) } },
        .{ "total_tokens", .{ .number_string = "99999999999999999999" } },
    });
    defer msg.deinit();

    const result = usageFromMessage(&msg).?;
    try testing.expectEqual(@as(i64, 1_000_000), result.prompt_tokens);
    try testing.expectEqual(@as(i64, 2_000_000), result.completion_tokens);
    try testing.expectEqual(@as(i64, 1500), result.cache_read_tokens);
    try testing.expectEqual(@as(i64, 0), result.cache_creation_tokens);
    try testing.expectEqual(@as(i64, std.math.maxInt(i64)), result.total_tokens);
}

test "cloneUsageValue survives the parse arena and frees with Message.deinit" {
    // The adapters' parseResponse shape: parse, copy usage onto the message,
    // free the parse. testing.allocator fails the test on a leak or bad free.
    const allocator = testing.allocator;
    const body =
        \\{"usage":{"input_tokens":1000000,"output_tokens":20,
        \\"cache_read_input_tokens":300,"cache_creation_input_tokens":40,
        \\"server_tool_use":{"web_search_requests":1},"service_tier":"standard"}}
    ;
    var msg = try Message.withText(allocator, .assistant, "hi");
    defer msg.deinit();
    {
        const parsed = try std.json.parseFromSlice(std.json.Value, allocator, body, .{});
        defer parsed.deinit();
        const owned = (try cloneUsageValue(allocator, parsed.value.object.get("usage").?)).?;
        try msg.setMetadata("usage", owned);
    }

    const stored = msg.getMetadata("usage").?.object;
    try testing.expectEqual(@as(usize, 4), stored.count());
    try testing.expectEqual(@as(i64, 1_000_000), stored.get("input_tokens").?.integer);

    const result = usageFromMessage(&msg).?;
    try testing.expectEqual(@as(i64, 1_000_000), result.prompt_tokens);
    try testing.expectEqual(@as(i64, 20), result.completion_tokens);
    try testing.expectEqual(@as(i64, 300), result.cache_read_tokens);
    try testing.expectEqual(@as(i64, 40), result.cache_creation_tokens);

    try testing.expect((try cloneUsageValue(allocator, .{ .integer = 1 })) == null);
}

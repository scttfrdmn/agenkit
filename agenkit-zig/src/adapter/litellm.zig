/// LiteLLM adapter (Universal LLM proxy)
///
/// This adapter wraps LiteLLM's OpenAI-compatible API to provide access to
/// 100+ LLM providers (OpenAI, Anthropic, Cohere, Azure, etc.) through a
/// unified interface.
///
/// LiteLLM can be:
/// - Self-hosted proxy: https://github.com/BerriAI/litellm
/// - Cloud service: https://litellm.ai/
///
/// Example:
/// ```zig
/// var llm_impl = try LiteLLMLLM.init(
///     allocator,
///     api_key,
///     "gpt-4o", // Or any LiteLLM route: claude-sonnet-5-5, ollama/llama2, etc.
///     "http://localhost:4000" // Your LiteLLM proxy URL
/// );
/// defer llm_impl.deinit();
/// const llm = llm_impl.asLLM();
///
/// const messages = [_]*Message{ /* ... */ };
/// var options = CallOptions.init(allocator);
/// defer options.deinit();
///
/// const response = try llm.complete(allocator, &messages, &options);
/// defer response.deinit();
/// ```
const std = @import("std");
const ioc = @import("../io_compat.zig");
const agkenv = @import("../env_compat.zig");
const llm = @import("llm.zig");
const usage_mod = @import("usage.zig");
const Message = @import("../message.zig").Message;
const Role = @import("../message.zig").Role;
/// LiteLLM streaming iterator
const LiteLLMStream = struct {
    allocator: Allocator,
    self: *LiteLLMLLM,
    chunks: std.ArrayList([]const u8),
    current_index: usize,
    fn makeStreamRequest(self: *LiteLLMStream, body: []const u8) !void {
        var client = std.http.Client{ .allocator = self.allocator, .io = ioc.io() };
        defer client.deinit();
        const uri_str = try std.fmt.allocPrint(self.allocator, "{s}/chat/completions", .{self.self.base_url});
        defer self.allocator.free(uri_str);
        var headers = std.ArrayList(std.http.Header).empty;
        defer headers.deinit(self.allocator);
        try headers.append(self.allocator, .{ .name = "Content-Type", .value = "application/json" });

        if (self.self.api_key.len > 0) {
            const auth_value = try std.fmt.allocPrint(self.allocator, "Bearer {s}", .{self.self.api_key});
            defer self.allocator.free(auth_value);
            try headers.append(self.allocator, .{ .name = "Authorization", .value = auth_value });
        }

        var response_buffer: std.Io.Writer.Allocating = .init(self.allocator);
        defer response_buffer.deinit();

        const result = try client.fetch(.{
            .location = .{ .url = uri_str },
            .method = .POST,
            .payload = body,
            .extra_headers = headers.items,
            .response_writer = &response_buffer.writer,
        });

        if (result.status != .ok) return error.ServerError;

        const data = try response_buffer.toOwnedSlice();
        defer self.allocator.free(data);
        try self.parseSSEStream(data);
    }
    fn parseSSEStream(self: *LiteLLMStream, data: []const u8) !void {
        var lines = std.mem.splitSequence(u8, data, "\n");
        while (lines.next()) |line| {
            if (line.len == 0 or !std.mem.startsWith(u8, line, "data: ")) continue;
            const json_str = line[6..];
            if (std.mem.eql(u8, json_str, "[DONE]")) continue;
            const parsed = std.json.parseFromSlice(std.json.Value, self.allocator, json_str, .{}) catch continue;
            defer parsed.deinit();
            if (parsed.value.object.get("choices")) |choices| {
                if (choices.array.items.len > 0) {
                    const choice = choices.array.items[0].object;
                    if (choice.get("delta")) |delta| {
                        if (delta.object.get("content")) |content| {
                            const chunk = try self.allocator.dupe(u8, content.string);
                            try self.chunks.append(self.allocator, chunk);
                        }
                    }
                }
            }
        }
    }
    fn deinit(self: *LiteLLMStream) void {
        for (self.chunks.items) |chunk| self.allocator.free(chunk);
        self.chunks.deinit(self.allocator);
        self.allocator.destroy(self);
    }
};
fn litellmStreamNext(ptr: *anyopaque, allocator: Allocator) !?*Message {
    const self: *LiteLLMStream = @ptrCast(@alignCast(ptr));
    if (self.current_index >= self.chunks.items.len) return null;
    const text = self.chunks.items[self.current_index];
    self.current_index += 1;
    const msg = try allocator.create(Message);
    msg.* = try Message.withText(allocator, .assistant, text);
    try msg.setMetadata("streaming", std.json.Value{ .bool = true });
    try msg.setMetadata(llm.metadata_key_gen_ai_system, .{ .string = self.self.genAiSystem() });
    return msg;
}
fn litellmStreamDeinit(ptr: *anyopaque) void {
    const self: *LiteLLMStream = @ptrCast(@alignCast(ptr));
    self.deinit();
}

const Allocator = std.mem.Allocator;

/// LiteLLM adapter
pub const LiteLLMLLM = struct {
    allocator: Allocator,
    api_key: []const u8,
    model_name: []const u8,
    base_url: []const u8,

    /// The model used when `init` is given an empty model name (#1149).
    /// gpt-3.5-turbo, the former default, was shut down on 2026-10-23. This
    /// matches `OpenAILLM.default_model`, which moves to gpt-6-luna in
    /// v0.92.8. Ollama routes ("ollama/llama2", "ollama_chat/...") are free
    /// under the budget limiter (#1148).
    pub const default_model = "gpt-4o";

    /// The `gen_ai_system` of a model ID that names no "<provider>/" route.
    pub const default_gen_ai_system = "litellm";

    /// The provider system LiteLLM routes this adapter's model to, stamped as
    /// `gen_ai_system` on every response: the "<provider>/" prefix of the
    /// model ID ("ollama" for "ollama/llama2", "bedrock" for
    /// "bedrock/anthropic.claude-v2"), or `default_gen_ai_system` for a bare
    /// model name, as in the Python and Go adapters. LiteLLM is only the
    /// proxy. The budget limiter prices an Ollama route at $0 (#1148) from
    /// this key, whatever model the proxy reports back.
    ///
    /// Borrowed from the adapter's model name: valid until `deinit`.
    pub fn genAiSystem(self: *const LiteLLMLLM) []const u8 {
        if (std.mem.indexOfScalar(u8, self.model_name, '/')) |i| {
            if (i > 0) return self.model_name[0..i];
        }
        return default_gen_ai_system;
    }

    /// Initialize LiteLLM adapter
    ///
    /// Parameters:
    ///   - allocator: Memory allocator
    ///   - api_key: LiteLLM API key (or use LITELLM_API_KEY env var)
    ///   - model: Model identifier (any LiteLLM-supported model); empty
    ///     selects `default_model`
    ///   - base_url: LiteLLM proxy URL (default: "http://localhost:4000")
    ///
    /// Returns:
    ///   Initialized LiteLLMLLM instance
    pub fn init(
        allocator: Allocator,
        api_key: []const u8,
        model_str: []const u8,
        url: []const u8,
    ) !*LiteLLMLLM {
        const self = try allocator.create(LiteLLMLLM);
        errdefer allocator.destroy(self);

        const key = if (api_key.len > 0)
            try allocator.dupe(u8, api_key)
        else blk: {
            // Try LITELLM_API_KEY, fallback to empty (for local deployments)
            const env_key = agkenv.getEnvVarOwned(allocator, "LITELLM_API_KEY") catch {
                break :blk try allocator.dupe(u8, "");
            };
            break :blk env_key;
        };

        const model_copy = if (model_str.len > 0)
            try allocator.dupe(u8, model_str)
        else
            try allocator.dupe(u8, default_model);

        const url_copy = if (url.len > 0)
            try allocator.dupe(u8, url)
        else
            try allocator.dupe(u8, "http://localhost:4000");

        self.* = LiteLLMLLM{
            .allocator = allocator,
            .api_key = key,
            .model_name = model_copy,
            .base_url = url_copy,
        };

        return self;
    }

    /// Convert to LLM interface
    pub fn asLLM(self: *LiteLLMLLM) llm.LLM {
        return llm.LLM{
            .ptr = self,
            .vtable = &.{
                .complete = complete,
                .stream = stream,
                .model = model,
                .deinit = deinitVTable,
            },
        };
    }

    /// Public deinit for direct use
    pub fn deinit(self: *LiteLLMLLM) void {
        self.allocator.free(self.api_key);
        self.allocator.free(self.model_name);
        self.allocator.free(self.base_url);
        self.allocator.destroy(self);
    }

    /// Complete implementation
    fn complete(
        ptr: *anyopaque,
        allocator: Allocator,
        messages: []const *Message,
        options: *const llm.CallOptions,
    ) !*Message {
        const self: *LiteLLMLLM = @ptrCast(@alignCast(ptr));

        const request_body = try self.buildRequestBody(allocator, messages, options);
        defer allocator.free(request_body);

        const response_body = try self.makeRequest(allocator, request_body);
        defer allocator.free(response_body);

        return try self.parseResponse(allocator, response_body);
    }

    /// Stream implementation
    fn stream(
        ptr: *anyopaque,
        allocator: Allocator,
        messages: []const *Message,
        options: *const llm.CallOptions,
    ) !llm.StreamIterator {
        const self: *LiteLLMLLM = @ptrCast(@alignCast(ptr));
        const request_body = try self.buildRequestBodyInternal(allocator, messages, options, true);
        defer allocator.free(request_body);

        const stream_impl = try allocator.create(LiteLLMStream);
        errdefer allocator.destroy(stream_impl);
        stream_impl.* = LiteLLMStream{
            .allocator = allocator,
            .self = self,
            .chunks = std.ArrayList([]const u8).empty,
            .current_index = 0,
        };

        try stream_impl.makeStreamRequest(request_body);

        return llm.StreamIterator{
            .ptr = stream_impl,
            .vtable = &.{
                .next = litellmStreamNext,
                .deinit = litellmStreamDeinit,
            },
        };
    }

    /// Model implementation
    fn model(ptr: *anyopaque) []const u8 {
        const self: *LiteLLMLLM = @ptrCast(@alignCast(ptr));
        return self.model_name;
    }

    /// Deinit implementation for VTable
    fn deinitVTable(ptr: *anyopaque) void {
        const self: *LiteLLMLLM = @ptrCast(@alignCast(ptr));
        self.deinit();
    }

    /// Build LiteLLM API request body (OpenAI-compatible)
    fn buildRequestBody(
        self: *LiteLLMLLM,
        allocator: Allocator,
        messages: []const *Message,
        options: *const llm.CallOptions,
    ) ![]const u8 {
        return self.buildRequestBodyInternal(allocator, messages, options, false);
    }

    /// Build LiteLLM API request body with streaming option
    fn buildRequestBodyInternal(
        self: *LiteLLMLLM,
        allocator: Allocator,
        messages: []const *Message,
        options: *const llm.CallOptions,
        is_stream: bool,
    ) ![]const u8 {
        var json = std.ArrayList(u8).empty;
        defer json.deinit(allocator);

        try json.appendSlice(allocator, "{\"model\":\"");
        try json.appendSlice(allocator, self.model_name);
        try json.appendSlice(allocator, "\",\"messages\":[");

        // Messages array (OpenAI format)
        for (messages, 0..) |msg, i| {
            if (i > 0) try json.append(allocator, ',');

            try json.appendSlice(allocator, "{\"role\":\"");
            try json.appendSlice(allocator, msg.role.toString());
            try json.appendSlice(allocator, "\",\"content\":\"");

            const content = switch (msg.content) {
                .text => |t| t,
                .structured => "",
            };

            // Escape special characters
            for (content) |c| {
                if (c == '"') {
                    try json.appendSlice(allocator, "\\\"");
                } else if (c == '\\') {
                    try json.appendSlice(allocator, "\\\\");
                } else if (c == '\n') {
                    try json.appendSlice(allocator, "\\n");
                } else if (c == '\r') {
                    try json.appendSlice(allocator, "\\r");
                } else if (c == '\t') {
                    try json.appendSlice(allocator, "\\t");
                } else {
                    try json.append(allocator, c);
                }
            }

            try json.appendSlice(allocator, "\"}");
        }

        try json.append(allocator, ']');

        // Optional parameters
        if (options.temperature) |temp| {
            const temp_str = try std.fmt.allocPrint(allocator, ",\"temperature\":{d}", .{temp});
            defer allocator.free(temp_str);
            try json.appendSlice(allocator, temp_str);
        }

        if (options.max_tokens) |max_tok| {
            const max_str = try std.fmt.allocPrint(allocator, ",\"max_tokens\":{d}", .{max_tok});
            defer allocator.free(max_str);
            try json.appendSlice(allocator, max_str);
        }

        if (options.top_p) |top_p_val| {
            const top_p_str = try std.fmt.allocPrint(allocator, ",\"top_p\":{d}", .{top_p_val});
            defer allocator.free(top_p_str);
            try json.appendSlice(allocator, top_p_str);
        }

        if (is_stream) {
            try json.appendSlice(allocator, ",\"stream\":true");
        }

        try json.append(allocator, '}');

        return try json.toOwnedSlice(allocator);
    }

    /// Make HTTP request to LiteLLM API
    fn makeRequest(self: *LiteLLMLLM, allocator: Allocator, body: []const u8) ![]const u8 {
        var client = std.http.Client{ .allocator = allocator, .io = ioc.io() };
        defer client.deinit();

        const uri_str = try std.fmt.allocPrint(
            allocator,
            "{s}/chat/completions",
            .{self.base_url},
        );
        defer allocator.free(uri_str);

        // Build headers (Authorization if API key provided)
        var headers_buf: [3]std.http.Header = undefined;
        var headers_count: usize = 1;
        headers_buf[0] = .{ .name = "Content-Type", .value = "application/json" };

        if (self.api_key.len > 0) {
            const auth_header = try std.fmt.allocPrint(allocator, "Bearer {s}", .{self.api_key});
            defer allocator.free(auth_header);

            const auth_header_owned = try allocator.dupe(u8, auth_header);
            defer allocator.free(auth_header_owned);

            headers_buf[1] = .{ .name = "Authorization", .value = auth_header_owned };
            headers_count = 2;
        }

        const headers = headers_buf[0..headers_count];

        var response_body: std.Io.Writer.Allocating = .init(allocator);
        defer response_body.deinit();

        const result = try client.fetch(.{
            .location = .{ .url = uri_str },
            .method = .POST,
            .payload = body,
            .extra_headers = headers,
            .response_writer = &response_body.writer,
        });

        if (result.status != .ok) {
            return error.ServerError;
        }

        return try response_body.toOwnedSlice();
    }

    /// Parse LiteLLM API response (OpenAI-compatible)
    fn parseResponse(self: *LiteLLMLLM, allocator: Allocator, response_body: []const u8) !*Message {
        const parsed = try std.json.parseFromSlice(
            std.json.Value,
            allocator,
            response_body,
            .{},
        );
        defer parsed.deinit();

        const root = parsed.value.object;

        // Extract content from choices[0].message.content
        const choices = root.get("choices") orelse return error.InvalidResponse;
        if (choices.array.items.len == 0) return error.InvalidResponse;

        const first_choice = choices.array.items[0].object;
        const message = first_choice.get("message") orelse return error.InvalidResponse;
        const content = message.object.get("content") orelse return error.InvalidResponse;

        // Create response message
        const msg = try allocator.create(Message);
        msg.* = try Message.withText(allocator, .assistant, content.string);

        // Add metadata
        if (first_choice.get("finish_reason")) |finish_reason| {
            try msg.setMetadata("finish_reason", finish_reason);
        }

        // `parsed` is freed on return, so anything kept must be owned: usage
        // is copied, and model is this adapter's (borrowed) model ID. Storing
        // the parsed values left both pointing at freed memory (#1131).
        if (root.get("usage")) |usage| {
            if (try usage_mod.cloneUsageValue(allocator, usage)) |owned| {
                try msg.setMetadata("usage", owned);
            }
        }

        try msg.setMetadata("model", .{ .string = self.model_name });
        // Borrowed from model_name too, so it also outlives `parsed`.
        try msg.setMetadata(llm.metadata_key_gen_ai_system, .{ .string = self.genAiSystem() });

        return msg;
    }
};

// Tests
test "LiteLLMLLM parseResponse keeps usage and model readable" {
    // Before #1131 these pointed into the freed parse arena.
    const allocator = std.testing.allocator;

    var llm_impl = try LiteLLMLLM.init(allocator, "test-api-key", "gpt-3.5-turbo", "http://localhost:4000");
    defer llm_impl.deinit();

    const body = try allocator.dupe(u8,
        \\{"id":"chatcmpl-1","model":"gpt-3.5-turbo",
        \\"choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],
        \\"usage":{"prompt_tokens":1000000,"completion_tokens":20,"total_tokens":1000020}}
    );
    const msg = try llm_impl.parseResponse(allocator, body);
    allocator.free(body);
    defer {
        msg.deinit();
        allocator.destroy(msg);
    }

    const usage = usage_mod.usageFromMessage(msg).?;
    try std.testing.expectEqual(@as(i64, 1_000_000), usage.prompt_tokens);
    try std.testing.expectEqual(@as(i64, 20), usage.completion_tokens);
    try std.testing.expectEqualStrings("gpt-3.5-turbo", msg.getMetadata("model").?.string);
}

test "LiteLLMLLM genAiSystem is the route's provider prefix" {
    const allocator = std.testing.allocator;
    const cases = [_]struct { []const u8, []const u8 }{
        .{ "ollama/llama2", "ollama" },
        .{ "ollama_chat/llama3.3", "ollama_chat" },
        .{ "bedrock/anthropic.claude-v2", "bedrock" },
        .{ "gpt-6-luna", "litellm" },
        .{ "/odd", "litellm" },
        .{ "", "litellm" }, // the default model, gpt-4o
    };
    for (cases) |case| {
        var llm_impl = try LiteLLMLLM.init(allocator, "k", case[0], "");
        defer llm_impl.deinit();
        try std.testing.expectEqualStrings(case[1], llm_impl.genAiSystem());
    }
}

test "LiteLLMLLM stamps gen_ai_system on complete and streamed responses" {
    // The budget limiter reads this key (#1148), so an Ollama route is free
    // whatever model the proxy reports. The value is a slice of the adapter's
    // model name, so it stays valid after the response JSON is freed.
    const allocator = std.testing.allocator;

    var llm_impl = try LiteLLMLLM.init(allocator, "k", "ollama/llama2", "");
    defer llm_impl.deinit();

    const body = try allocator.dupe(u8,
        \\{"id":"chatcmpl-1","model":"llama2",
        \\"choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}
    );
    const msg = try llm_impl.parseResponse(allocator, body);
    allocator.free(body);
    defer {
        msg.deinit();
        allocator.destroy(msg);
    }
    const system = msg.getMetadata(llm.metadata_key_gen_ai_system) orelse return error.TestMissingGenAISystem;
    try std.testing.expectEqualStrings("ollama", system.string);

    const stream_impl = try allocator.create(LiteLLMStream);
    stream_impl.* = .{ .allocator = allocator, .self = llm_impl, .chunks = .empty, .current_index = 0 };
    defer stream_impl.deinit();
    try stream_impl.chunks.append(allocator, try allocator.dupe(u8, "chunk"));

    const chunk = (try litellmStreamNext(stream_impl, allocator)).?;
    defer {
        chunk.deinit();
        allocator.destroy(chunk);
    }
    const chunk_system = chunk.getMetadata(llm.metadata_key_gen_ai_system) orelse return error.TestMissingGenAISystem;
    try std.testing.expectEqualStrings("ollama", chunk_system.string);
}

test "LiteLLMLLM initialization" {
    const allocator = std.testing.allocator;

    var llm_impl = try LiteLLMLLM.init(allocator, "test-api-key", "gpt-4", "http://localhost:4000");
    defer llm_impl.deinit();

    const llm_interface = llm_impl.asLLM();
    try std.testing.expectEqualStrings("gpt-4", llm_interface.model());
}

test "LiteLLMLLM buildRequestBody" {
    const allocator = std.testing.allocator;

    var llm_impl = try LiteLLMLLM.init(allocator, "test-key", "claude-3-opus", "http://localhost:4000");
    defer llm_impl.deinit();

    var msg1 = try Message.withText(allocator, .user, "Hello");
    defer msg1.deinit();

    const messages = [_]*Message{&msg1};

    var options = llm.CallOptions.init(allocator);
    defer options.deinit();
    options.temperature = 0.7;
    options.max_tokens = 500;

    const body = try llm_impl.buildRequestBody(allocator, &messages, &options);
    defer allocator.free(body);

    // Verify JSON structure
    try std.testing.expect(std.mem.indexOf(u8, body, "\"model\":\"claude-3-opus\"") != null);
    try std.testing.expect(std.mem.indexOf(u8, body, "\"temperature\":0.7") != null);
    try std.testing.expect(std.mem.indexOf(u8, body, "\"max_tokens\":500") != null);
    try std.testing.expect(std.mem.indexOf(u8, body, "\"role\":\"user\"") != null);
}

test "LiteLLMLLM initialization without API key" {
    const allocator = std.testing.allocator;

    // Should work - LiteLLM can run without auth in local mode
    var llm_impl = try LiteLLMLLM.init(allocator, "", "mistral-7b", "http://localhost:4000");
    defer llm_impl.deinit();

    try std.testing.expectEqualStrings("", llm_impl.api_key);
    try std.testing.expectEqualStrings("mistral-7b", llm_impl.model_name);
}

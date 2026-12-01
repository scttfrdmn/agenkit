/// Budget tracking models and pricing data.
///
/// Provides cost records and model pricing for LLM usage.
///
/// Components:
///   - ModelRates: Per-model prices, including prompt-cache and long-context tiers
///   - ModelPricing: Pricing table for the major LLM models
///   - normalizeModelId: Reduce a Bedrock/Vertex/dated model ID to its pricing key
///   - Cost: Single cost record with token counts and costs
///
/// Example:
///   var pricing = try ModelPricing.init(allocator);
///   defer pricing.deinit();
///   const cost = try pricing.calculate("claude-sonnet-5", 10000, .input);
///   std.debug.print("Cost: ${d:.4}\n", .{cost}); // Cost: $0.0200
const std = @import("std");
const agksync = @import("../../sync_compat.zig");
const agktime = @import("../../time_compat.zig");
const Usage = @import("../../adapter/usage.zig").Usage;
const Allocator = std.mem.Allocator;

const log = std.log.scoped(.budget);

/// Direction for cost calculation (input or output tokens).
pub const Direction = enum {
    input,
    output,
    thinking, // Extended thinking tokens (o3, Claude 4)

    pub fn toString(self: Direction) []const u8 {
        return switch (self) {
            .input => "input",
            .output => "output",
            .thinking => "thinking",
        };
    }
};

/// How to price a response from a model with no known price.
///
/// Used by `BudgetLimiterDecorator`; recorded on `Cost.unknown_model_policy`
/// when a cost was priced under it.
pub const UnknownModelPolicy = enum {
    /// Record the usage at the highest known rates (`ModelPricing.maxRates`),
    /// then fail the call with `error.UnknownModel`. Default under a hard cap.
    err,
    /// Record the usage at the "default" rates and log a warning. The only
    /// behaviour before #1131.
    default_price,
    /// Record the usage at the highest known rates and log a warning.
    max_known_price,

    /// The cross-language name: "error", "default_price" or "max_known_price".
    pub fn toString(self: UnknownModelPolicy) []const u8 {
        return switch (self) {
            .err => "error",
            .default_price => "default_price",
            .max_known_price => "max_known_price",
        };
    }

    /// Parse the cross-language name. Returns error.InvalidUnknownModelPolicy
    /// for anything else.
    pub fn fromString(name: []const u8) error{InvalidUnknownModelPolicy}!UnknownModelPolicy {
        if (std.mem.eql(u8, name, "error")) return .err;
        if (std.mem.eql(u8, name, "default_price")) return .default_price;
        if (std.mem.eql(u8, name, "max_known_price")) return .max_known_price;
        return error.InvalidUnknownModelPolicy;
    }
};

/// One tier of prices, in dollars per 1 million tokens. Zero cache rates are
/// derived from `input` as in `ModelRates`.
pub const TierRates = struct {
    input: f64 = 0.0,
    output: f64 = 0.0,
    cache_write: f64 = 0.0,
    cache_read: f64 = 0.0,
};

/// A long-context price tier: `rates` replace every rate of a request whose
/// prompt (input + cache read + cache write tokens) exceeds `threshold`.
pub const LongContext = struct {
    threshold: u64,
    rates: TierRates,
};

/// The price of one model, in dollars per 1 million tokens.
///
/// `cache_read` and `cache_write` price prompt-cache hits and 5-minute cache
/// writes (Anthropic, including Anthropic models on Bedrock). Zero means
/// "derive from input" with the standard multipliers: 0.1x for reads, 1.25x
/// for writes. One-hour cache writes cost more (2x) and cannot be told apart in
/// reported usage, so they are priced as 5-minute writes.
///
/// `thinking` prices thinking tokens passed separately to `Cost.init` /
/// `CostTracker.recordCost`. Zero means "bill as output", which is how
/// Anthropic bills extended thinking. Usage read from a response already counts
/// thinking in its output tokens.
///
/// `long_context`, when set, replaces all rates above a prompt-size threshold.
/// Claude Haiku 5.5 is priced this way above 100,000 prompt tokens.
pub const ModelRates = struct {
    input: f64 = 0.0,
    output: f64 = 0.0,
    cache_write: f64 = 0.0,
    cache_read: f64 = 0.0,
    thinking: f64 = 0.0,
    long_context: ?LongContext = null,

    /// Input, output and thinking rates (the former `PricingData.init`).
    pub fn init(input: f64, output: f64, thinking: f64) ModelRates {
        return .{ .input = input, .output = output, .thinking = thinking };
    }

    /// Rates for a Claude model with an explicit cache price list.
    pub fn claude(input: f64, output: f64, cache_write: f64, cache_read: f64) ModelRates {
        return .{ .input = input, .output = output, .cache_write = cache_write, .cache_read = cache_read };
    }

    /// These rates with the derived cache and thinking rates filled in.
    pub fn effective(self: ModelRates) ModelRates {
        var r = self;
        if (r.cache_read == 0.0) r.cache_read = r.input * 0.1;
        if (r.cache_write == 0.0) r.cache_write = r.input * 1.25;
        if (r.thinking == 0.0) r.thinking = r.output;
        return r;
    }

    /// Price one request's usage. Prompt tokens are taken to exclude cache
    /// tokens, as Anthropic and Bedrock report them.
    pub fn cost(self: ModelRates, usage: Usage) UsageCost {
        const prompt_tokens = nonNegative(usage.prompt_tokens);
        const cache_read_tokens = nonNegative(usage.cache_read_tokens);
        const cache_write_tokens = nonNegative(usage.cache_creation_tokens);
        const prompt = prompt_tokens +| cache_read_tokens +| cache_write_tokens;

        var r = self;
        if (self.long_context) |lc| {
            if (lc.threshold > 0 and prompt > lc.threshold) {
                r = .{
                    .input = lc.rates.input,
                    .output = lc.rates.output,
                    .cache_write = lc.rates.cache_write,
                    .cache_read = lc.rates.cache_read,
                };
            }
        }
        r = r.effective();

        return .{
            .input = perMillion(prompt_tokens, r.input),
            .output = perMillion(nonNegative(usage.completion_tokens), r.output),
            .cache_read = perMillion(cache_read_tokens, r.cache_read),
            .cache_write = perMillion(cache_write_tokens, r.cache_write),
        };
    }
};

/// Former name of `ModelRates`, kept for source compatibility.
pub const PricingData = ModelRates;

/// The per-category cost of one request, in dollars.
pub const UsageCost = struct {
    input: f64 = 0.0,
    output: f64 = 0.0,
    cache_read: f64 = 0.0,
    cache_write: f64 = 0.0,

    pub fn total(self: UsageCost) f64 {
        return self.input + self.output + self.cache_read + self.cache_write;
    }
};

fn nonNegative(n: i64) u64 {
    return if (n > 0) @intCast(n) else 0;
}

fn perMillion(tokens: u64, rate: f64) f64 {
    return @as(f64, @floatFromInt(tokens)) / 1_000_000.0 * rate;
}

/// Reduce a provider-specific model ID to the base model name used as a
/// pricing key. Strips, in order: an ARN prefix (keeping the part after the
/// last "/"), a Vertex "@version" suffix, anything up to and including a
/// Bedrock "anthropic." provider prefix (which also removes geo prefixes such
/// as "us.", "eu.", "apac." and "global."), a Bedrock version suffix such as
/// "-v1:0", a trailing 8-digit snapshot date, and a trailing OpenAI-style
/// "-YYYY-MM-DD" snapshot date (OpenAI-compatible APIs report the dated model
/// they served, e.g. "gpt-4o-2024-08-06").
///
/// Returns a slice of `id`; nothing is allocated.
///
/// Examples:
///   us.anthropic.claude-sonnet-5               -> claude-sonnet-5
///   anthropic.claude-sonnet-4-5-20250929-v1:0  -> claude-sonnet-4-5
///   claude-opus-4-5@20251101                   -> claude-opus-4-5
///   arn:aws:bedrock:us-east-1:1:inference-profile/global.anthropic.claude-opus-5-5
///                                              -> claude-opus-5-5
///   gpt-4o-2024-08-06                          -> gpt-4o
pub fn normalizeModelId(model_id: []const u8) []const u8 {
    var id = std.mem.trim(u8, model_id, " \t\r\n\x0b\x0c");
    if (std.mem.startsWith(u8, id, "arn:")) {
        if (std.mem.lastIndexOfScalar(u8, id, '/')) |i| id = id[i + 1 ..];
    }
    if (std.mem.indexOfScalar(u8, id, '@')) |i| id = id[0..i];
    const provider = "anthropic.";
    if (std.mem.indexOf(u8, id, provider)) |i| id = id[i + provider.len ..];
    id = stripVersionSuffix(id);
    id = stripDateSuffix(id);
    id = stripIsoDateSuffix(id);
    return id;
}

/// Number of trailing ASCII digits in `s`.
fn trailingDigits(s: []const u8) usize {
    var n: usize = 0;
    while (n < s.len and std.ascii.isDigit(s[s.len - 1 - n])) n += 1;
    return n;
}

/// Strip a trailing `-v\d+(:\d+)?` (a Bedrock model version: -v1:0, -v2).
fn stripVersionSuffix(id: []const u8) []const u8 {
    const last = trailingDigits(id);
    if (last == 0) return id;
    const head = id[0 .. id.len - last];
    // "-v<digits>:<digits>": step over ":" and the digits before it.
    if (std.mem.endsWith(u8, head, ":")) {
        const before_colon = head[0 .. head.len - 1];
        const major = trailingDigits(before_colon);
        if (major > 0) {
            const prefix = before_colon[0 .. before_colon.len - major];
            if (std.mem.endsWith(u8, prefix, "-v")) return prefix[0 .. prefix.len - 2];
        }
        return id;
    }
    // "-v<digits>".
    if (std.mem.endsWith(u8, head, "-v")) return head[0 .. head.len - 2];
    return id;
}

/// Whether `s` matches `pattern`, where '9' matches any ASCII digit and every
/// other byte matches itself.
fn matchesDigitPattern(s: []const u8, comptime pattern: []const u8) bool {
    if (s.len != pattern.len) return false;
    for (s, pattern) |c, p| {
        if (p == '9') {
            if (!std.ascii.isDigit(c)) return false;
        } else if (c != p) return false;
    }
    return true;
}

/// Strip a trailing `-\d{8}` (a snapshot date: claude-sonnet-4-20250514).
fn stripDateSuffix(id: []const u8) []const u8 {
    const pattern = "-99999999";
    if (id.len < pattern.len or !matchesDigitPattern(id[id.len - pattern.len ..], pattern)) return id;
    return id[0 .. id.len - pattern.len];
}

/// Strip a trailing `-\d{4}-\d{2}-\d{2}` (an OpenAI snapshot date:
/// gpt-4o-2024-08-06).
fn stripIsoDateSuffix(id: []const u8) []const u8 {
    const pattern = "-9999-99-99";
    if (id.len < pattern.len or !matchesDigitPattern(id[id.len - pattern.len ..], pattern)) return id;
    return id[0 .. id.len - pattern.len];
}

/// The generic fallback key. It is never a known model; it prices unknown
/// models under `UnknownModelPolicy.default_price` and in `calculate`.
const default_key = "default";

const DefaultEntry = struct { name: []const u8, rates: ModelRates };

const haiku_5_5 = ModelRates{
    .input = 0.10,
    .output = 0.50,
    .cache_write = 0.125,
    .cache_read = 0.01,
    .long_context = .{
        .threshold = 100_000,
        .rates = .{ .input = 0.50, .output = 2.50, .cache_write = 0.625, .cache_read = 0.05 },
    },
};

/// Default prices, per 1M tokens. Claude prices are Anthropic's first-party
/// list prices as published on 2026-11-30
/// (https://platform.claude.com/docs/en/about-claude/pricing), identical to
/// agenkit-go/budget/models.go.
const default_table = [_]DefaultEntry{
    // OpenAI: input, output, cache read
    .{ .name = "gpt-6-luna", .rates = .{ .input = 0.10, .output = 0.50, .cache_read = 0.01 } },
    .{ .name = "gpt-4o", .rates = ModelRates.init(2.50, 10.00, 0.0) },
    .{ .name = "gpt-4-turbo", .rates = ModelRates.init(10.00, 30.00, 0.0) },
    .{ .name = "gpt-3.5-turbo", .rates = ModelRates.init(0.50, 1.50, 0.0) },
    .{ .name = "o3", .rates = ModelRates.init(5.00, 15.00, 10.00) },
    .{ .name = "o3-mini", .rates = ModelRates.init(1.00, 3.00, 2.00) },

    // Anthropic: input, output, 5m cache write, cache read
    .{ .name = "claude-fable-5-2", .rates = ModelRates.claude(8.00, 40.00, 10.00, 0.20) },
    .{ .name = "claude-mythos-5-2", .rates = ModelRates.claude(8.00, 40.00, 10.00, 0.20) },
    .{ .name = "claude-fable-5-1", .rates = ModelRates.claude(10.00, 50.00, 12.50, 0.25) },
    .{ .name = "claude-mythos-5-1", .rates = ModelRates.claude(10.00, 50.00, 12.50, 0.25) },
    .{ .name = "claude-fable-5", .rates = ModelRates.claude(10.00, 50.00, 12.50, 1.00) },
    .{ .name = "claude-mythos-5", .rates = ModelRates.claude(10.00, 50.00, 12.50, 1.00) },
    .{ .name = "claude-opus-5-5", .rates = ModelRates.claude(4.00, 20.00, 5.00, 0.20) },
    .{ .name = "claude-opus-5", .rates = ModelRates.claude(5.00, 25.00, 6.25, 0.50) },
    .{ .name = "claude-opus-4-8", .rates = ModelRates.claude(5.00, 25.00, 6.25, 0.50) },
    .{ .name = "claude-opus-4-7", .rates = ModelRates.claude(5.00, 25.00, 6.25, 0.50) },
    .{ .name = "claude-opus-4-6", .rates = ModelRates.claude(5.00, 25.00, 6.25, 0.50) },
    .{ .name = "claude-opus-4-5", .rates = ModelRates.claude(5.00, 25.00, 6.25, 0.50) },
    .{ .name = "claude-opus-4-1", .rates = ModelRates.claude(15.00, 75.00, 18.75, 1.50) },
    .{ .name = "claude-opus-4", .rates = ModelRates.claude(15.00, 75.00, 18.75, 1.50) },
    .{ .name = "claude-opus-4-0", .rates = ModelRates.claude(15.00, 75.00, 18.75, 1.50) },
    .{ .name = "claude-sonnet-5-5", .rates = ModelRates.claude(2.00, 10.00, 2.50, 0.10) },
    .{ .name = "claude-sonnet-5", .rates = ModelRates.claude(2.00, 10.00, 2.50, 0.20) },
    .{ .name = "claude-sonnet-4-6", .rates = ModelRates.claude(3.00, 15.00, 3.75, 0.30) },
    .{ .name = "claude-sonnet-4-5", .rates = ModelRates.claude(3.00, 15.00, 3.75, 0.30) },
    .{ .name = "claude-sonnet-4.5", .rates = ModelRates.claude(3.00, 15.00, 3.75, 0.30) },
    .{ .name = "claude-sonnet-4", .rates = ModelRates.claude(3.00, 15.00, 3.75, 0.30) },
    .{ .name = "claude-sonnet-4-0", .rates = ModelRates.claude(3.00, 15.00, 3.75, 0.30) },
    .{ .name = "claude-haiku-5-5", .rates = haiku_5_5 },
    .{ .name = "claude-haiku-4-5", .rates = ModelRates.claude(1.00, 5.00, 1.25, 0.10) },
    .{ .name = "claude-haiku-3", .rates = .{ .input = 0.25, .output = 1.25 } },

    // Google: input, output, cache read
    // Google's rate from 2027-01-01 (0.75/3.75 through 2026-12-31): the higher rate, so a hard cap never under-counts.
    .{ .name = "gemini-3.6-flash", .rates = .{ .input = 1.50, .output = 7.50, .cache_read = 0.15 } },
    .{ .name = "gemini-2.0-flash-exp", .rates = ModelRates.init(0.00, 0.00, 0.0) }, // Free tier
    .{ .name = "gemini-pro", .rates = ModelRates.init(0.50, 1.50, 0.0) },

    // Generic fallback, used only for unknown models (see UnknownModelPolicy)
    .{ .name = default_key, .rates = ModelRates.init(0.01, 0.01, 0.01) },
};

/// Provider systems whose responses cost nothing: local inference (#1148).
/// Matched, ignoring case, against a response's `gen_ai_system` metadata
/// (`adapter/llm.zig` `metadata_key_gen_ai_system`). `ollama.zig` sets
/// "ollama"; `litellm.zig` sets its route's provider, which is "ollama" or
/// "ollama_chat" for LiteLLM's Ollama routes. No price table lists a local
/// model, so without this a hard cap failed every call to the Ollama
/// adapter's default model.
pub const free_systems = [_][]const u8{ "ollama", "ollama_chat" };

/// Model-ID prefixes that route to a free system: LiteLLM's Ollama routes, as
/// in "ollama/llama2" and "ollama_chat/llama3". Matched ignoring case.
pub const free_model_prefixes = [_][]const u8{ "ollama/", "ollama_chat/" };

/// The rates of a free response: every rate is 0.
pub const free_rates = ModelRates{};

/// Whether a response is free: its system (`gen_ai_system` metadata, if any)
/// is in `free_systems`, or its model ID starts with one of
/// `free_model_prefixes`. A free response is recorded at `free_rates`: its
/// tokens are kept, its cost is $0, and it never fails as an unknown model.
///
/// `BudgetLimiterDecorator` prices a response by the first that applies:
/// explicit user rates (`ModelPricing.userRates`), then this rule, then the
/// built-in table, then its `UnknownModelPolicy`.
pub fn isFree(system: ?[]const u8, model: []const u8) bool {
    if (system) |s| {
        for (free_systems) |free| {
            if (std.ascii.eqlIgnoreCase(s, free)) return true;
        }
    }
    const id = std.mem.trim(u8, model, " \t\r\n\x0b\x0c");
    for (free_model_prefixes) |prefix| {
        if (std.ascii.startsWithIgnoreCase(id, prefix)) return true;
    }
    return false;
}

/// ModelPricing provides pricing data for LLM models.
///
/// All prices are per 1 million tokens. Claude prices are Anthropic's
/// first-party list prices as published on 2026-11-30.
///
/// Model IDs are matched exactly first, then after `normalizeModelId`, so
/// Bedrock inference-profile IDs such as "us.anthropic.claude-sonnet-5" and
/// dated IDs such as "claude-sonnet-4-20250514" resolve to their base model.
/// Bedrock and other cloud platforms set their own prices: regional and
/// multi-region Bedrock endpoints for Claude 4.5 and later cost about 10% more
/// than global ones. Call `setRates` with the exact ID you use when the list
/// price is not what you pay.
///
/// Example:
///   var pricing = try ModelPricing.init(allocator);
///   defer pricing.deinit();
///   const cost = try pricing.calculate("gpt-4o", 100000, .input);
pub const ModelPricing = struct {
    allocator: Allocator,
    mutex: agksync.Mutex,
    pricing: std.StringHashMap(ModelRates),
    /// The keys of `pricing` whose rates were set by `setRates` (explicit user
    /// rates, as opposed to the built-in table). Borrowed from `pricing`.
    user_keys: std.StringHashMapUnmanaged(void) = .empty,

    pub fn init(allocator: Allocator) !ModelPricing {
        var pricing = std.StringHashMap(ModelRates).init(allocator);
        errdefer freeTable(allocator, &pricing);

        // Keys are duplicated so deinit can free table and setRates keys alike.
        for (default_table) |entry| {
            const key = try allocator.dupe(u8, entry.name);
            pricing.put(key, entry.rates) catch |err| {
                allocator.free(key);
                return err;
            };
        }

        return .{
            .allocator = allocator,
            .mutex = .{},
            .pricing = pricing,
        };
    }

    fn freeTable(allocator: Allocator, pricing: *std.StringHashMap(ModelRates)) void {
        var iter = pricing.keyIterator();
        while (iter.next()) |key| {
            allocator.free(key.*);
        }
        pricing.deinit();
    }

    pub fn deinit(self: *ModelPricing) void {
        self.user_keys.deinit(self.allocator);
        freeTable(self.allocator, &self.pricing);
    }

    /// Rates for `model`, matching exactly first and then after
    /// `normalizeModelId`. The caller must hold `self.mutex`.
    fn lookup(self: *const ModelPricing, model: []const u8) ?ModelRates {
        if (!std.mem.eql(u8, model, default_key)) {
            if (self.pricing.get(model)) |r| return r;
        }
        const normalized = normalizeModelId(model);
        if (std.mem.eql(u8, normalized, default_key)) return null;
        return self.pricing.get(normalized);
    }

    /// Rates for a model, or null if the model is unknown. Matching is exact
    /// first, then by `normalizeModelId`. "default" is never a known model.
    pub fn rates(self: *ModelPricing, model: []const u8) ?ModelRates {
        self.mutex.lock();
        defer self.mutex.unlock();
        return self.lookup(model);
    }

    /// Rates set for a model with `setRates` (or `updatePricing`), matching
    /// exactly first and then by `normalizeModelId`, or null if the model has
    /// only built-in rates or none. Explicit rates take precedence over the
    /// free-systems rule (`isFree`), which takes precedence over the built-in
    /// table.
    pub fn userRates(self: *ModelPricing, model: []const u8) ?ModelRates {
        self.mutex.lock();
        defer self.mutex.unlock();
        for ([_][]const u8{ model, normalizeModelId(model) }) |id| {
            if (std.mem.eql(u8, id, default_key)) continue;
            if (self.user_keys.contains(id)) return self.pricing.get(id);
        }
        return null;
    }

    /// The fallback rates used for unknown models under
    /// `UnknownModelPolicy.default_price` and by `calculate`.
    pub fn defaultRates(self: *ModelPricing) ModelRates {
        self.mutex.lock();
        defer self.mutex.unlock();
        return self.pricing.get(default_key) orelse .{};
    }

    /// For each category, the highest effective rate of any known model,
    /// long-context tiers included. Used to price unknown models
    /// conservatively.
    pub fn maxRates(self: *ModelPricing) ModelRates {
        self.mutex.lock();
        defer self.mutex.unlock();

        var out = ModelRates{};
        var iter = self.pricing.iterator();
        while (iter.next()) |entry| {
            if (std.mem.eql(u8, entry.key_ptr.*, default_key)) continue;
            const r = entry.value_ptr.*;
            considerMax(&out, r);
            if (r.long_context) |lc| {
                considerMax(&out, .{
                    .input = lc.rates.input,
                    .output = lc.rates.output,
                    .cache_write = lc.rates.cache_write,
                    .cache_read = lc.rates.cache_read,
                });
            }
        }
        return out;
    }

    fn considerMax(out: *ModelRates, candidate: ModelRates) void {
        const r = candidate.effective();
        out.input = @max(out.input, r.input);
        out.output = @max(out.output, r.output);
        out.cache_write = @max(out.cache_write, r.cache_write);
        out.cache_read = @max(out.cache_read, r.cache_read);
        out.thinking = @max(out.thinking, r.thinking);
    }

    /// Set the full rates for a model ID, including cache prices. An exact ID
    /// takes precedence over normalized matching, so this is how to price a
    /// Bedrock inference profile, an application inference profile ARN, or any
    /// model not in the default table. These are explicit user rates
    /// (`userRates`): they also apply to a free system's responses, such as
    /// a local model you want to charge for.
    ///
    /// Example:
    ///   try tracker.pricing().setRates("us.anthropic.claude-sonnet-5",
    ///       ModelRates.claude(2.20, 11.00, 2.75, 0.22));
    pub fn setRates(self: *ModelPricing, model: []const u8, model_rates: ModelRates) !void {
        self.mutex.lock();
        defer self.mutex.unlock();

        // Reserved first, so the entry cannot be stored without its mark.
        try self.user_keys.ensureUnusedCapacity(self.allocator, 1);
        const key = try self.allocator.dupe(u8, model);
        const gop = self.pricing.getOrPut(key) catch |err| {
            self.allocator.free(key);
            return err;
        };
        // An existing entry keeps its key; free the duplicate.
        if (gop.found_existing) self.allocator.free(key);
        gop.value_ptr.* = model_rates;
        self.user_keys.putAssumeCapacity(gop.key_ptr.*, {});
    }

    /// Calculate cost for a given number of tokens.
    ///
    /// Args:
    ///   model: Model identifier (e.g., "claude-sonnet-5" or a Bedrock ID)
    ///   tokens: Number of tokens
    ///   direction: input, output, or thinking
    ///
    /// Returns:
    ///   Cost in dollars. Unknown models use the "default" rates and log a
    ///   warning; `BudgetLimiterDecorator` applies its UnknownModelPolicy
    ///   instead.
    ///
    /// Example:
    ///   const cost = try pricing.calculate("claude-opus-5", 100000, .input);
    ///   // Returns 0.50 ($5.00 per 1M tokens * 0.1M tokens)
    pub fn calculate(self: *ModelPricing, model: []const u8, tokens: usize, direction: Direction) !f64 {
        const model_rates = blk: {
            self.mutex.lock();
            defer self.mutex.unlock();
            break :blk self.lookup(model) orelse {
                log.warn("Unknown model '{s}', using default pricing", .{model});
                break :blk self.pricing.get(default_key) orelse ModelRates{};
            };
        };
        const r = model_rates.effective();

        const price_per_million = switch (direction) {
            .input => r.input,
            .output => r.output,
            .thinking => r.thinking,
        };

        return (@as(f64, @floatFromInt(tokens)) / 1_000_000.0) * price_per_million;
    }

    /// Get effective pricing (derived cache and thinking rates filled in) for
    /// a model, matched as in `rates`.
    ///
    /// Returns:
    ///   ModelRates or null if the model is unknown
    ///
    /// Example:
    ///   if (pricing.getModelPricing("claude-sonnet-5")) |data| {
    ///       std.debug.print("Input: ${d:.2}/M, Output: ${d:.2}/M\n",
    ///           .{data.input, data.output});
    ///   }
    pub fn getModelPricing(self: *ModelPricing, model: []const u8) ?ModelRates {
        const r = self.rates(model) orelse return null;
        return r.effective();
    }

    /// List all supported models (excluding "default").
    ///
    /// Returns:
    ///   Slice of model identifiers. The caller owns the slice (free it with
    ///   the pricing allocator); the strings are borrowed from the table and
    ///   stay valid until `deinit`.
    ///
    /// Example:
    ///   const models = try pricing.listModels();
    ///   defer allocator.free(models);
    pub fn listModels(self: *ModelPricing) ![]const []const u8 {
        self.mutex.lock();
        defer self.mutex.unlock();

        var models: std.ArrayList([]const u8) = .empty;
        errdefer models.deinit(self.allocator);
        var iter = self.pricing.keyIterator();
        while (iter.next()) |key| {
            if (!std.mem.eql(u8, key.*, default_key)) {
                try models.append(self.allocator, key.*);
            }
        }

        return try models.toOwnedSlice(self.allocator);
    }

    /// Update input, output and thinking pricing for a model (for testing or
    /// custom deployments). Cache prices are derived from the input price; use
    /// `setRates` to set them explicitly.
    ///
    /// Example:
    ///   try pricing.updatePricing("custom-model", 1.0, 5.0, 2.0);
    pub fn updatePricing(self: *ModelPricing, model: []const u8, input_price: f64, output_price: f64, thinking_price: f64) !void {
        try self.setRates(model, ModelRates.init(input_price, output_price, thinking_price));

        log.info("Updated pricing for {s}: ${d:.2}/M input, ${d:.2}/M output, ${d:.2}/M thinking", .{
            model,
            input_price,
            output_price,
            thinking_price,
        });
    }

    /// Estimate conversation cost for multiple turns.
    ///
    /// Example:
    ///   const cost = try pricing.estimateConversationCost(
    ///       "claude-sonnet-5",
    ///       100,  // 100 turns
    ///       1000, // 1000 input tokens per turn
    ///       500,  // 500 output tokens per turn
    ///   ); // 0.70
    pub fn estimateConversationCost(
        self: *ModelPricing,
        model: []const u8,
        num_turns: usize,
        avg_input_tokens: usize,
        avg_output_tokens: usize,
    ) !f64 {
        const total_input = num_turns * avg_input_tokens;
        const total_output = num_turns * avg_output_tokens;

        const input_cost = try self.calculate(model, total_input, .input);
        const output_cost = try self.calculate(model, total_output, .output);

        return input_cost + output_cost;
    }

    /// Compare costs across different models.
    ///
    /// Returns:
    ///   HashMap from model to total cost (caller owns the map and its keys)
    ///
    /// Example:
    ///   var comparison = try pricing.compareModels(
    ///       &[_][]const u8{"claude-haiku-4-5", "claude-sonnet-5", "claude-opus-5-5"},
    ///       100000, // input tokens
    ///       50000,  // output tokens
    ///   );
    ///   defer {
    ///       var iter = comparison.iterator();
    ///       while (iter.next()) |entry| allocator.free(entry.key_ptr.*);
    ///       comparison.deinit();
    ///   }
    pub fn compareModels(
        self: *ModelPricing,
        models: []const []const u8,
        input_tokens: usize,
        output_tokens: usize,
    ) !std.StringHashMap(f64) {
        var costs = std.StringHashMap(f64).init(self.allocator);
        errdefer {
            var iter = costs.keyIterator();
            while (iter.next()) |key| self.allocator.free(key.*);
            costs.deinit();
        }

        for (models) |model| {
            const input_cost = try self.calculate(model, input_tokens, .input);
            const output_cost = try self.calculate(model, output_tokens, .output);

            const gop = try costs.getOrPut(model);
            if (!gop.found_existing) {
                gop.key_ptr.* = self.allocator.dupe(u8, model) catch |err| {
                    costs.removeByPtr(gop.key_ptr);
                    return err;
                };
            }
            gop.value_ptr.* = input_cost + output_cost;
        }

        return costs;
    }
};

/// Cost represents a single cost record.
///
/// Fields:
///   - session_id: Session identifier
///   - agent_name: Agent name
///   - model: Model identifier
///   - input_tokens: Number of input tokens (excluding cache tokens)
///   - output_tokens: Number of output tokens
///   - thinking_tokens: Number of thinking/reasoning tokens
///   - cache_read_tokens: Prompt tokens served from a provider prompt cache
///   - cache_creation_tokens: Prompt tokens written to a provider prompt cache
///   - input_cost / output_cost / thinking_cost: Cost per category ($)
///   - cache_read_cost / cache_creation_cost: Prompt-cache costs ($)
///   - total_cost: Total cost ($), including cache costs
///   - unknown_model_policy: Set when the model had no known price, to the
///     policy whose rates were used
///   - timestamp: When cost was recorded (Unix millis)
///   - metadata: Additional metadata (JSON)
pub const Cost = struct {
    session_id: []const u8,
    agent_name: []const u8,
    model: []const u8,
    input_tokens: usize,
    output_tokens: usize,
    thinking_tokens: usize,
    input_cost: f64,
    output_cost: f64,
    thinking_cost: f64,
    total_cost: f64,
    timestamp: i64,
    metadata: std.json.Value,
    allocator: Allocator,

    cache_read_tokens: usize = 0,
    cache_creation_tokens: usize = 0,
    cache_read_cost: f64 = 0.0,
    cache_creation_cost: f64 = 0.0,
    unknown_model_policy: ?UnknownModelPolicy = null,

    /// Create a new Cost record priced by `pricing.calculate` (unknown models
    /// use the "default" rates).
    ///
    /// Example:
    ///   var cost = try Cost.init(allocator, "session-1", "assistant",
    ///       "claude-sonnet-5-5", 1000, 500, 0, &pricing);
    ///   defer cost.deinit();
    pub fn init(
        allocator: Allocator,
        session_id: []const u8,
        agent_name: []const u8,
        model: []const u8,
        input_tokens: usize,
        output_tokens: usize,
        thinking_tokens: usize,
        pricing: *ModelPricing,
    ) !Cost {
        const input_cost = try pricing.calculate(model, input_tokens, .input);
        const output_cost = try pricing.calculate(model, output_tokens, .output);
        const thinking_cost = if (thinking_tokens > 0)
            try pricing.calculate(model, thinking_tokens, .thinking)
        else
            0.0;

        var cost = try newRecord(allocator, session_id, agent_name, model);
        cost.input_tokens = input_tokens;
        cost.output_tokens = output_tokens;
        cost.thinking_tokens = thinking_tokens;
        cost.input_cost = input_cost;
        cost.output_cost = output_cost;
        cost.thinking_cost = thinking_cost;
        cost.total_cost = input_cost + output_cost + thinking_cost;
        return cost;
    }

    /// Create a Cost record for one response's usage, priced at `model_rates`,
    /// including prompt-cache reads and writes.
    pub fn fromUsage(
        allocator: Allocator,
        session_id: []const u8,
        agent_name: []const u8,
        model: []const u8,
        usage: Usage,
        model_rates: ModelRates,
        unknown_model_policy: ?UnknownModelPolicy,
    ) !Cost {
        const c = model_rates.cost(usage);
        var cost = try newRecord(allocator, session_id, agent_name, model);
        cost.input_tokens = nonNegative(usage.prompt_tokens);
        cost.output_tokens = nonNegative(usage.completion_tokens);
        cost.cache_read_tokens = nonNegative(usage.cache_read_tokens);
        cost.cache_creation_tokens = nonNegative(usage.cache_creation_tokens);
        cost.input_cost = c.input;
        cost.output_cost = c.output;
        cost.cache_read_cost = c.cache_read;
        cost.cache_creation_cost = c.cache_write;
        cost.total_cost = c.total();
        cost.unknown_model_policy = unknown_model_policy;
        return cost;
    }

    /// A zero-cost record owning copies of the identifying strings.
    fn newRecord(allocator: Allocator, session_id: []const u8, agent_name: []const u8, model: []const u8) !Cost {
        const session_copy = try allocator.dupe(u8, session_id);
        errdefer allocator.free(session_copy);
        const agent_copy = try allocator.dupe(u8, agent_name);
        errdefer allocator.free(agent_copy);
        const model_copy = try allocator.dupe(u8, model);

        return .{
            .session_id = session_copy,
            .agent_name = agent_copy,
            .model = model_copy,
            .input_tokens = 0,
            .output_tokens = 0,
            .thinking_tokens = 0,
            .input_cost = 0.0,
            .output_cost = 0.0,
            .thinking_cost = 0.0,
            .total_cost = 0.0,
            .timestamp = agktime.milliTimestamp(),
            .metadata = std.json.Value{ .object = std.json.ObjectMap.empty },
            .allocator = allocator,
        };
    }

    /// A copy owning its own strings, allocated with `allocator`. Metadata is
    /// not copied (it is set to null).
    pub fn clone(self: *const Cost, allocator: Allocator) !Cost {
        var copy = try newRecord(allocator, self.session_id, self.agent_name, self.model);
        copy.input_tokens = self.input_tokens;
        copy.output_tokens = self.output_tokens;
        copy.thinking_tokens = self.thinking_tokens;
        copy.cache_read_tokens = self.cache_read_tokens;
        copy.cache_creation_tokens = self.cache_creation_tokens;
        copy.input_cost = self.input_cost;
        copy.output_cost = self.output_cost;
        copy.thinking_cost = self.thinking_cost;
        copy.cache_read_cost = self.cache_read_cost;
        copy.cache_creation_cost = self.cache_creation_cost;
        copy.total_cost = self.total_cost;
        copy.unknown_model_policy = self.unknown_model_policy;
        copy.timestamp = self.timestamp;
        copy.metadata = .null;
        return copy;
    }

    pub fn deinit(self: *Cost) void {
        self.allocator.free(self.session_id);
        self.allocator.free(self.agent_name);
        self.allocator.free(self.model);
        switch (self.metadata) {
            .object => |*obj| obj.deinit(self.allocator),
            else => {},
        }
    }

    /// Free a heap-allocated Cost, such as one returned by
    /// `CostTracker.recordCost` or `recordUsage`.
    pub fn destroy(self: *Cost) void {
        const allocator = self.allocator;
        self.deinit();
        allocator.destroy(self);
    }

    /// Convert Cost to JSON-serializable map.
    ///
    /// Returns:
    ///   JSON object borrowing this record's strings and metadata. Free the
    ///   object with `json_value.object.deinit(cost.allocator)`.
    pub fn toJson(self: *const Cost) !std.json.Value {
        const a = self.allocator;
        var obj = std.json.ObjectMap.empty;
        errdefer obj.deinit(a);

        try obj.put(a, "session_id", .{ .string = self.session_id });
        try obj.put(a, "agent_name", .{ .string = self.agent_name });
        try obj.put(a, "model", .{ .string = self.model });
        try obj.put(a, "input_tokens", .{ .integer = @intCast(self.input_tokens) });
        try obj.put(a, "output_tokens", .{ .integer = @intCast(self.output_tokens) });
        try obj.put(a, "thinking_tokens", .{ .integer = @intCast(self.thinking_tokens) });
        try obj.put(a, "cache_read_tokens", .{ .integer = @intCast(self.cache_read_tokens) });
        try obj.put(a, "cache_creation_tokens", .{ .integer = @intCast(self.cache_creation_tokens) });
        try obj.put(a, "input_cost", .{ .float = self.input_cost });
        try obj.put(a, "output_cost", .{ .float = self.output_cost });
        try obj.put(a, "thinking_cost", .{ .float = self.thinking_cost });
        try obj.put(a, "cache_read_cost", .{ .float = self.cache_read_cost });
        try obj.put(a, "cache_creation_cost", .{ .float = self.cache_creation_cost });
        try obj.put(a, "total_cost", .{ .float = self.total_cost });
        if (self.unknown_model_policy) |policy| {
            try obj.put(a, "unknown_model_policy", .{ .string = policy.toString() });
        }
        try obj.put(a, "timestamp", .{ .integer = self.timestamp });
        try obj.put(a, "metadata", self.metadata);

        return std.json.Value{ .object = obj };
    }
};

// Tests
const testing = std.testing;

fn expectApprox(expected: f64, actual: f64) !void {
    try testing.expectApproxEqAbs(expected, actual, 1e-9);
}

test "ModelPricing creation" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    // Verify some default prices exist
    const claude_pricing = pricing.getModelPricing("claude-sonnet-4").?;
    try testing.expectEqual(@as(f64, 3.00), claude_pricing.input);
    try testing.expectEqual(@as(f64, 15.00), claude_pricing.output);
}

test "ModelPricing calculate" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    // Test input cost calculation
    const input_cost = try pricing.calculate("claude-opus-4", 100_000, .input);
    try testing.expectApproxEqAbs(@as(f64, 1.50), input_cost, 0.01);

    // Test output cost calculation
    const output_cost = try pricing.calculate("claude-opus-4", 100_000, .output);
    try testing.expectApproxEqAbs(@as(f64, 7.50), output_cost, 0.01);

    // calculate() of an unknown model still uses the default price. The
    // limiter does not: see UnknownModelPolicy.
    const default_cost = try pricing.calculate("unknown-model", 100_000, .input);
    try testing.expectApproxEqAbs(@as(f64, 0.001), default_cost, 0.0001);
}

test "ModelPricing calculate thinking defaults to the output rate" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    // Claude bills extended thinking as output tokens.
    try expectApprox(75.00, try pricing.calculate("claude-opus-4", 1_000_000, .thinking));
    // An explicit thinking rate is kept.
    try expectApprox(10.00, try pricing.calculate("o3", 1_000_000, .thinking));
}

test "ModelPricing updatePricing" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    // Update pricing, twice: the second call must reuse the first key.
    try pricing.updatePricing("custom-model", 3.0, 4.0, 0.0);
    try pricing.updatePricing("custom-model", 1.0, 5.0, 2.0);

    // Verify update
    const custom_pricing = pricing.getModelPricing("custom-model").?;
    try testing.expectEqual(@as(f64, 1.0), custom_pricing.input);
    try testing.expectEqual(@as(f64, 5.0), custom_pricing.output);
    try testing.expectEqual(@as(f64, 2.0), custom_pricing.thinking);
}

test "ModelPricing estimateConversationCost" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    const cost = try pricing.estimateConversationCost(
        "claude-sonnet-4",
        100, // 100 turns
        1000, // 1000 input tokens per turn
        500, // 500 output tokens per turn
    );

    // Expected: (100 * 1000 / 1M * 3.00) + (100 * 500 / 1M * 15.00)
    //         = (0.1 * 3.00) + (0.05 * 15.00)
    //         = 0.30 + 0.75 = 1.05
    try testing.expectApproxEqAbs(@as(f64, 1.05), cost, 0.01);
}

test "ModelPricing listModels and compareModels" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    const models = try pricing.listModels();
    defer testing.allocator.free(models);
    try testing.expectEqual(default_table.len - 1, models.len);
    for (models) |m| try testing.expect(!std.mem.eql(u8, m, "default"));

    var comparison = try pricing.compareModels(
        &.{ "claude-haiku-4-5", "claude-sonnet-5", "claude-opus-5-5", "claude-sonnet-5" },
        100_000,
        50_000,
    );
    defer {
        var iter = comparison.keyIterator();
        while (iter.next()) |key| testing.allocator.free(key.*);
        comparison.deinit();
    }
    try testing.expectEqual(@as(u32, 3), comparison.count());
    try expectApprox(0.35, comparison.get("claude-haiku-4-5").?);
    try expectApprox(0.70, comparison.get("claude-sonnet-5").?);
    try expectApprox(1.40, comparison.get("claude-opus-5-5").?);
}

test "normalizeModelId" {
    const cases = [_]struct { []const u8, []const u8 }{
        .{ "claude-sonnet-5", "claude-sonnet-5" },
        .{ "us.anthropic.claude-sonnet-5", "claude-sonnet-5" },
        .{ "eu.anthropic.claude-opus-5-5", "claude-opus-5-5" },
        .{ "apac.anthropic.claude-haiku-4-5", "claude-haiku-4-5" },
        .{ "global.anthropic.claude-sonnet-5-5", "claude-sonnet-5-5" },
        .{ "anthropic.claude-sonnet-4-5-20250929-v1:0", "claude-sonnet-4-5" },
        .{ "us.anthropic.claude-opus-4-1-20250805-v1:0", "claude-opus-4-1" },
        .{ "claude-sonnet-4-20250514", "claude-sonnet-4" },
        .{ "claude-opus-4-5@20251101", "claude-opus-4-5" },
        .{ "arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5", "claude-opus-5-5" },
        .{ "meta.llama3-1-70b-instruct-v1:0", "meta.llama3-1-70b-instruct" },
        .{ "gpt-4o", "gpt-4o" },
        // OpenAI-style dated IDs, as OpenAI-compatible APIs report them.
        .{ "gpt-4o-2024-08-06", "gpt-4o" },
        .{ "o3-2025-04-16", "o3" },
        .{ "o3-mini-2025-01-31", "o3-mini" },
        // Edge cases of the suffix patterns.
        .{ "model-v2", "model" },
        .{ "model-v1:", "model-v1:" },
        .{ "model-v:0", "model-v:0" },
        .{ "model-1234567", "model-1234567" },
        .{ "model-2024-08-6", "model-2024-08-6" },
        .{ "model-2024-0806", "model-2024-0806" },
        .{ "2024-08-06", "2024-08-06" },
        .{ "  claude-sonnet-5\n", "claude-sonnet-5" },
    };
    for (cases) |case| {
        testing.expectEqualStrings(case[1], normalizeModelId(case[0])) catch |err| {
            std.debug.print("normalizeModelId(\"{s}\")\n", .{case[0]});
            return err;
        };
    }
}

test "rates resolves Bedrock and dated IDs" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    for ([_][]const u8{
        "claude-sonnet-5",
        "us.anthropic.claude-sonnet-5",
        "global.anthropic.claude-sonnet-5",
        "arn:aws:bedrock:us-west-2:1:inference-profile/us.anthropic.claude-sonnet-5",
    }) |id| {
        const r = pricing.rates(id) orelse {
            std.debug.print("rates(\"{s}\") unknown\n", .{id});
            return error.TestUnexpectedResult;
        };
        try testing.expectEqual(@as(f64, 2.00), r.input);
        try testing.expectEqual(@as(f64, 10.00), r.output);
    }
    try testing.expectEqual(@as(f64, 2.50), pricing.rates("gpt-4o-2024-08-06").?.input);
    // "default" is the fallback, not a model.
    try testing.expect(pricing.rates("default") == null);
    try testing.expect(pricing.rates("meta.llama3-1-70b-instruct-v1:0") == null);
}

test "setRates exact ID beats normalized match" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    try pricing.setRates("us.anthropic.claude-sonnet-5", .{ .input = 2.20, .output = 11.00 });

    try testing.expectEqual(@as(f64, 2.20), pricing.rates("us.anthropic.claude-sonnet-5").?.input);
    try testing.expectEqual(@as(f64, 2.00), pricing.rates("claude-sonnet-5").?.input);
}

test "calculate uses normalized rates" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    // Opus 5.5 output.
    try expectApprox(20.00, try pricing.calculate("us.anthropic.claude-opus-5-5", 1_000_000, .output));
}

test "cost prices cache tokens" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    const c = pricing.rates("claude-sonnet-5").?.cost(.{
        .prompt_tokens = 1_000_000,
        .completion_tokens = 1_000_000,
        .cache_read_tokens = 1_000_000,
        .cache_creation_tokens = 1_000_000,
    });
    // Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write.
    try expectApprox(2.00, c.input);
    try expectApprox(10.00, c.output);
    try expectApprox(0.20, c.cache_read);
    try expectApprox(2.50, c.cache_write);
}

test "cost derives cache rates when unset" {
    const r = ModelRates{ .input = 10.00, .output = 20.00 };
    const c = r.cost(.{ .cache_read_tokens = 1_000_000, .cache_creation_tokens = 1_000_000 });
    // Derived 0.1x read and 1.25x write.
    try expectApprox(1.00, c.cache_read);
    try expectApprox(12.50, c.cache_write);
}

test "Opus 5.5 with input, cache read and cache write" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    const c = pricing.rates("global.anthropic.claude-opus-5-5").?.cost(.{
        .prompt_tokens = 1_000_000,
        .cache_read_tokens = 1_000_000,
        .cache_creation_tokens = 1_000_000,
    });
    try expectApprox(4.00, c.input);
    try expectApprox(0.20, c.cache_read);
    try expectApprox(5.00, c.cache_write);
    try expectApprox(9.20, c.total());
}

test "Haiku 5.5 long-context tier" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();
    const r = pricing.rates("claude-haiku-5-5").?;

    // A prompt of exactly 100,000 stays on the standard tier.
    const short = r.cost(.{ .prompt_tokens = 100_000, .completion_tokens = 1_000_000 });
    try expectApprox(0.50, short.output);

    // Cache tokens count toward prompt length: 60k input + 50k cache read > 100k.
    const long = r.cost(.{ .prompt_tokens = 60_000, .cache_read_tokens = 50_000, .completion_tokens = 1_000_000 });
    try expectApprox(2.50, long.output);
    try expectApprox(50_000.0 / 1_000_000.0 * 0.05, long.cache_read);
    try expectApprox(60_000.0 / 1_000_000.0 * 0.50, long.input);
}

test "maxRates covers long context and cache" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    // Highest list prices in the table: Opus 4/4.1 input $15, output $75,
    // cache write $18.75, cache read $1.50.
    const m = pricing.maxRates();
    try testing.expectEqual(@as(f64, 15.00), m.input);
    try testing.expectEqual(@as(f64, 75.00), m.output);
    try testing.expectEqual(@as(f64, 18.75), m.cache_write);
    try testing.expectEqual(@as(f64, 1.50), m.cache_read);
}

test "getModelPricing includes cache rates" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    const got = pricing.getModelPricing("us.anthropic.claude-opus-5-5").?;
    try expectApprox(4.00, got.input);
    try expectApprox(20.00, got.output);
    try expectApprox(0.20, got.cache_read);
    try expectApprox(5.00, got.cache_write);
    try testing.expect(pricing.getModelPricing("no-such-model") == null);
}

test "userRates: only rates set by setRates or updatePricing" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    // Built-in rates are not user rates.
    try testing.expect(pricing.userRates("gpt-4o") == null);
    try testing.expect(pricing.userRates("llama2") == null);
    try testing.expect(pricing.userRates("default") == null);

    try pricing.setRates("llama2", .{ .input = 1.00 });
    try pricing.updatePricing("ollama/mistral", 2.00, 3.00, 0.0);
    // Overriding a built-in entry makes it a user rate.
    try pricing.setRates("gpt-4o", .{ .input = 9.00 });

    try expectApprox(1.00, pricing.userRates("llama2").?.input);
    try expectApprox(1.00, pricing.userRates("llama2-20250101").?.input);
    try expectApprox(2.00, pricing.userRates("ollama/mistral").?.input);
    try expectApprox(9.00, pricing.userRates("gpt-4o").?.input);
    try expectApprox(9.00, pricing.userRates("gpt-4o-2024-08-06").?.input);
    try testing.expect(pricing.userRates("gpt-6-luna") == null);
}

test "gpt-6-luna and gemini-3.6-flash are priced" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    const luna = pricing.getModelPricing("gpt-6-luna") orelse return error.TestUnpricedModel;
    try expectApprox(0.10, luna.input);
    try expectApprox(0.50, luna.output);
    try expectApprox(0.01, luna.cache_read);

    // Google's 2027 rate, not the 0.75/3.75 it charges through 2026-12-31.
    const flash = pricing.getModelPricing("gemini-3.6-flash") orelse return error.TestUnpricedModel;
    try expectApprox(1.50, flash.input);
    try expectApprox(7.50, flash.output);
    try expectApprox(0.15, flash.cache_read);
}

test "isFree: Ollama system and LiteLLM Ollama routes" {
    const free = [_]struct { ?[]const u8, []const u8 }{
        .{ "ollama", "llama2" },
        .{ "Ollama", "llama2" },
        .{ "OLLAMA", "any-model-at-all" },
        .{ "ollama_chat", "llama2" },
        .{ "Ollama_Chat", "llama3.3" },
        .{ null, "ollama/llama2" },
        .{ null, "ollama_chat/llama3.3" },
        .{ null, "Ollama/llama2" },
        .{ "openai", "ollama/llama2" },
    };
    for (free) |case| {
        testing.expect(isFree(case[0], case[1])) catch |err| {
            std.debug.print("isFree({?s}, \"{s}\") = false\n", .{ case[0], case[1] });
            return err;
        };
    }

    const paid = [_]struct { ?[]const u8, []const u8 }{
        .{ null, "llama2" },
        .{ "anthropic", "claude-sonnet-5-5" },
        .{ "openai", "gpt-6-luna" },
        .{ "ollama-cloud", "llama2" },
        .{ "litellm", "llama2" },
        .{ "ollama_chatx", "llama2" },
        .{ null, "openai/ollama" },
        .{ null, "ollama" },
        .{ "", "llama2" },
    };
    for (paid) |case| {
        testing.expect(!isFree(case[0], case[1])) catch |err| {
            std.debug.print("isFree({?s}, \"{s}\") = true\n", .{ case[0], case[1] });
            return err;
        };
    }

    // Free rates price any usage at $0.
    try expectApprox(0.0, free_rates.cost(.{
        .prompt_tokens = 1_000_000,
        .completion_tokens = 1_000_000,
        .cache_read_tokens = 1_000_000,
        .cache_creation_tokens = 1_000_000,
    }).total());
}

test "UnknownModelPolicy names" {
    try testing.expectEqualStrings("error", UnknownModelPolicy.err.toString());
    try testing.expectEqual(UnknownModelPolicy.max_known_price, try UnknownModelPolicy.fromString("max_known_price"));
    try testing.expectError(error.InvalidUnknownModelPolicy, UnknownModelPolicy.fromString("free"));
}

test "Cost creation" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    var cost = try Cost.init(
        testing.allocator,
        "session-1",
        "assistant",
        "claude-sonnet-4",
        1000,
        500,
        0,
        &pricing,
    );
    defer cost.deinit();

    // Verify cost calculations
    try testing.expectApproxEqAbs(@as(f64, 0.003), cost.input_cost, 0.0001);
    try testing.expectApproxEqAbs(@as(f64, 0.0075), cost.output_cost, 0.0001);
    try testing.expectApproxEqAbs(@as(f64, 0.0105), cost.total_cost, 0.001);
}

test "Cost fromUsage carries the cache breakdown" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    var cost = try Cost.fromUsage(testing.allocator, "s", "a", "global.anthropic.claude-opus-5-5", .{
        .prompt_tokens = 1_000_000,
        .cache_read_tokens = 1_000_000,
        .cache_creation_tokens = 1_000_000,
    }, pricing.rates("global.anthropic.claude-opus-5-5").?, null);
    defer cost.deinit();

    try expectApprox(4.00, cost.input_cost);
    try expectApprox(0.20, cost.cache_read_cost);
    try expectApprox(5.00, cost.cache_creation_cost);
    try expectApprox(9.20, cost.total_cost);

    var json_value = try cost.toJson();
    defer json_value.object.deinit(testing.allocator);
    try testing.expectEqual(@as(i64, 1_000_000), json_value.object.get("cache_read_tokens").?.integer);
    try expectApprox(5.00, json_value.object.get("cache_creation_cost").?.float);
    try testing.expect(json_value.object.get("unknown_model_policy") == null);
}

test "Cost toJson" {
    var pricing = try ModelPricing.init(testing.allocator);
    defer pricing.deinit();

    var cost = try Cost.init(
        testing.allocator,
        "session-1",
        "assistant",
        "gpt-4o",
        2000,
        1000,
        0,
        &pricing,
    );
    defer cost.deinit();

    var json_value = try cost.toJson();
    defer json_value.object.deinit(testing.allocator);

    // Verify JSON structure
    try testing.expect(json_value.object.get("session_id") != null);
    try testing.expect(json_value.object.get("total_cost") != null);
}

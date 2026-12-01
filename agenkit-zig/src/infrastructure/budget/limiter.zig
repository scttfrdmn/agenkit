/// Budget limiting middleware for cost control
///
/// Enforces budget limits at both session and global levels:
/// - Per-session budgets: Limit spending for individual users/sessions
/// - Global budgets: Limit total spending across all sessions
/// - Pre-request validation: Check budget before making LLM calls
/// - Soft/hard limits: Warn on soft limits, reject on hard limits
/// - Cost recording: After each call, record the response's real token usage
///   (read through `adapter/usage.zig`), including prompt-cache reads and writes
/// - Free systems: A response from local inference (`models.free_systems`, e.g.
///   Ollama) records its tokens at $0, unless explicit rates are set for its
///   model, and never fails as an unknown model
///
/// This is useful for:
/// - Cost control and spend management
/// - Preventing runaway costs from bugs or abuse
/// - Fair resource allocation across users
/// - Compliance with budget constraints
///
/// Example:
/// ```zig
/// const config = BudgetLimiterConfig{
///     .per_session_limit = 10.0,  // $10 per session
///     .global_limit = 1000.0,      // $1000 total
///     .soft_limit_ratio = 0.8,     // Warn at 80%
/// };
///
/// var tracker = try CostTracker.init(allocator, null);
/// defer tracker.deinit();
///
/// var limiter = try BudgetLimiterDecorator.init(allocator, base_agent, &tracker, config);
/// defer limiter.deinit();
///
/// // Typed errors: error.GlobalBudgetExceeded, error.SessionBudgetExceeded,
/// // error.UnknownModel (see Diagnostics for the model ID).
/// var diagnostics: Diagnostics = .{};
/// const result = try limiter.processChecked(message, &diagnostics);
///
/// // Or through the Agent interface, where budget failures surface as
/// // AgentError.Cancelled and `limiter.lastFailure()` says why.
/// const result2 = try limiter.agent().process(message);
/// ```
const std = @import("std");
const agksync = @import("../../sync_compat.zig");
const agent_mod = @import("../../agent.zig");
const Agent = agent_mod.Agent;
const AgentError = agent_mod.AgentError;
const StreamCallbacks = agent_mod.StreamCallbacks;
const Result = agent_mod.Result;
const Message = @import("../../message.zig").Message;
const IntrospectionResult = @import("../../introspection.zig").IntrospectionResult;
const usage_mod = @import("../../adapter/usage.zig");
const metadata_key_gen_ai_system = @import("../../adapter/llm.zig").metadata_key_gen_ai_system;
const models = @import("models.zig");
const CostTracker = @import("tracker.zig").CostTracker;
const Allocator = std.mem.Allocator;

pub const UnknownModelPolicy = models.UnknownModelPolicy;

const log = std.log.scoped(.budget);

/// Budget limiter error
pub const BudgetError = error{
    SessionBudgetExceeded,
    GlobalBudgetExceeded,
    /// A response came from a model with no known price under
    /// `UnknownModelPolicy.err`. Its usage was recorded at the highest known
    /// rates first, so the budget stays conservative; price the model with
    /// `tracker.pricing().setRates(...)` to clear the error.
    UnknownModel,
};

/// Errors returned by `BudgetLimiterDecorator.processChecked`.
pub const ProcessError = BudgetError || AgentError;

/// Details of a budget failure. Zig errors carry no payload, so the model ID
/// of an `error.UnknownModel` is reported here.
pub const Diagnostics = struct {
    /// Longest model ID kept; longer IDs are truncated.
    pub const max_model_len = 256;

    err: ?BudgetError = null,
    model_buf: [max_model_len]u8 = undefined,
    model_len: usize = 0,

    /// The model ID with no known price, when `err` is `error.UnknownModel`.
    pub fn unknownModel(self: *const Diagnostics) ?[]const u8 {
        const e = self.err orelse return null;
        if (e != error.UnknownModel) return null;
        return self.model_buf[0..self.model_len];
    }

    fn set(self: *Diagnostics, err: BudgetError, model: []const u8) void {
        self.err = err;
        self.model_len = @min(model.len, max_model_len);
        @memcpy(self.model_buf[0..self.model_len], model[0..self.model_len]);
    }
};

/// Configuration for budget limiter behavior
pub const BudgetLimiterConfig = struct {
    /// Maximum cost per session in dollars (null = no limit)
    /// Default: null (no limit)
    per_session_limit: ?f64 = null,

    /// Maximum global cost across all sessions in dollars (null = no limit)
    /// Default: null (no limit)
    global_limit: ?f64 = null,

    /// Soft limit ratio (0.0-1.0) - warn when budget reaches this percentage
    /// Default: 0.8 (warn at 80%)
    soft_limit_ratio: f64 = 0.8,

    /// Whether to allow requests that would exceed the budget
    /// If false, rejects requests that would push over limit (a hard cap)
    /// If true, allows requests but logs warnings
    /// Default: false (reject over-budget requests)
    allow_overage: bool = false,

    /// Model used to price a response that carries no `model` metadata key.
    /// Default: null (such responses are priced as model "unknown")
    model: ?[]const u8 = null,

    /// How to price a response from a model with no known price. Free
    /// responses (`models.isFree`) are never unknown: they cost $0 unless
    /// explicit rates are set for the model.
    /// Default: null, meaning `.err` when `allow_overage` is false (a hard cap
    /// must not silently price a model at near zero) and `.default_price`
    /// otherwise.
    unknown_model_policy: ?UnknownModelPolicy = null,

    /// Validate configuration
    pub fn validate(self: BudgetLimiterConfig) !void {
        if (self.per_session_limit) |limit| {
            if (limit <= 0.0) {
                return error.InvalidConfig;
            }
        }
        if (self.global_limit) |limit| {
            if (limit <= 0.0) {
                return error.InvalidConfig;
            }
        }
        if (self.soft_limit_ratio < 0.0 or self.soft_limit_ratio > 1.0) {
            return error.InvalidConfig;
        }
    }

    /// The policy in effect: `unknown_model_policy`, or its default.
    pub fn resolvedUnknownModelPolicy(self: BudgetLimiterConfig) UnknownModelPolicy {
        return self.unknown_model_policy orelse
            if (self.allow_overage) .default_price else .err;
    }
};

/// Metrics tracked by budget limiter middleware
pub const BudgetLimiterMetrics = struct {
    /// Total number of requests
    total_requests: u64 = 0,

    /// Number of allowed requests
    allowed_requests: u64 = 0,

    /// Number of rejected requests
    rejected_requests: u64 = 0,

    /// Number of soft limit warnings
    soft_limit_warnings: u64 = 0,

    /// Current global spend
    global_spend: f64 = 0.0,

    /// Rejection rate (percentage)
    pub fn rejectionRate(self: *const BudgetLimiterMetrics) ?f64 {
        if (self.total_requests == 0) return null;
        return (@as(f64, @floatFromInt(self.rejected_requests)) / @as(f64, @floatFromInt(self.total_requests))) * 100.0;
    }

    /// Create a snapshot of metrics
    pub fn snapshot(self: *const BudgetLimiterMetrics) BudgetLimiterMetrics {
        return BudgetLimiterMetrics{
            .total_requests = self.total_requests,
            .allowed_requests = self.allowed_requests,
            .rejected_requests = self.rejected_requests,
            .soft_limit_warnings = self.soft_limit_warnings,
            .global_spend = self.global_spend,
        };
    }
};

/// The session ID from message metadata, or "default".
fn sessionIdOf(message: *const Message) []const u8 {
    const value = message.getMetadata("session_id") orelse return "default";
    return switch (value) {
        .string => |s| s,
        else => "default",
    };
}

/// The response's `model` metadata, if it is a non-empty string.
fn modelOf(response: *const Message) ?[]const u8 {
    const value = response.getMetadata("model") orelse return null;
    return switch (value) {
        .string => |s| if (s.len > 0) s else null,
        else => null,
    };
}

/// The response's `gen_ai_system` metadata (the provider system, such as
/// "ollama"), if it is a string.
fn systemOf(response: *const Message) ?[]const u8 {
    const value = response.getMetadata(metadata_key_gen_ai_system) orelse return null;
    return switch (value) {
        .string => |s| s,
        else => null,
    };
}

fn isBudgetError(err: ProcessError) bool {
    return switch (err) {
        error.SessionBudgetExceeded, error.GlobalBudgetExceeded, error.UnknownModel => true,
        else => false,
    };
}

/// Map a limiter error onto the Agent interface's closed error set. Budget
/// failures become `AgentError.Cancelled`, as the rate limiter and circuit
/// breaker report their rejections.
fn toAgentError(err: ProcessError) AgentError {
    return switch (err) {
        error.SessionBudgetExceeded, error.GlobalBudgetExceeded, error.UnknownModel => AgentError.Cancelled,
        else => |e| e,
    };
}

/// Budget limiter decorator - wraps an agent with budget enforcement
pub const BudgetLimiterDecorator = struct {
    allocator: Allocator,
    inner_agent: Agent,
    cost_tracker: *CostTracker,
    config: BudgetLimiterConfig,
    unknown_model_policy: UnknownModelPolicy,
    metrics_data: BudgetLimiterMetrics,
    last_failure: Diagnostics,
    mutex: agksync.Mutex,

    pub fn init(
        allocator: Allocator,
        inner_agent: Agent,
        cost_tracker: *CostTracker,
        config: BudgetLimiterConfig,
    ) !*BudgetLimiterDecorator {
        // Validate configuration
        try config.validate();

        const self = try allocator.create(BudgetLimiterDecorator);
        self.* = BudgetLimiterDecorator{
            .allocator = allocator,
            .inner_agent = inner_agent,
            .cost_tracker = cost_tracker,
            .config = config,
            .unknown_model_policy = config.resolvedUnknownModelPolicy(),
            .metrics_data = BudgetLimiterMetrics{},
            .last_failure = .{},
            .mutex = agksync.Mutex{},
        };
        return self;
    }

    pub fn agent(self: *BudgetLimiterDecorator) Agent {
        return Agent{
            .ptr = self,
            .vtable = &.{
                .name = nameImpl,
                .capabilities = capabilitiesImpl,
                .process = processImpl,
                .process_stream = processStreamImpl,
                .introspect = introspectImpl,
                .deinit = deinitImpl,
            },
        };
    }

    /// Get current metrics (thread-safe)
    pub fn metrics(self: *BudgetLimiterDecorator) BudgetLimiterMetrics {
        self.mutex.lock();
        defer self.mutex.unlock();
        return self.metrics_data.snapshot();
    }

    /// The most recent budget failure (thread-safe). Calls through `agent()`
    /// report budget failures as `AgentError.Cancelled`; this says which one,
    /// and for `error.UnknownModel`, which model. `err` is null if no call has
    /// failed on budget yet.
    pub fn lastFailure(self: *BudgetLimiterDecorator) Diagnostics {
        self.mutex.lock();
        defer self.mutex.unlock();
        return self.last_failure;
    }

    fn setLastFailure(self: *BudgetLimiterDecorator, failure: Diagnostics) void {
        self.mutex.lock();
        defer self.mutex.unlock();
        self.last_failure = failure;
    }

    /// Process a message with budget enforcement, returning typed errors.
    ///
    /// Checks the budgets, forwards the message, then records the cost of the
    /// response's usage metadata. Fails with:
    ///   - error.GlobalBudgetExceeded / error.SessionBudgetExceeded before the
    ///     call, when a hard limit is already reached
    ///   - error.UnknownModel after the call, under `UnknownModelPolicy.err`,
    ///     when the response's model has no known price. Its usage has been
    ///     recorded at the highest known rates and the response is freed.
    ///   - any AgentError from the wrapped agent
    ///
    /// On a budget error, `diagnostics` (if given) is filled in.
    pub fn processChecked(self: *BudgetLimiterDecorator, message: Message, diagnostics: ?*Diagnostics) ProcessError!Result {
        var failure: Diagnostics = .{};
        return self.processInner(message, &failure) catch |err| {
            if (isBudgetError(err)) {
                self.setLastFailure(failure);
                if (diagnostics) |d| d.* = failure;
            }
            return err;
        };
    }

    fn processInner(self: *BudgetLimiterDecorator, message: Message, failure: *Diagnostics) ProcessError!Result {
        const session_id = sessionIdOf(&message);

        // Check budget before processing
        try self.checkBudget(session_id, failure);

        // Process the message
        var result = try self.inner_agent.process(message);

        // Record cost after processing
        switch (result) {
            .ok => |*response| {
                self.recordResponseCost(session_id, response, failure) catch |err| {
                    response.deinit();
                    return err;
                };
            },
            .err => {},
        }
        return result;
    }

    /// Check if request would exceed budget
    fn checkBudget(self: *BudgetLimiterDecorator, session_id: []const u8, failure: *Diagnostics) ProcessError!void {
        self.mutex.lock();
        defer self.mutex.unlock();

        self.metrics_data.total_requests += 1;

        // Check global budget
        if (self.config.global_limit) |limit| {
            const global_cost = self.cost_tracker.getTotalCost(null, null) catch |err| {
                log.warn("Failed to read global cost: {s}", .{@errorName(err)});
                return AgentError.ProcessingFailed;
            };
            self.metrics_data.global_spend = global_cost;

            // Check hard limit
            if (global_cost >= limit) {
                self.metrics_data.rejected_requests += 1;
                log.warn("Global budget exceeded: ${d:.2} >= ${d:.2}", .{ global_cost, limit });
                if (!self.config.allow_overage) {
                    failure.set(error.GlobalBudgetExceeded, "");
                    return error.GlobalBudgetExceeded;
                }
            }

            // Check soft limit
            const soft_limit = limit * self.config.soft_limit_ratio;
            if (global_cost >= soft_limit and global_cost < limit) {
                self.metrics_data.soft_limit_warnings += 1;
                log.warn("Global budget approaching limit: ${d:.2} / ${d:.2} ({d:.1}%)", .{
                    global_cost,
                    limit,
                    (global_cost / limit) * 100.0,
                });
            }
        }

        // Check per-session budget
        if (self.config.per_session_limit) |limit| {
            const session_cost = self.cost_tracker.getSessionCost(session_id, null, null) catch |err| {
                log.warn("Failed to read session cost: {s}", .{@errorName(err)});
                return AgentError.ProcessingFailed;
            };

            // Check hard limit
            if (session_cost >= limit) {
                self.metrics_data.rejected_requests += 1;
                log.warn("Session budget exceeded: ${d:.2} >= ${d:.2} (session: {s})", .{
                    session_cost,
                    limit,
                    session_id,
                });
                if (!self.config.allow_overage) {
                    failure.set(error.SessionBudgetExceeded, "");
                    return error.SessionBudgetExceeded;
                }
            }

            // Check soft limit
            const soft_limit = limit * self.config.soft_limit_ratio;
            if (session_cost >= soft_limit and session_cost < limit) {
                self.metrics_data.soft_limit_warnings += 1;
                log.warn("Session budget approaching limit: ${d:.2} / ${d:.2} ({d:.1}%) (session: {s})", .{
                    session_cost,
                    limit,
                    (session_cost / limit) * 100.0,
                    session_id,
                });
            }
        }

        // Budget check passed
        self.metrics_data.allowed_requests += 1;
    }

    /// Record the cost of a response's token usage.
    ///
    /// Usage is read through `usageFromMessage`, which accepts every adapter's
    /// key convention and any JSON number type. Before #1131 the limiter only
    /// checked budgets and never recorded anything, so hard caps never fired.
    /// The model ID comes from the response's `model` metadata, then
    /// `config.model`, then "unknown".
    ///
    /// The rates are the first that apply (#1148):
    ///   1. explicit user rates for the model (`ModelPricing.userRates`, set
    ///      with `tracker.pricing().setRates(...)`)
    ///   2. $0 for a free response (`models.isFree`: its `gen_ai_system` is
    ///      "ollama" or "ollama_chat", or its model is a LiteLLM "ollama/" or
    ///      "ollama_chat/" route), which is never an unknown model
    ///   3. the built-in price table
    ///   4. `unknown_model_policy`
    ///
    /// Returns error.UnknownModel, after recording, under
    /// `UnknownModelPolicy.err` when the model has no known price, and sets
    /// `failure`. Other recording failures are logged and the call proceeds,
    /// as in the Go and Python references.
    fn recordResponseCost(
        self: *BudgetLimiterDecorator,
        session_id: []const u8,
        response: *const Message,
        failure: *Diagnostics,
    ) error{UnknownModel}!void {
        const usage = usage_mod.usageFromMessage(response) orelse {
            log.debug("No usage metadata in response, skipping cost recording", .{});
            return;
        };

        const model = modelOf(response) orelse self.config.model orelse "unknown";
        const policy = self.unknown_model_policy;

        const pricing = self.cost_tracker.pricing();
        const known: ?models.ModelRates = blk: {
            if (pricing.userRates(model)) |r| break :blk r;
            if (models.isFree(systemOf(response), model)) break :blk models.free_rates;
            break :blk pricing.rates(model);
        };
        const model_rates = known orelse switch (policy) {
            .err, .max_known_price => pricing.maxRates(),
            .default_price => pricing.defaultRates(),
        };
        if (known == null and policy != .err) {
            log.warn("Unknown model '{s}', recording cost with {s} pricing", .{ model, policy.toString() });
        }

        const cost = self.cost_tracker.recordUsageAt(
            session_id,
            self.inner_agent.name(),
            model,
            usage,
            model_rates,
            if (known == null) policy else null,
        ) catch |err| {
            log.warn("Failed to record cost: {s}", .{@errorName(err)});
            return;
        };
        cost.destroy();

        if (known == null and policy == .err) {
            failure.set(error.UnknownModel, model);
            return error.UnknownModel;
        }
    }

    // VTable implementations
    fn nameImpl(ptr: *anyopaque) []const u8 {
        const self: *BudgetLimiterDecorator = @ptrCast(@alignCast(ptr));
        return self.inner_agent.name();
    }

    fn capabilitiesImpl(ptr: *anyopaque, allocator: Allocator) Allocator.Error![]const []const u8 {
        const self: *BudgetLimiterDecorator = @ptrCast(@alignCast(ptr));
        return self.inner_agent.capabilities(allocator);
    }

    fn processImpl(ptr: *anyopaque, message: Message) AgentError!Result {
        const self: *BudgetLimiterDecorator = @ptrCast(@alignCast(ptr));
        return self.processChecked(message, null) catch |err| toAgentError(err);
    }

    /// Streams through the wrapped agent, recording the cost of every streamed
    /// message that carries usage metadata. A budget rejection before the
    /// stream returns `AgentError.Cancelled`. Under `UnknownModelPolicy.err`,
    /// a streamed message from an unpriced model is recorded at the highest
    /// known rates and still delivered, and the stream then ends with
    /// `on_error(AgentError.Cancelled)` instead of `on_complete`.
    ///
    /// Messages are recorded as the wrapped agent delivers them, which every
    /// agenkit agent does before `processStream` returns.
    fn processStreamImpl(
        ptr: *anyopaque,
        message: Message,
        callbacks: StreamCallbacks,
    ) AgentError!void {
        const self: *BudgetLimiterDecorator = @ptrCast(@alignCast(ptr));
        const session_id = sessionIdOf(&message);

        // Check budget before processing
        var failure: Diagnostics = .{};
        self.checkBudget(session_id, &failure) catch |err| {
            if (isBudgetError(err)) self.setLastFailure(failure);
            return toAgentError(err);
        };

        // Process the message with streaming, recording usage as it arrives
        var recorder = StreamRecorder{ .limiter = self, .session_id = session_id, .inner = callbacks };
        defer if (recorder.failure.err != null) self.setLastFailure(recorder.failure);
        return self.inner_agent.processStream(message, recorder.callbacks());
    }

    fn introspectImpl(ptr: *anyopaque, allocator: Allocator) Allocator.Error!IntrospectionResult {
        const self: *BudgetLimiterDecorator = @ptrCast(@alignCast(ptr));
        return self.inner_agent.introspect(allocator);
    }

    fn deinitImpl(ptr: *anyopaque) void {
        const self: *BudgetLimiterDecorator = @ptrCast(@alignCast(ptr));
        self.inner_agent.deinit();
    }

    pub fn deinit(self: *BudgetLimiterDecorator) void {
        self.allocator.destroy(self);
    }
};

/// Stream callbacks that record usage, then forward to the caller's callbacks.
const StreamRecorder = struct {
    limiter: *BudgetLimiterDecorator,
    session_id: []const u8,
    inner: StreamCallbacks,
    failure: Diagnostics = .{},

    fn callbacks(self: *StreamRecorder) StreamCallbacks {
        return .{
            .ptr = self,
            .on_message_fn = onMessage,
            .on_error_fn = onError,
            .on_complete_fn = onComplete,
        };
    }

    fn onMessage(ptr: *anyopaque, msg: Message) void {
        const self: *StreamRecorder = @ptrCast(@alignCast(ptr));
        // error.UnknownModel has set self.failure; it is reported on completion.
        self.limiter.recordResponseCost(self.session_id, &msg, &self.failure) catch {};
        self.inner.onMessage(msg);
    }

    fn onError(ptr: *anyopaque, err: AgentError) void {
        const self: *StreamRecorder = @ptrCast(@alignCast(ptr));
        self.inner.onError(err);
    }

    fn onComplete(ptr: *anyopaque) void {
        const self: *StreamRecorder = @ptrCast(@alignCast(ptr));
        if (self.failure.err != null) {
            self.inner.onError(AgentError.Cancelled);
            return;
        }
        self.inner.onComplete();
    }
};

// Tests
const testing = std.testing;
const createDefaultIntrospectionResult = @import("../../introspection.zig").createDefaultIntrospectionResult;
const AnthropicLLM = @import("../../adapter/anthropic.zig").AnthropicLLM;
const BedrockLLM = @import("../../adapter/bedrock.zig").BedrockLLM;
const GeminiLLM = @import("../../adapter/gemini.zig").GeminiLLM;
const LiteLLMLLM = @import("../../adapter/litellm.zig").LiteLLMLLM;
const OllamaLLM = @import("../../adapter/ollama.zig").OllamaLLM;
const OpenAILLM = @import("../../adapter/openai.zig").OpenAILLM;

test "BudgetLimiterConfig validation" {
    const valid_config = BudgetLimiterConfig{
        .per_session_limit = 10.0,
        .global_limit = 100.0,
        .soft_limit_ratio = 0.8,
    };
    try valid_config.validate();

    // Invalid per_session_limit
    const invalid_session = BudgetLimiterConfig{
        .per_session_limit = -1.0,
    };
    try testing.expectError(error.InvalidConfig, invalid_session.validate());

    // Invalid global_limit
    const invalid_global = BudgetLimiterConfig{
        .global_limit = 0.0,
    };
    try testing.expectError(error.InvalidConfig, invalid_global.validate());

    // Invalid soft_limit_ratio
    const invalid_ratio = BudgetLimiterConfig{
        .soft_limit_ratio = 1.5,
    };
    try testing.expectError(error.InvalidConfig, invalid_ratio.validate());
}

test "BudgetLimiterConfig default unknown model policy" {
    // A hard cap must not silently price an unknown model at near zero.
    try testing.expectEqual(UnknownModelPolicy.err, (BudgetLimiterConfig{}).resolvedUnknownModelPolicy());
    try testing.expectEqual(UnknownModelPolicy.default_price, (BudgetLimiterConfig{ .allow_overage = true }).resolvedUnknownModelPolicy());
    try testing.expectEqual(UnknownModelPolicy.max_known_price, (BudgetLimiterConfig{
        .unknown_model_policy = .max_known_price,
    }).resolvedUnknownModelPolicy());
}

test "BudgetLimiterMetrics snapshot" {
    var metrics = BudgetLimiterMetrics{
        .total_requests = 100,
        .allowed_requests = 80,
        .rejected_requests = 20,
        .soft_limit_warnings = 10,
        .global_spend = 150.50,
    };

    const snap = metrics.snapshot();
    try testing.expectEqual(@as(u64, 100), snap.total_requests);
    try testing.expectEqual(@as(u64, 80), snap.allowed_requests);
    try testing.expectEqual(@as(u64, 20), snap.rejected_requests);
    try testing.expectEqual(@as(u64, 10), snap.soft_limit_warnings);
    try testing.expectEqual(@as(f64, 150.50), snap.global_spend);
}

test "BudgetLimiterMetrics rejectionRate" {
    var metrics = BudgetLimiterMetrics{
        .total_requests = 100,
        .rejected_requests = 20,
    };

    const rate = metrics.rejectionRate().?;
    try testing.expectApproxEqAbs(@as(f64, 20.0), rate, 0.01);

    // No requests
    var empty_metrics = BudgetLimiterMetrics{};
    try testing.expectEqual(@as(?f64, null), empty_metrics.rejectionRate());
}

/// The usage an LLM adapter stores on its response message.
const UsageShape = union(enum) {
    /// The provider's raw usage JSON, stored the way the adapters store it:
    /// parsed, then copied with `cloneUsageValue`.
    provider_json: []const u8,
    /// Values already decoded, e.g. floats after a remote JSON round-trip.
    values: []const struct { []const u8, std.json.Value },
    none,
};

/// A test agent that answers every message with a fixed model and usage, the
/// shape an LLM adapter puts in response metadata.
const UsageAgent = struct {
    allocator: Allocator,
    model: ?[]const u8,
    usage: UsageShape,
    /// The `gen_ai_system` metadata to stamp, as `ollama.zig` does.
    system: ?[]const u8 = null,
    calls: usize = 0,

    fn agent(self: *UsageAgent) Agent {
        return .{
            .ptr = self,
            .vtable = &.{
                .name = name,
                .capabilities = capabilities,
                .process = process,
                .process_stream = processStream,
                .introspect = introspect,
                .deinit = deinitAgent,
            },
        };
    }

    fn response(self: *UsageAgent) !Message {
        var msg = try Message.withText(self.allocator, .assistant, "ok");
        errdefer msg.deinit();
        if (self.model) |m| try msg.setMetadata("model", .{ .string = m });
        if (self.system) |s| try msg.setMetadata(metadata_key_gen_ai_system, .{ .string = s });
        switch (self.usage) {
            .provider_json => |body| {
                const parsed = try std.json.parseFromSlice(std.json.Value, self.allocator, body, .{});
                defer parsed.deinit();
                const owned = (try usage_mod.cloneUsageValue(self.allocator, parsed.value)).?;
                try msg.setMetadata("usage", owned);
            },
            .values => |pairs| {
                var obj = std.json.ObjectMap.empty;
                for (pairs) |pair| try obj.put(self.allocator, pair[0], pair[1]);
                try msg.setMetadata("usage", .{ .object = obj });
            },
            .none => {},
        }
        return msg;
    }

    fn name(_: *anyopaque) []const u8 {
        return "usage-agent";
    }

    fn capabilities(_: *anyopaque, allocator: Allocator) Allocator.Error![]const []const u8 {
        return allocator.alloc([]const u8, 0);
    }

    fn process(ptr: *anyopaque, _: Message) AgentError!Result {
        const self: *UsageAgent = @ptrCast(@alignCast(ptr));
        self.calls += 1;
        const msg = self.response() catch return AgentError.ProcessingFailed;
        return .{ .ok = msg };
    }

    /// Streams a text chunk, then a final chunk carrying the usage.
    fn processStream(ptr: *anyopaque, _: Message, callbacks: StreamCallbacks) AgentError!void {
        const self: *UsageAgent = @ptrCast(@alignCast(ptr));
        self.calls += 1;
        var chunk = Message.withText(self.allocator, .assistant, "partial") catch return AgentError.ProcessingFailed;
        callbacks.onMessage(chunk);
        chunk.deinit();
        var last = self.response() catch return AgentError.ProcessingFailed;
        callbacks.onMessage(last);
        last.deinit();
        callbacks.onComplete();
    }

    fn introspect(ptr: *anyopaque, allocator: Allocator) Allocator.Error!IntrospectionResult {
        _ = ptr;
        return createDefaultIntrospectionResult(allocator, "usage-agent", &.{});
    }

    fn deinitAgent(_: *anyopaque) void {}
};

/// A tracker, a UsageAgent and a limiter around it; `deinit` frees all three.
const Harness = struct {
    tracker: CostTracker,
    inner: UsageAgent,
    limiter: *BudgetLimiterDecorator,

    fn init(self: *Harness, model: ?[]const u8, usage: UsageShape, config: BudgetLimiterConfig) !void {
        self.tracker = try CostTracker.init(testing.allocator, null);
        errdefer self.tracker.deinit();
        self.inner = .{ .allocator = testing.allocator, .model = model, .usage = usage };
        self.limiter = try BudgetLimiterDecorator.init(testing.allocator, self.inner.agent(), &self.tracker, config);
    }

    fn deinit(self: *Harness) void {
        self.limiter.deinit();
        self.tracker.deinit();
    }

    /// One call through the typed entry point; frees the response.
    fn call(self: *Harness, diagnostics: ?*Diagnostics) ProcessError!void {
        var request = Message.withText(testing.allocator, .user, "hi") catch return AgentError.ProcessingFailed;
        defer request.deinit();
        var result = try self.limiter.processChecked(request, diagnostics);
        switch (result) {
            .ok => |*msg| msg.deinit(),
            .err => |e| return e,
        }
    }

    fn globalCost(self: *Harness) !f64 {
        return self.tracker.getTotalCost(null, null);
    }
};

fn expectCost(expected: f64, actual: f64) !void {
    testing.expectApproxEqAbs(expected, actual, 1e-9) catch |err| {
        std.debug.print("recorded ${d:.4}, want ${d:.4}\n", .{ actual, expected });
        return err;
    };
}

// Every Zig adapter's real usage shape: key names and value types as each
// adapter stores them on its response (see the adapter's parseResponse), and
// the `model` it sets. Before #1131 the limiter recorded nothing for any of
// them.
test "BudgetLimiter records cost for every adapter usage shape" {
    const cases = [_]struct { adapter: []const u8, model: []const u8, usage: UsageShape, want: f64 }{
        .{
            // bedrock.zig: InvokeModel returns the Anthropic Messages body;
            // model is the configured model ID (an inference profile here).
            .adapter = "bedrock",
            .model = "us.anthropic.claude-sonnet-5",
            .usage = .{ .provider_json =
            \\{"input_tokens":1000000,"output_tokens":1000000,
            \\"cache_read_input_tokens":1000000,"cache_creation_input_tokens":1000000}
            },
            .want = 2.00 + 10.00 + 0.20 + 2.50,
        },
        .{
            // anthropic.zig: input_tokens/output_tokens.
            .adapter = "anthropic",
            .model = "claude-sonnet-5",
            .usage = .{ .provider_json =
            \\{"input_tokens":1000000,"output_tokens":1000000,
            \\"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"service_tier":"standard"}
            },
            .want = 12.00,
        },
        .{
            // gemini.zig: usageMetadata, camelCase.
            .adapter = "gemini",
            .model = "gemini-pro",
            .usage = .{ .provider_json =
            \\{"promptTokenCount":1000000,"candidatesTokenCount":1000000,"totalTokenCount":2000000}
            },
            .want = 2.00,
        },
        .{
            // openai.zig: prompt_tokens/completion_tokens/total_tokens.
            .adapter = "openai",
            .model = "gpt-4o",
            .usage = .{ .provider_json =
            \\{"prompt_tokens":1000000,"completion_tokens":1000000,"total_tokens":2000000,
            \\"prompt_tokens_details":{"cached_tokens":0}}
            },
            .want = 12.50,
        },
        .{
            // An OpenAI-compatible API reporting the dated model it served:
            // priced as gpt-4o, not an unknown model.
            .adapter = "openai (dated served model)",
            .model = "gpt-4o-2024-08-06",
            .usage = .{ .provider_json =
            \\{"prompt_tokens":1000000,"completion_tokens":1000000,"total_tokens":2000000}
            },
            .want = 12.50,
        },
        .{
            // litellm.zig: OpenAI-compatible usage.
            .adapter = "litellm",
            .model = "gpt-3.5-turbo",
            .usage = .{ .provider_json =
            \\{"prompt_tokens":1000000,"completion_tokens":1000000,"total_tokens":2000000}
            },
            .want = 2.00,
        },
        .{
            // A remote agent's metadata after a JSON round-trip: floats.
            .adapter = "remote (floats)",
            .model = "us.anthropic.claude-sonnet-5",
            .usage = .{ .values = &.{
                .{ "prompt_tokens", .{ .float = 1e6 } },
                .{ "completion_tokens", .{ .float = 1e6 } },
            } },
            .want = 12.00,
        },
    };

    for (cases) |case| {
        var h: Harness = undefined;
        try h.init(case.model, case.usage, .{ .global_limit = 1000.0 });
        defer h.deinit();

        h.call(null) catch |err| {
            std.debug.print("adapter {s}: {s}\n", .{ case.adapter, @errorName(err) });
            return err;
        };
        expectCost(case.want, try h.globalCost()) catch |err| {
            std.debug.print("adapter {s}\n", .{case.adapter});
            return err;
        };
    }
}

// The reproduction from #1131: Bedrock usage on an inference-profile model ID
// under a $0.50 hard global budget. Before the fix nothing was recorded and no
// call ever failed.
test "BudgetLimiter #1131 reproduction: hard global cap fires" {
    var h: Harness = undefined;
    try h.init("us.anthropic.claude-sonnet-5", .{ .provider_json =
        \\{"input_tokens":1000000,"output_tokens":1000000}
    }, .{ .global_limit = 0.50 });
    defer h.deinit();

    try h.call(null);
    try expectCost(12.00, try h.globalCost());

    var diagnostics: Diagnostics = .{};
    try testing.expectError(error.GlobalBudgetExceeded, h.call(&diagnostics));
    try testing.expectEqual(@as(?BudgetError, error.GlobalBudgetExceeded), diagnostics.err);
    try testing.expectEqual(@as(usize, 1), h.inner.calls);

    // Through the Agent interface the rejection is AgentError.Cancelled, and
    // lastFailure() says why.
    var request = try Message.withText(testing.allocator, .user, "3");
    defer request.deinit();
    try testing.expectError(AgentError.Cancelled, h.limiter.agent().process(request));
    try testing.expectEqual(@as(?BudgetError, error.GlobalBudgetExceeded), h.limiter.lastFailure().err);
    try testing.expectEqual(@as(usize, 1), h.inner.calls);
}

test "BudgetLimiter #1131 reproduction: hard session cap fires" {
    var h: Harness = undefined;
    try h.init("claude-sonnet-5", .{ .provider_json =
        \\{"input_tokens":1000000,"output_tokens":1000000}
    }, .{ .per_session_limit = 0.50 });
    defer h.deinit();

    try h.call(null);
    try expectCost(12.00, try h.tracker.getSessionCost("default", null, null));
    try testing.expectError(error.SessionBudgetExceeded, h.call(null));
}

test "BudgetLimiter unknown model under a hard cap fails and records conservatively" {
    var h: Harness = undefined;
    try h.init("meta.llama3-1-70b-instruct-v1:0", .{ .provider_json =
        \\{"prompt_tokens":1000000,"completion_tokens":0}
    }, .{ .global_limit = 100.0 });
    defer h.deinit();

    // testing.allocator also checks that the dropped response was freed.
    var diagnostics: Diagnostics = .{};
    try testing.expectError(error.UnknownModel, h.call(&diagnostics));
    try testing.expectEqualStrings("meta.llama3-1-70b-instruct-v1:0", diagnostics.unknownModel().?);

    // Recorded at the highest known input rate ($15/M), not the $0.01/M default.
    try expectCost(15.00, try h.globalCost());

    const costs = try h.tracker.storage.query(null, null, null, null);
    defer testing.allocator.free(costs);
    try testing.expectEqual(@as(?UnknownModelPolicy, .err), costs[0].unknown_model_policy);

    // Through the Agent interface: Cancelled, with the model in lastFailure().
    var request = try Message.withText(testing.allocator, .user, "hi");
    defer request.deinit();
    try testing.expectError(AgentError.Cancelled, h.limiter.agent().process(request));
    const last = h.limiter.lastFailure();
    try testing.expectEqualStrings("meta.llama3-1-70b-instruct-v1:0", last.unknownModel().?);
}

test "BudgetLimiter unknown model policies" {
    const cases = [_]struct { name: []const u8, config: BudgetLimiterConfig, want: f64 }{
        .{
            .name = "hard cap, explicit default_price",
            .config = .{ .global_limit = 100.0, .unknown_model_policy = .default_price },
            .want = 0.01,
        },
        .{
            .name = "allow_overage defaults to default_price (the pre-#1131 price)",
            .config = .{ .global_limit = 100.0, .allow_overage = true },
            .want = 0.01,
        },
        .{
            .name = "max_known_price",
            .config = .{ .global_limit = 100.0, .allow_overage = true, .unknown_model_policy = .max_known_price },
            .want = 15.00,
        },
        .{
            .name = "hard cap, explicit max_known_price",
            .config = .{ .global_limit = 100.0, .unknown_model_policy = .max_known_price },
            .want = 15.00,
        },
    };

    for (cases) |case| {
        var h: Harness = undefined;
        try h.init("local-model", .{ .provider_json =
            \\{"prompt_tokens":1000000}
        }, case.config);
        defer h.deinit();

        h.call(null) catch |err| {
            std.debug.print("{s}: {s}\n", .{ case.name, @errorName(err) });
            return err;
        };
        expectCost(case.want, try h.globalCost()) catch |err| {
            std.debug.print("{s}\n", .{case.name});
            return err;
        };
    }
}

test "BudgetLimiter pricing a model clears the unknown model error" {
    var h: Harness = undefined;
    try h.init("local-model", .{ .provider_json =
        \\{"prompt_tokens":1000000}
    }, .{ .global_limit = 100.0 });
    defer h.deinit();

    try h.tracker.pricing().setRates("local-model", .{}); // a free local model
    try h.call(null);
    try expectCost(0.0, try h.globalCost());
}

test "BudgetLimiter model falls back to config.model, then unknown" {
    {
        var h: Harness = undefined;
        try h.init(null, .{ .provider_json =
            \\{"input_tokens":1000000,"output_tokens":1000000}
        }, .{ .global_limit = 100.0, .model = "claude-sonnet-5" });
        defer h.deinit();

        try h.call(null);
        try expectCost(12.00, try h.globalCost());
    }
    {
        var h: Harness = undefined;
        try h.init(null, .{ .provider_json =
            \\{"input_tokens":1000000,"output_tokens":1000000}
        }, .{ .global_limit = 100.0 });
        defer h.deinit();

        var diagnostics: Diagnostics = .{};
        try testing.expectError(error.UnknownModel, h.call(&diagnostics));
        try testing.expectEqualStrings("unknown", diagnostics.unknownModel().?);
    }
}

test "BudgetLimiter without usage metadata records nothing" {
    // Unchanged from before #1131: nothing to price, even for an unknown model.
    var h: Harness = undefined;
    try h.init("local-model", .none, .{ .global_limit = 0.50 });
    defer h.deinit();

    try h.call(null);
    try h.call(null);
    try expectCost(0.0, try h.globalCost());
}

/// Collects what a stream delivered.
const StreamSink = struct {
    messages: usize = 0,
    completed: bool = false,
    err: ?AgentError = null,

    fn callbacks(self: *StreamSink) StreamCallbacks {
        return .{
            .ptr = self,
            .on_message_fn = struct {
                fn f(ptr: *anyopaque, _: Message) void {
                    const s: *StreamSink = @ptrCast(@alignCast(ptr));
                    s.messages += 1;
                }
            }.f,
            .on_error_fn = struct {
                fn f(ptr: *anyopaque, err: AgentError) void {
                    const s: *StreamSink = @ptrCast(@alignCast(ptr));
                    s.err = err;
                }
            }.f,
            .on_complete_fn = struct {
                fn f(ptr: *anyopaque) void {
                    const s: *StreamSink = @ptrCast(@alignCast(ptr));
                    s.completed = true;
                }
            }.f,
        };
    }
};

test "BudgetLimiter records streamed usage" {
    var h: Harness = undefined;
    try h.init("us.anthropic.claude-sonnet-5", .{ .provider_json =
        \\{"input_tokens":1000000,"output_tokens":1000000}
    }, .{ .global_limit = 0.50 });
    defer h.deinit();

    var request = try Message.withText(testing.allocator, .user, "hi");
    defer request.deinit();

    var sink: StreamSink = .{};
    try h.limiter.agent().processStream(request, sink.callbacks());
    try testing.expectEqual(@as(usize, 2), sink.messages);
    try testing.expect(sink.completed);
    try expectCost(12.00, try h.globalCost());

    // The cap now fires for the next stream.
    var second: StreamSink = .{};
    try testing.expectError(AgentError.Cancelled, h.limiter.agent().processStream(request, second.callbacks()));
    try testing.expectEqual(@as(usize, 0), second.messages);
    try testing.expectEqual(@as(?BudgetError, error.GlobalBudgetExceeded), h.limiter.lastFailure().err);
}

test "BudgetLimiter stream from an unknown model ends in an error" {
    var h: Harness = undefined;
    try h.init("meta.llama3-1-70b-instruct-v1:0", .{ .provider_json =
        \\{"prompt_tokens":1000000}
    }, .{ .global_limit = 100.0 });
    defer h.deinit();

    var request = try Message.withText(testing.allocator, .user, "hi");
    defer request.deinit();

    var sink: StreamSink = .{};
    try h.limiter.agent().processStream(request, sink.callbacks());
    try testing.expectEqual(@as(usize, 2), sink.messages);
    try testing.expect(!sink.completed);
    try testing.expectEqual(@as(?AgentError, AgentError.Cancelled), sink.err);
    try testing.expectEqualStrings("meta.llama3-1-70b-instruct-v1:0", h.limiter.lastFailure().unknownModel().?);
    try expectCost(15.00, try h.globalCost());
}

// #1148: a hard cap (the error policy) failed every call to a local model,
// and recorded a charge for a call that cost nothing.
test "BudgetLimiter free systems record $0 and never raise under a hard cap" {
    const cases = [_]struct { name: []const u8, model: []const u8, system: ?[]const u8 }{
        // ollama.zig: its default model, with the system it stamps.
        .{ .name = "ollama default", .model = OllamaLLM.default_model, .system = OllamaLLM.gen_ai_system },
        .{ .name = "ollama, system in another case", .model = "mistral", .system = "Ollama" },
        // LiteLLM's Ollama chat route, as its system, with a bare model ID.
        .{ .name = "ollama_chat system, bare model", .model = "llama2", .system = "ollama_chat" },
        // litellm.zig: LiteLLM's Ollama routes, with no system key.
        .{ .name = "litellm ollama/", .model = "ollama/llama2", .system = null },
        .{ .name = "litellm ollama_chat/", .model = "ollama_chat/llama3.3", .system = null },
    };

    // Every case is checked, so a failure names all of them.
    var failures: usize = 0;
    cases: for (cases) |case| {
        var h: Harness = undefined;
        // $0.50 caps, which the usage would exceed if it were priced.
        try h.init(case.model, .{ .provider_json =
            \\{"prompt_tokens":1000000,"completion_tokens":2000000}
        }, .{ .global_limit = 0.50, .per_session_limit = 0.50, .unknown_model_policy = .err });
        defer h.deinit();
        h.inner.system = case.system;

        // A second call shows the cap was not reached.
        for (0..2) |_| {
            h.call(null) catch |err| {
                std.debug.print("{s}: {s}\n", .{ case.name, @errorName(err) });
                failures += 1;
                continue :cases;
            };
        }
        expectCost(0.0, try h.globalCost()) catch |err| {
            std.debug.print("{s}\n", .{case.name});
            return err;
        };
        try testing.expect(h.limiter.lastFailure().err == null);

        // The tokens are still recorded; only the cost is 0.
        const costs = try h.tracker.storage.query(null, null, null, null);
        defer testing.allocator.free(costs);
        try testing.expectEqual(@as(usize, 2), costs.len);
        try testing.expectEqual(@as(usize, 1_000_000), costs[0].input_tokens);
        try testing.expectEqual(@as(usize, 2_000_000), costs[0].output_tokens);
        try testing.expectEqualStrings(case.model, costs[0].model);
        try testing.expectEqual(@as(?UnknownModelPolicy, null), costs[0].unknown_model_policy);
    }
    try testing.expectEqual(@as(usize, 0), failures);
}

// Precedence: explicit user rates, then the free rule, then the built-in
// table, then the unknown-model policy. A user who prices a local model (to
// charge for GPU time, say) is charged those rates.
test "BudgetLimiter explicit rates win over a free system" {
    const cases = [_]struct { name: []const u8, model: []const u8, system: ?[]const u8, rates_for: []const u8 }{
        .{ .name = "ollama system", .model = "llama2", .system = OllamaLLM.gen_ai_system, .rates_for = "llama2" },
        .{ .name = "litellm ollama/ route", .model = "ollama/llama2", .system = null, .rates_for = "ollama/llama2" },
        // Matched after normalization, as built-in rates are.
        .{ .name = "normalized ID", .model = "llama2-20250101", .system = OllamaLLM.gen_ai_system, .rates_for = "llama2" },
    };

    for (cases) |case| {
        var h: Harness = undefined;
        try h.init(case.model, .{ .provider_json =
            \\{"prompt_tokens":1000000,"completion_tokens":1000000}
        }, .{ .global_limit = 100.0, .unknown_model_policy = .err });
        defer h.deinit();
        h.inner.system = case.system;

        try h.tracker.pricing().setRates(case.rates_for, .{ .input = 5.00, .output = 7.00 });
        h.call(null) catch |err| {
            std.debug.print("{s}: {s}\n", .{ case.name, @errorName(err) });
            return err;
        };
        expectCost(12.00, try h.globalCost()) catch |err| {
            std.debug.print("{s}\n", .{case.name});
            return err;
        };
    }
}

test "BudgetLimiter free system beats the built-in table" {
    // "gpt-4o" is in the built-in table at $2.50/M input, but a response
    // from an Ollama server that happens to serve a model of that name is
    // free: built-in rates rank below the free rule.
    var h: Harness = undefined;
    try h.init("gpt-4o", .{ .provider_json =
        \\{"prompt_tokens":1000000}
    }, .{ .global_limit = 100.0 });
    defer h.deinit();
    h.inner.system = OllamaLLM.gen_ai_system;

    try h.call(null);
    try expectCost(0.0, try h.globalCost());
}

test "BudgetLimiter LiteLLM Ollama route is free whatever model the proxy reports" {
    // litellm.zig stamps its route's provider as gen_ai_system, so the
    // response is free even when its model carries no "ollama/" prefix.
    for ([_][]const u8{ "ollama/llama2", "ollama_chat/llama3.3" }) |route| {
        const litellm = try LiteLLMLLM.init(testing.allocator, "k", route, "");
        defer litellm.deinit();

        var h: Harness = undefined;
        try h.init("llama2", .{ .provider_json =
            \\{"prompt_tokens":1000000,"completion_tokens":1000000}
        }, .{ .global_limit = 0.50, .unknown_model_policy = .err });
        defer h.deinit();
        h.inner.system = litellm.genAiSystem();

        h.call(null) catch |err| {
            std.debug.print("{s}: {s}\n", .{ route, @errorName(err) });
            return err;
        };
        try expectCost(0.0, try h.globalCost());
    }
}

test "BudgetLimiter streamed free responses complete normally" {
    var h: Harness = undefined;
    try h.init("ollama/llama2", .{ .provider_json =
        \\{"prompt_tokens":1000000,"completion_tokens":1000000}
    }, .{ .global_limit = 0.50 });
    defer h.deinit();

    var request = try Message.withText(testing.allocator, .user, "hi");
    defer request.deinit();

    var sink: StreamSink = .{};
    try h.limiter.agent().processStream(request, sink.callbacks());
    try testing.expectEqual(@as(usize, 2), sink.messages);
    try testing.expect(sink.completed);
    try testing.expectEqual(@as(?AgentError, null), sink.err);
    try expectCost(0.0, try h.globalCost());
}

// Negative control for #1148: only the free systems and routes are free. An
// unknown cloud model, or a local model name with no Ollama marker, still
// fails under a hard cap and is recorded at the highest known rates.
test "BudgetLimiter unknown cloud model still raises under a hard cap" {
    const cases = [_]struct { model: []const u8, system: ?[]const u8 }{
        .{ .model = "gpt-7-unreleased", .system = "openai" },
        .{ .model = "llama2", .system = null },
        .{ .model = "llama2", .system = "vllm" },
        .{ .model = "openai/ollama", .system = null },
    };

    for (cases) |case| {
        var h: Harness = undefined;
        try h.init(case.model, .{ .provider_json =
            \\{"prompt_tokens":1000000}
        }, .{ .global_limit = 100.0, .unknown_model_policy = .err });
        defer h.deinit();
        h.inner.system = case.system;

        var diagnostics: Diagnostics = .{};
        testing.expectError(error.UnknownModel, h.call(&diagnostics)) catch |err| {
            std.debug.print("{s} ({?s})\n", .{ case.model, case.system });
            return err;
        };
        try testing.expectEqualStrings(case.model, diagnostics.unknownModel().?);
        try expectCost(15.00, try h.globalCost());
    }
}

// #1149 guard: every adapter's default model must price under a hard cap with
// the error policy (or be free, per #1148). Since #1131 a hard cap rejects an
// unpriced default outright, so a default that drifts out of the price table
// fails every call. Each adapter is constructed with an empty model name.
// openai_compatible.zig is not listed: it has no default model.
test "BudgetLimiter every adapter's default model is priced or free" {
    const a = testing.allocator;

    const anthropic = try AnthropicLLM.init(a, "test-key", "");
    defer anthropic.deinit();
    const bedrock = try BedrockLLM.init(a, "test-key-id", "test-secret", "", "us-east-1");
    defer bedrock.deinit();
    const openai = try OpenAILLM.init(a, "sk-test", "");
    defer openai.deinit();
    const gemini = try GeminiLLM.init(a, "test-key", "");
    defer gemini.deinit();
    const litellm = try LiteLLMLLM.init(a, "test-key", "", "");
    defer litellm.deinit();
    const ollama = try OllamaLLM.init(a, "", "");
    defer ollama.deinit();

    const cases = [_]struct { adapter: []const u8, model: []const u8, system: ?[]const u8, want_model: []const u8, want: f64 }{
        .{ .adapter = "anthropic", .model = anthropic.asLLM().model(), .system = null, .want_model = "claude-sonnet-5-5", .want = 2.00 + 10.00 },
        .{ .adapter = "bedrock", .model = bedrock.asLLM().model(), .system = null, .want_model = "us.anthropic.claude-sonnet-5-5", .want = 2.00 + 10.00 },
        .{ .adapter = "openai", .model = openai.asLLM().model(), .system = null, .want_model = "gpt-6-luna", .want = 0.10 + 0.50 },
        .{ .adapter = "gemini", .model = gemini.asLLM().model(), .system = null, .want_model = "gemini-3.6-flash", .want = 1.50 + 7.50 },
        .{ .adapter = "litellm", .model = litellm.asLLM().model(), .system = litellm.genAiSystem(), .want_model = "gpt-6-luna", .want = 0.10 + 0.50 },
        .{ .adapter = "ollama", .model = ollama.asLLM().model(), .system = OllamaLLM.gen_ai_system, .want_model = "llama2", .want = 0.0 },
    };

    // Every adapter is checked, so a failure names all the bad defaults.
    var failures: usize = 0;
    for (cases) |case| {
        var h: Harness = undefined;
        try h.init(case.model, .{ .provider_json =
            \\{"prompt_tokens":1000000,"completion_tokens":1000000}
        }, .{ .global_limit = 1000.0, .unknown_model_policy = .err });
        defer h.deinit();
        h.inner.system = case.system;

        h.call(null) catch |err| {
            std.debug.print("adapter {s}: default model '{s}' failed under a hard cap: {s}\n", .{ case.adapter, case.model, @errorName(err) });
            failures += 1;
            continue;
        };
        if (!std.mem.eql(u8, case.want_model, case.model)) {
            std.debug.print("adapter {s}: default model '{s}', want '{s}'\n", .{ case.adapter, case.model, case.want_model });
            failures += 1;
            continue;
        }
        const got = try h.globalCost();
        if (@abs(got - case.want) > 1e-9) {
            std.debug.print("adapter {s}: default model '{s}' recorded ${d:.4}, want ${d:.4}\n", .{ case.adapter, case.model, got, case.want });
            failures += 1;
        }
    }
    try testing.expectEqual(@as(usize, 0), failures);
}

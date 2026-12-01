package budget

import (
	"context"
	"errors"
	"fmt"
	"log"
	"sync"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// BudgetExceededError is raised when budget is exceeded.
type BudgetExceededError struct {
	Message string
}

func (e *BudgetExceededError) Error() string {
	return e.Message
}

// UnknownModelError is returned by a BudgetLimiter with UnknownModelPolicy
// "error" when a response comes from a model with no known price. The call's
// usage has already been recorded at the highest known rates (MaxRates), so
// the budget stays conservative; set the model's price with
// CostTracker.Pricing().SetRates to clear the error.
type UnknownModelError struct {
	Model string
}

func (e *UnknownModelError) Error() string {
	return fmt.Sprintf("budget: no price for model %q; set one with CostTracker.Pricing().SetRates "+
		"or choose another UnknownModelPolicy (its usage was recorded at the highest known rates)", e.Model)
}

// UnknownModelPolicy says how to price a response from a model with no known price.
const (
	// UnknownModelErrorPolicy records the usage at the highest known rates and
	// fails the call with *UnknownModelError. Default when Action is "error".
	UnknownModelErrorPolicy = "error"
	// UnknownModelDefaultPrice records the usage at the "default" rates and
	// logs a warning. Default otherwise; this was the only behaviour before
	// v0.92.4.
	UnknownModelDefaultPrice = "default_price"
	// UnknownModelMaxKnownPrice records the usage at the highest known rates
	// and logs a warning.
	UnknownModelMaxKnownPrice = "max_known_price"
)

// ModelSwitcher is a function that switches models when budget is exceeded.
type ModelSwitcher func(currentModel string) string

// BudgetLimiter is middleware that enforces cost budgets.
//
// Stops agent execution when budget exceeded. Supports per-session,
// per-agent, and global budgets.
//
// Actions on budget exceeded:
//   - "error": Raise BudgetExceededError
//   - "warning": Log warning and continue
//   - "switch_model": Switch to cheaper model (requires model_switcher)
//
// Example:
//
//	tracker := NewCostTracker(nil)
//	limiter := NewBudgetLimiter(
//	    tracker,
//	    &BudgetLimiterConfig{
//	        SessionBudget: 10.00, // $10 per session
//	        Action:        "error",
//	    },
//	)
//	wrappedAgent := limiter.Wrap(myAgent)
//	// Agent will raise BudgetExceededError if session exceeds $10
type BudgetLimiter struct {
	tracker           *CostTracker
	sessionBudget     *float64
	agentBudget       *float64
	globalBudget      *float64
	action            string
	modelSwitcher     ModelSwitcher
	agentNameOverride string
	unknownModel      string
}

// BudgetLimiterConfig specifies configuration for budget limiter.
type BudgetLimiterConfig struct {
	SessionBudget *float64      // Max $ per session (nil = unlimited)
	AgentBudget   *float64      // Max $ per agent (nil = unlimited)
	GlobalBudget  *float64      // Max $ globally (nil = unlimited)
	Action        string        // "error", "warning", "switch_model"
	ModelSwitcher ModelSwitcher // Function to switch models (for switch_model action)
	AgentName     string        // Override agent name for tracking

	// UnknownModelPolicy: "error", "default_price" or "max_known_price".
	// Empty means "error" when Action is "error" (a hard cap must not
	// silently price a model at near zero) and "default_price" otherwise.
	UnknownModelPolicy string
}

// NewBudgetLimiter creates a new budget limiter.
//
// Args:
//
//	tracker: CostTracker instance
//	config: Budget limiter configuration
//
// Example:
//
//	limiter := NewBudgetLimiter(tracker, &BudgetLimiterConfig{
//	    SessionBudget: pointerTo(10.0),
//	    Action: "error",
//	})
func NewBudgetLimiter(tracker *CostTracker, config *BudgetLimiterConfig) (*BudgetLimiter, error) {
	if config.Action != "error" && config.Action != "warning" && config.Action != "switch_model" {
		return nil, fmt.Errorf("action must be 'error', 'warning', or 'switch_model', got: %s", config.Action)
	}

	if config.Action == "switch_model" && config.ModelSwitcher == nil {
		return nil, fmt.Errorf("model_switcher required when action='switch_model'")
	}

	policy, err := resolveUnknownModelPolicy(config.UnknownModelPolicy, config.Action == "error")
	if err != nil {
		return nil, err
	}

	return &BudgetLimiter{
		tracker:           tracker,
		sessionBudget:     config.SessionBudget,
		agentBudget:       config.AgentBudget,
		globalBudget:      config.GlobalBudget,
		action:            config.Action,
		modelSwitcher:     config.ModelSwitcher,
		agentNameOverride: config.AgentName,
		unknownModel:      policy,
	}, nil
}

func resolveUnknownModelPolicy(policy string, hardCap bool) (string, error) {
	switch policy {
	case "":
		if hardCap {
			return UnknownModelErrorPolicy, nil
		}
		return UnknownModelDefaultPrice, nil
	case UnknownModelErrorPolicy, UnknownModelDefaultPrice, UnknownModelMaxKnownPrice:
		return policy, nil
	default:
		return "", fmt.Errorf("unknown_model_policy must be 'error', 'default_price' or 'max_known_price', got: %s", policy)
	}
}

// Wrap wraps an agent with budget enforcement.
//
// Every entry point the agent has is enforced. Process always is, ProcessWith
// is when agent is an agenkit.OptionsAgent, and Stream is when agent is an
// agenkit.StreamingAgent. Each one checks the budgets before calling agent and
// records the usage it reports. Before v0.92.7 only Process was wrapped, so a
// caller that streamed or passed per-call options had to call the inner agent
// directly, bypassing the limiter (#1150).
//
// The wrapper implements ProcessWith and Stream only when agent does, so a
// type assertion on the wrapper answers as it would on agent.
//
// Args:
//
//	agent: Agent to wrap
//
// Returns:
//
//	Wrapped agent with budget enforcement
func (l *BudgetLimiter) Wrap(agent agenkit.Agent) agenkit.Agent {
	base := &budgetLimitedAgent{agent: agent, limiter: l}
	_, streams := agent.(agenkit.StreamingAgent)
	_, takesOptions := agent.(agenkit.OptionsAgent)
	switch {
	case streams && takesOptions:
		return &budgetLimitedStreamingOptionsAgent{base}
	case streams:
		return &budgetLimitedStreamingAgent{base}
	case takesOptions:
		return &budgetLimitedOptionsAgent{base}
	default:
		return base
	}
}

// budgetLimitedAgent enforces the budget on Process. The types that embed it
// add ProcessWith and Stream, so Wrap returns exactly the capabilities of the
// agent it wraps.
type budgetLimitedAgent struct {
	agent   agenkit.Agent
	limiter *BudgetLimiter
}

// budgetLimitedOptionsAgent wraps an agenkit.OptionsAgent.
type budgetLimitedOptionsAgent struct{ *budgetLimitedAgent }

// ProcessWith implements agenkit.OptionsAgent with budget enforcement.
func (a *budgetLimitedOptionsAgent) ProcessWith(ctx context.Context, message *agenkit.Message, opts ...agenkit.CallOption) (*agenkit.Message, error) {
	return a.processWith(ctx, message, opts...)
}

// budgetLimitedStreamingAgent wraps an agenkit.StreamingAgent.
type budgetLimitedStreamingAgent struct{ *budgetLimitedAgent }

// Stream implements agenkit.StreamingAgent with budget enforcement.
func (a *budgetLimitedStreamingAgent) Stream(ctx context.Context, message *agenkit.Message) (<-chan *agenkit.Message, <-chan error) {
	return a.stream(ctx, message)
}

// budgetLimitedStreamingOptionsAgent wraps an agent that is both an
// agenkit.StreamingAgent and an agenkit.OptionsAgent.
type budgetLimitedStreamingOptionsAgent struct{ *budgetLimitedAgent }

// ProcessWith implements agenkit.OptionsAgent with budget enforcement.
func (a *budgetLimitedStreamingOptionsAgent) ProcessWith(ctx context.Context, message *agenkit.Message, opts ...agenkit.CallOption) (*agenkit.Message, error) {
	return a.processWith(ctx, message, opts...)
}

// Stream implements agenkit.StreamingAgent with budget enforcement.
func (a *budgetLimitedStreamingOptionsAgent) Stream(ctx context.Context, message *agenkit.Message) (<-chan *agenkit.Message, <-chan error) {
	return a.stream(ctx, message)
}

var (
	_ agenkit.OptionsAgent   = (*budgetLimitedOptionsAgent)(nil)
	_ agenkit.StreamingAgent = (*budgetLimitedStreamingAgent)(nil)
	_ agenkit.OptionsAgent   = (*budgetLimitedStreamingOptionsAgent)(nil)
	_ agenkit.StreamingAgent = (*budgetLimitedStreamingOptionsAgent)(nil)
)

func (a *budgetLimitedAgent) Name() string {
	return a.agent.Name()
}

func (a *budgetLimitedAgent) Capabilities() []string {
	return a.agent.Capabilities()
}

func (a *budgetLimitedAgent) Introspect() *agenkit.IntrospectionResult {
	return a.agent.Introspect()
}

func (a *budgetLimitedAgent) Process(ctx context.Context, message *agenkit.Message) (*agenkit.Message, error) {
	return a.enforce(ctx, message, a.agent.Process)
}

// processWith enforces the budget on the inner agent's ProcessWith exactly as
// Process does. Only the OptionsAgent wrappers call it.
func (a *budgetLimitedAgent) processWith(ctx context.Context, message *agenkit.Message, opts ...agenkit.CallOption) (*agenkit.Message, error) {
	inner := a.agent.(agenkit.OptionsAgent)
	return a.enforce(ctx, message, func(ctx context.Context, m *agenkit.Message) (*agenkit.Message, error) {
		return inner.ProcessWith(ctx, m, opts...)
	})
}

// enforce checks the budgets, makes the call, and records the response's cost.
func (a *budgetLimitedAgent) enforce(
	ctx context.Context,
	message *agenkit.Message,
	call func(context.Context, *agenkit.Message) (*agenkit.Message, error),
) (*agenkit.Message, error) {
	sessionID, agentName := a.identify(message)

	if err := a.limiter.checkBudgets(ctx, sessionID, agentName); err != nil {
		return nil, err
	}

	response, err := call(ctx, message)
	if err != nil {
		return nil, err
	}

	if err := a.record(ctx, sessionID, agentName, response); err != nil {
		return nil, err
	}
	return response, nil
}

// stream enforces the budget on the inner agent's Stream.
//
// The budgets are checked before the stream starts. A call over budget gets
// a closed message channel and the error, and the inner agent is never called.
// Chunks are forwarded as they arrive. Usage is recorded once, when the
// stream ends, from the last message that carried usage metadata (normally the
// final one), so a provider that repeats cumulative usage on every chunk is
// not charged per chunk. If the inner stream fails, if ctx ends, or if
// recording returns *UnknownModelError, that error arrives on the error
// channel after the last chunk. As with the other middleware, the first error
// from the inner stream ends the stream.
func (a *budgetLimitedAgent) stream(ctx context.Context, message *agenkit.Message) (<-chan *agenkit.Message, <-chan error) {
	sessionID, agentName := a.identify(message)
	out := make(chan *agenkit.Message)
	errs := make(chan error, 1)

	if err := a.limiter.checkBudgets(ctx, sessionID, agentName); err != nil {
		close(out)
		errs <- err
		close(errs)
		return out, errs
	}

	innerCtx, cancel := context.WithCancel(ctx)
	chunks, innerErrs := a.agent.(agenkit.StreamingAgent).Stream(innerCtx, message)

	go func() {
		defer close(errs)
		defer close(out)
		defer cancel()

		var last *agenkit.Message // the last chunk that carried usage
		var streamErr error
	forward:
		for chunks != nil || innerErrs != nil {
			select {
			case chunk, ok := <-chunks:
				if !ok {
					chunks = nil
					continue
				}
				if _, hasUsage := agenkit.UsageFromMessage(chunk); hasUsage {
					last = chunk
				}
				select {
				case out <- chunk:
				case <-ctx.Done():
					streamErr = ctx.Err()
					break forward
				}
			case err, ok := <-innerErrs:
				if !ok {
					innerErrs = nil
					continue
				}
				if err != nil {
					streamErr = err
					break forward
				}
			case <-ctx.Done():
				streamErr = ctx.Err()
				break forward
			}
		}

		// Record once. The tokens were spent even if the caller has gone away,
		// so record under a context that outlives ctx.
		if last == nil {
			log.Printf("DEBUG: No usage metadata in stream, skipping cost recording")
		} else if err := a.record(context.WithoutCancel(ctx), sessionID, agentName, last); err != nil && streamErr == nil {
			streamErr = err
		}
		if streamErr != nil {
			errs <- streamErr
		}
	}()

	return out, errs
}

// identify returns the session and agent a call is budgeted under.
func (a *budgetLimitedAgent) identify(message *agenkit.Message) (sessionID, agentName string) {
	agentName = a.limiter.agentNameOverride
	if agentName == "" {
		agentName = a.agent.Name()
	}

	sessionID = "default"
	if message.Metadata != nil {
		if sid, ok := message.Metadata["session_id"].(string); ok {
			sessionID = sid
		}
	}
	return sessionID, agentName
}

// record records a response's cost. Only *UnknownModelError is returned,
// because it fails the call; other recording failures are logged.
func (a *budgetLimitedAgent) record(ctx context.Context, sessionID, agentName string, response *agenkit.Message) error {
	err := recordResponseCost(ctx, a.limiter.tracker, a.limiter.unknownModel, sessionID, agentName, response)
	if err == nil {
		return nil
	}
	var unknown *UnknownModelError
	if errors.As(err, &unknown) {
		return err
	}
	log.Printf("WARNING: Failed to record cost: %v", err)
	return nil
}

func (l *BudgetLimiter) checkBudgets(ctx context.Context, sessionID, agentName string) error {
	// Check session budget
	if l.sessionBudget != nil {
		currentCost, err := l.tracker.GetSessionCost(ctx, sessionID, nil, nil)
		if err != nil {
			return err
		}
		if currentCost >= *l.sessionBudget {
			return l.handleBudgetExceeded(
				fmt.Sprintf("Session budget $%.2f exceeded (current: $%.2f)", *l.sessionBudget, currentCost),
				sessionID,
				"",
			)
		}
	}

	// Check agent budget
	if l.agentBudget != nil {
		currentCost, err := l.tracker.GetAgentCost(ctx, agentName, nil, nil)
		if err != nil {
			return err
		}
		if currentCost >= *l.agentBudget {
			return l.handleBudgetExceeded(
				fmt.Sprintf("Agent '%s' budget $%.2f exceeded (current: $%.2f)", agentName, *l.agentBudget, currentCost),
				"",
				agentName,
			)
		}
	}

	// Check global budget
	if l.globalBudget != nil {
		currentCost, err := l.tracker.GetGlobalCost(ctx, nil, nil)
		if err != nil {
			return err
		}
		if currentCost >= *l.globalBudget {
			return l.handleBudgetExceeded(
				fmt.Sprintf("Global budget $%.2f exceeded (current: $%.2f)", *l.globalBudget, currentCost),
				"",
				"",
			)
		}
	}

	return nil
}

func (l *BudgetLimiter) handleBudgetExceeded(message, sessionID, agentName string) error {
	switch l.action {
	case "error":
		return &BudgetExceededError{Message: message}
	case "warning":
		log.Printf("WARNING: Budget exceeded: %s", message)
		return nil
	case "switch_model":
		log.Printf("INFO: Budget threshold reached: %s", message)
		return nil
	default:
		return fmt.Errorf("unknown action: %s", l.action)
	}
}

// recordResponseCost records the cost of a response's token usage.
//
// Usage is read through agenkit.UsageFromMessage, which accepts both key
// conventions (prompt_tokens/completion_tokens and input_tokens/output_tokens)
// and any integer or float value type. Before v0.92.4 this read only
// prompt_tokens/completion_tokens as int or float64, so Bedrock and Gemini
// (int32) and native Anthropic (input_tokens) responses all recorded $0
// (#1114). Prompt-cache reads and writes are priced too.
//
// The response is priced by the first of these that applies (#1148):
//  1. rates set explicitly with SetRates or UpdatePricing
//  2. the free rule: the gen_ai_system metadata is in freeSystems
//     ("ollama", "ollama_chat"), or the model has a LiteLLM "ollama/" or
//     "ollama_chat/" prefix. The response is recorded at $0 with its tokens,
//     whatever the policy.
//  3. the default price table
//  4. policy, for a model with no price
//
// It returns *UnknownModelError, after recording, when policy is "error" and
// the model has no known price.
func recordResponseCost(ctx context.Context, tracker *CostTracker, policy, sessionID, agentName string, response *agenkit.Message) error {
	usage, ok := agenkit.UsageFromMessage(response)
	if !ok {
		log.Printf("DEBUG: No usage metadata in response, skipping cost recording")
		return nil
	}

	model := "unknown"
	if m, ok := response.Metadata["model"].(string); ok && m != "" {
		model = m
	}

	metadata := map[string]interface{}{"model": model}
	if msgID, ok := response.Metadata["message_id"]; ok {
		metadata["message_id"] = msgID
	}

	pricing := tracker.Pricing()
	rates, known := pricing.explicitRates(model)
	if !known {
		system, _ := response.Metadata[agenkit.MetadataKeyGenAISystem].(string)
		requestModel, _ := response.Metadata[agenkit.MetadataKeyRequestModel].(string)
		if isFree(system, model, requestModel) {
			metadata["free"] = true
			_, err := tracker.recordUsageAt(ctx, sessionID, agentName, model, usage, ModelRates{}, metadata)
			return err
		}
		rates, known = pricing.Rates(model)
	}
	if !known {
		metadata["unknown_model_policy"] = policy
		switch policy {
		case UnknownModelErrorPolicy, UnknownModelMaxKnownPrice:
			rates = pricing.MaxRates()
		default:
			rates = pricing.DefaultRates()
		}
		if policy != UnknownModelErrorPolicy {
			log.Printf("WARNING: Unknown model '%s', recording cost with %s pricing", model, policy)
		}
	}

	if _, err := tracker.recordUsageAt(ctx, sessionID, agentName, model, usage, rates, metadata); err != nil {
		return err
	}
	if !known && policy == UnknownModelErrorPolicy {
		return &UnknownModelError{Model: model}
	}
	return nil
}

// GetRemainingBudget returns remaining budget(s).
//
// Args:
//
//	ctx: Context
//	sessionID: Session identifier for session budget
//	agentName: Agent name for agent budget
//
// Returns:
//
//	Map with remaining budgets (nil = unlimited)
//
// Example:
//
//	remaining, _ := limiter.GetRemainingBudget(ctx, "session-1", "")
//	// map[session:8.50 agent:<nil> global:<nil>]
func (l *BudgetLimiter) GetRemainingBudget(ctx context.Context, sessionID, agentName string) (map[string]*float64, error) {
	remaining := map[string]*float64{
		"session": nil,
		"agent":   nil,
		"global":  nil,
	}

	// Session budget
	if l.sessionBudget != nil && sessionID != "" {
		current, err := l.tracker.GetSessionCost(ctx, sessionID, nil, nil)
		if err != nil {
			return nil, err
		}
		rem := max(0.0, *l.sessionBudget-current)
		remaining["session"] = &rem
	}

	// Agent budget
	if l.agentBudget != nil && agentName != "" {
		current, err := l.tracker.GetAgentCost(ctx, agentName, nil, nil)
		if err != nil {
			return nil, err
		}
		rem := max(0.0, *l.agentBudget-current)
		remaining["agent"] = &rem
	}

	// Global budget
	if l.globalBudget != nil {
		current, err := l.tracker.GetGlobalCost(ctx, nil, nil)
		if err != nil {
			return nil, err
		}
		rem := max(0.0, *l.globalBudget-current)
		remaining["global"] = &rem
	}

	return remaining, nil
}

// BudgetWarning is budget warning middleware (logs warnings at thresholds).
//
// Similar to BudgetLimiter but only warns at specified thresholds
// instead of stopping execution.
//
// Example:
//
//	warning := NewBudgetWarning(tracker, &BudgetWarningConfig{
//	    SessionBudget:      pointerTo(10.0),
//	    WarningThresholds: []float64{0.5, 0.75, 0.9}, // Warn at 50%, 75%, 90%
//	})
type BudgetWarning struct {
	tracker           *CostTracker
	sessionBudget     *float64
	agentBudget       *float64
	globalBudget      *float64
	warningThresholds []float64
	agentNameOverride string
	unknownModel      string
	mu                sync.RWMutex
	sessionWarnings   map[string]map[float64]bool
	agentWarnings     map[string]map[float64]bool
	globalWarnings    map[float64]bool
}

// BudgetWarningConfig specifies configuration for budget warning.
type BudgetWarningConfig struct {
	SessionBudget     *float64
	AgentBudget       *float64
	GlobalBudget      *float64
	WarningThresholds []float64 // [0.5, 0.75, 0.9]
	AgentName         string

	// UnknownModelPolicy: "default_price" (default) or "max_known_price".
	// "error" is not accepted: BudgetWarning never fails a call.
	UnknownModelPolicy string
}

// NewBudgetWarning creates a new budget warning middleware. An
// UnknownModelPolicy other than "default_price" or "max_known_price" falls
// back to "default_price" with a logged warning.
func NewBudgetWarning(tracker *CostTracker, config *BudgetWarningConfig) *BudgetWarning {
	policy := config.UnknownModelPolicy
	if policy != UnknownModelMaxKnownPrice {
		if policy != "" && policy != UnknownModelDefaultPrice {
			log.Printf("WARNING: BudgetWarning ignores UnknownModelPolicy %q; using default_price", policy)
		}
		policy = UnknownModelDefaultPrice
	}

	thresholds := config.WarningThresholds
	if thresholds == nil {
		thresholds = []float64{0.5, 0.75, 0.9}
	}

	return &BudgetWarning{
		tracker:           tracker,
		sessionBudget:     config.SessionBudget,
		agentBudget:       config.AgentBudget,
		globalBudget:      config.GlobalBudget,
		warningThresholds: thresholds,
		agentNameOverride: config.AgentName,
		unknownModel:      policy,
		sessionWarnings:   make(map[string]map[float64]bool),
		agentWarnings:     make(map[string]map[float64]bool),
		globalWarnings:    make(map[float64]bool),
	}
}

// Wrap wraps an agent with budget warnings.
func (w *BudgetWarning) Wrap(agent agenkit.Agent) agenkit.Agent {
	return &budgetWarnedAgent{
		agent:   agent,
		warning: w,
	}
}

type budgetWarnedAgent struct {
	agent   agenkit.Agent
	warning *BudgetWarning
}

func (a *budgetWarnedAgent) Name() string {
	return a.agent.Name()
}

func (a *budgetWarnedAgent) Capabilities() []string {
	return a.agent.Capabilities()
}

func (a *budgetWarnedAgent) Introspect() *agenkit.IntrospectionResult {
	return a.agent.Introspect()
}

func (a *budgetWarnedAgent) Process(ctx context.Context, message *agenkit.Message) (*agenkit.Message, error) {
	// Get agent name
	agentName := a.warning.agentNameOverride
	if agentName == "" {
		agentName = a.agent.Name()
	}

	// Extract session_id
	sessionID := "default"
	if message.Metadata != nil {
		if sid, ok := message.Metadata["session_id"].(string); ok {
			sessionID = sid
		}
	}

	// Check and log warnings
	if err := a.warning.checkWarnings(ctx, sessionID, agentName); err != nil {
		log.Printf("WARNING: Failed to check budget warnings: %v", err)
	}

	// Process
	response, err := a.agent.Process(ctx, message)
	if err != nil {
		return nil, err
	}

	// Record cost
	if err := recordResponseCost(ctx, a.warning.tracker, a.warning.unknownModel, sessionID, agentName, response); err != nil {
		log.Printf("WARNING: Failed to record cost: %v", err)
	}

	return response, nil
}

func (w *BudgetWarning) checkWarnings(ctx context.Context, sessionID, agentName string) error {
	w.mu.Lock()
	defer w.mu.Unlock()

	// Session warnings
	if w.sessionBudget != nil {
		current, err := w.tracker.GetSessionCost(ctx, sessionID, nil, nil)
		if err != nil {
			return err
		}
		usagePct := current / *w.sessionBudget

		if _, exists := w.sessionWarnings[sessionID]; !exists {
			w.sessionWarnings[sessionID] = make(map[float64]bool)
		}

		for _, threshold := range w.warningThresholds {
			if usagePct >= threshold && !w.sessionWarnings[sessionID][threshold] {
				log.Printf("WARNING: Session %s at %.0f%% of budget ($%.2f / $%.2f)",
					sessionID, usagePct*100, current, *w.sessionBudget)
				w.sessionWarnings[sessionID][threshold] = true
			}
		}
	}

	// Agent warnings
	if w.agentBudget != nil {
		current, err := w.tracker.GetAgentCost(ctx, agentName, nil, nil)
		if err != nil {
			return err
		}
		usagePct := current / *w.agentBudget

		if _, exists := w.agentWarnings[agentName]; !exists {
			w.agentWarnings[agentName] = make(map[float64]bool)
		}

		for _, threshold := range w.warningThresholds {
			if usagePct >= threshold && !w.agentWarnings[agentName][threshold] {
				log.Printf("WARNING: Agent %s at %.0f%% of budget ($%.2f / $%.2f)",
					agentName, usagePct*100, current, *w.agentBudget)
				w.agentWarnings[agentName][threshold] = true
			}
		}
	}

	// Global warnings
	if w.globalBudget != nil {
		current, err := w.tracker.GetGlobalCost(ctx, nil, nil)
		if err != nil {
			return err
		}
		usagePct := current / *w.globalBudget

		for _, threshold := range w.warningThresholds {
			if usagePct >= threshold && !w.globalWarnings[threshold] {
				log.Printf("WARNING: Global cost at %.0f%% of budget ($%.2f / $%.2f)",
					usagePct*100, current, *w.globalBudget)
				w.globalWarnings[threshold] = true
			}
		}
	}

	return nil
}

func max(a, b float64) float64 {
	if a > b {
		return a
	}
	return b
}

// Package budget provides cost tracking and budget management for LLM usage.
//
// This package provides tools for tracking LLM costs and enforcing budgets,
// essential for managing expenses in long-running autonomous agents.
//
// Components:
//   - ModelPricing: Pricing data for LLM models
//   - Cost: Single cost record
//   - CostTracker: Track costs per session, agent, and globally
//   - BudgetLimiter: Middleware for enforcing cost budgets
//   - ModelOptimizer: Route queries to models based on complexity/cost
package budget

import (
	"fmt"
	"log"
	"regexp"
	"strings"
	"sync"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// ModelRates is the price of one model, in dollars per 1 million tokens.
//
// CacheRead and CacheWrite price prompt-cache hits and 5-minute cache writes
// (Anthropic, including Anthropic models on Bedrock). Zero means "derive from
// Input" using the standard multipliers: 0.1x for reads, 1.25x for writes.
// One-hour cache writes cost more (2x) and cannot be told apart in reported
// usage, so they are priced as 5-minute writes.
//
// LongContext, when set, replaces all rates for a request whose prompt
// (input + cache read + cache write tokens) exceeds LongContextThreshold.
// Claude Haiku 5.5 is priced this way above 100,000 prompt tokens.
type ModelRates struct {
	Input      float64
	Output     float64
	CacheRead  float64
	CacheWrite float64

	LongContextThreshold int
	LongContext          *ModelRates
}

// effective returns r with derived cache rates filled in.
func (r ModelRates) effective() ModelRates {
	if r.CacheRead == 0 {
		r.CacheRead = r.Input * 0.1
	}
	if r.CacheWrite == 0 {
		r.CacheWrite = r.Input * 1.25
	}
	return r
}

// usageCost is the per-category cost of one request.
type usageCost struct {
	input, output, cacheRead, cacheWrite float64
}

func (c usageCost) total() float64 {
	return c.input + c.output + c.cacheRead + c.cacheWrite
}

// cost prices one request's usage. Prompt tokens are taken to exclude cache
// tokens, as Anthropic and Bedrock report them.
func (r ModelRates) cost(u agenkit.Usage) usageCost {
	prompt := u.PromptTokens + u.CacheReadTokens + u.CacheCreationTokens
	if r.LongContext != nil && r.LongContextThreshold > 0 && prompt > r.LongContextThreshold {
		r = *r.LongContext
	}
	r = r.effective()
	perToken := func(tokens int, rate float64) float64 { return float64(tokens) / 1_000_000 * rate }
	return usageCost{
		input:      perToken(u.PromptTokens, r.Input),
		output:     perToken(u.CompletionTokens, r.Output),
		cacheRead:  perToken(u.CacheReadTokens, r.CacheRead),
		cacheWrite: perToken(u.CacheCreationTokens, r.CacheWrite),
	}
}

// ModelPricing provides pricing data for LLM models.
//
// All prices are per 1 million tokens. Claude prices are Anthropic's
// first-party list prices as published on 2026-11-30
// (https://platform.claude.com/docs/en/about-claude/pricing).
//
// Model IDs are matched exactly first, then after NormalizeModelID, so
// Bedrock inference-profile IDs such as "us.anthropic.claude-sonnet-5" and
// dated IDs such as "claude-sonnet-4-20250514" resolve to their base model.
// Bedrock and other cloud platforms set their own prices: regional and
// multi-region Bedrock endpoints for Claude 4.5 and later cost about 10% more
// than global ones. Call SetRates with the exact ID you use when the list
// price is not what you pay.
//
// Example:
//
//	pricing := NewModelPricing()
//	cost, _ := pricing.Calculate("claude-sonnet-5", 10000, "input")
//	fmt.Printf("Cost: $%.4f\n", cost) // Cost: $0.0200
type ModelPricing struct {
	mu      sync.RWMutex
	pricing map[string]ModelRates
	// explicit marks the IDs priced by SetRates or UpdatePricing rather than
	// by the default table. Explicit rates take precedence over the
	// free-system rule (see freeSystems).
	explicit map[string]bool
}

// claude returns rates for a Claude model with an explicit cache price list.
func claude(input, output, cacheWrite, cacheRead float64) ModelRates {
	return ModelRates{Input: input, Output: output, CacheWrite: cacheWrite, CacheRead: cacheRead}
}

// NewModelPricing creates a new ModelPricing instance with default rates.
func NewModelPricing() *ModelPricing {
	haiku55 := claude(0.10, 0.50, 0.125, 0.01)
	haiku55.LongContextThreshold = 100_000
	haiku55.LongContext = &ModelRates{Input: 0.50, Output: 2.50, CacheWrite: 0.625, CacheRead: 0.05}

	return &ModelPricing{
		explicit: make(map[string]bool),
		pricing: map[string]ModelRates{
			// OpenAI
			"gpt-6-luna":    {Input: 0.10, Output: 0.50, CacheRead: 0.01},
			"gpt-4o":        {Input: 2.50, Output: 10.00},
			"gpt-4-turbo":   {Input: 10.00, Output: 30.00},
			"gpt-3.5-turbo": {Input: 0.50, Output: 1.50},
			"o3":            {Input: 5.00, Output: 15.00},
			"o3-mini":       {Input: 1.00, Output: 3.00},

			// Anthropic: input, output, 5m cache write, cache read
			"claude-fable-5-2":  claude(8.00, 40.00, 10.00, 0.20),
			"claude-mythos-5-2": claude(8.00, 40.00, 10.00, 0.20),
			"claude-fable-5-1":  claude(10.00, 50.00, 12.50, 0.25),
			"claude-mythos-5-1": claude(10.00, 50.00, 12.50, 0.25),
			"claude-fable-5":    claude(10.00, 50.00, 12.50, 1.00),
			"claude-mythos-5":   claude(10.00, 50.00, 12.50, 1.00),
			"claude-opus-5-5":   claude(4.00, 20.00, 5.00, 0.20),
			"claude-opus-5":     claude(5.00, 25.00, 6.25, 0.50),
			"claude-opus-4-8":   claude(5.00, 25.00, 6.25, 0.50),
			"claude-opus-4-7":   claude(5.00, 25.00, 6.25, 0.50),
			"claude-opus-4-6":   claude(5.00, 25.00, 6.25, 0.50),
			"claude-opus-4-5":   claude(5.00, 25.00, 6.25, 0.50),
			"claude-opus-4-1":   claude(15.00, 75.00, 18.75, 1.50),
			"claude-opus-4":     claude(15.00, 75.00, 18.75, 1.50),
			"claude-opus-4-0":   claude(15.00, 75.00, 18.75, 1.50),
			"claude-sonnet-5-5": claude(2.00, 10.00, 2.50, 0.10),
			"claude-sonnet-5":   claude(2.00, 10.00, 2.50, 0.20),
			"claude-sonnet-4-6": claude(3.00, 15.00, 3.75, 0.30),
			"claude-sonnet-4-5": claude(3.00, 15.00, 3.75, 0.30),
			"claude-sonnet-4.5": claude(3.00, 15.00, 3.75, 0.30),
			"claude-sonnet-4":   claude(3.00, 15.00, 3.75, 0.30),
			"claude-sonnet-4-0": claude(3.00, 15.00, 3.75, 0.30),
			"claude-haiku-5-5":  haiku55,
			"claude-haiku-4-5":  claude(1.00, 5.00, 1.25, 0.10),
			"claude-haiku-3":    {Input: 0.25, Output: 1.25},

			// Google
			// gemini-3.6-flash: 2027-01-01 rate (0.75/3.75 through 2026-12-31), so a hard cap never under-counts.
			"gemini-3.6-flash":     {Input: 1.50, Output: 7.50, CacheRead: 0.15},
			"gemini-2.0-flash-exp": {Input: 0.00, Output: 0.00}, // Free tier
			"gemini-pro":           {Input: 0.50, Output: 1.50},

			// Generic fallback, used only for unknown models (see UnknownModelPolicy)
			"default": {Input: 0.01, Output: 0.01},
		},
	}
}

// freeSystems lists the gen_ai systems (agenkit.MetadataKeyGenAISystem, as the
// LLM adapters stamp it on response metadata) whose calls cost nothing: local
// inference. Matching is case-insensitive. A response from one of them is
// recorded at $0 and never fails with UnknownModelError, so a hard cap does not
// reject a local model for having no price (#1148). Its tokens are still
// recorded.
//
// A response is priced by the first of these that applies:
//  1. rates set explicitly with SetRates or UpdatePricing
//  2. the free rule: freeSystems or freeModelPrefixes, at $0
//  3. the default price table
//  4. the BudgetLimiter's UnknownModelPolicy
//
// "ollama_chat" is listed because the LiteLLM adapter stamps its route prefix
// as the system, so an "ollama_chat/..." route reports "ollama_chat".
var freeSystems = []string{"ollama", "ollama_chat"}

// freeModelPrefixes lists the LiteLLM routing prefixes that send a call to a
// free system, as in "ollama/llama2". Matching is case-insensitive.
var freeModelPrefixes = []string{"ollama/", "ollama_chat/"}

// isFree reports whether a response costs nothing: system is in freeSystems,
// or one of models starts with a freeModelPrefixes entry.
func isFree(system string, models ...string) bool {
	for _, s := range freeSystems {
		if strings.EqualFold(system, s) {
			return true
		}
	}
	for _, m := range models {
		m = strings.ToLower(strings.TrimSpace(m))
		for _, p := range freeModelPrefixes {
			if strings.HasPrefix(m, p) {
				return true
			}
		}
	}
	return false
}

var (
	// dateSuffix matches a trailing snapshot date: claude-sonnet-4-20250514.
	dateSuffix = regexp.MustCompile(`-\d{8}$`)
	// versionSuffix matches a trailing Bedrock model version: -v1:0, -v2.
	versionSuffix = regexp.MustCompile(`-v\d+(:\d+)?$`)
	// isoDateSuffix matches a trailing OpenAI snapshot date: gpt-4o-2024-08-06.
	isoDateSuffix = regexp.MustCompile(`-\d{4}-\d{2}-\d{2}$`)
)

// NormalizeModelID reduces a provider-specific model ID to the base model
// name used as a pricing key. It strips, in order: an ARN prefix (keeping the
// part after the last "/"), a Vertex "@version" suffix, anything up to and
// including a Bedrock "anthropic." provider prefix (which also removes geo
// prefixes such as "us.", "eu.", "apac." and "global."), a Bedrock version
// suffix such as "-v1:0", and a trailing snapshot date, either 8 digits
// (claude-sonnet-4-20250514) or OpenAI's YYYY-MM-DD (gpt-4o-2024-08-06).
//
// Examples:
//
//	us.anthropic.claude-sonnet-5                      -> claude-sonnet-5
//	anthropic.claude-sonnet-4-5-20250929-v1:0         -> claude-sonnet-4-5
//	claude-opus-4-5@20251101                          -> claude-opus-4-5
//	gpt-4o-2024-08-06                                 -> gpt-4o
//	arn:aws:bedrock:us-east-1:1:inference-profile/global.anthropic.claude-opus-5-5
//	                                                  -> claude-opus-5-5
func NormalizeModelID(id string) string {
	id = strings.TrimSpace(id)
	if strings.HasPrefix(id, "arn:") {
		if i := strings.LastIndex(id, "/"); i >= 0 {
			id = id[i+1:]
		}
	}
	if i := strings.Index(id, "@"); i >= 0 {
		id = id[:i]
	}
	if i := strings.Index(id, "anthropic."); i >= 0 {
		id = id[i+len("anthropic."):]
	}
	id = versionSuffix.ReplaceAllString(id, "")
	id = dateSuffix.ReplaceAllString(id, "")
	id = isoDateSuffix.ReplaceAllString(id, "")
	return id
}

// lookup returns the rates for model, matching exactly first and then after
// NormalizeModelID. The caller must hold m.mu.
func (m *ModelPricing) lookup(model string) (ModelRates, bool) {
	if r, ok := m.pricing[model]; ok && model != "default" {
		return r, true
	}
	if n := NormalizeModelID(model); n != "default" {
		if r, ok := m.pricing[n]; ok {
			return r, true
		}
	}
	return ModelRates{}, false
}

// Rates returns the rates for a model and whether the model is known.
// Matching is exact first, then by NormalizeModelID.
func (m *ModelPricing) Rates(model string) (ModelRates, bool) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	return m.lookup(model)
}

// DefaultRates returns the fallback rates used for unknown models under
// UnknownModelDefaultPrice.
func (m *ModelPricing) DefaultRates() ModelRates {
	m.mu.RLock()
	defer m.mu.RUnlock()
	return m.pricing["default"]
}

// MaxRates returns, for each category, the highest effective rate of any known
// model. Used to price unknown models conservatively. Long-context tiers are
// included.
func (m *ModelPricing) MaxRates() ModelRates {
	m.mu.RLock()
	defer m.mu.RUnlock()

	var out ModelRates
	consider := func(r ModelRates) {
		r = r.effective()
		out.Input = maxFloat(out.Input, r.Input)
		out.Output = maxFloat(out.Output, r.Output)
		out.CacheRead = maxFloat(out.CacheRead, r.CacheRead)
		out.CacheWrite = maxFloat(out.CacheWrite, r.CacheWrite)
	}
	for model, r := range m.pricing {
		if model == "default" {
			continue
		}
		consider(r)
		if r.LongContext != nil {
			consider(*r.LongContext)
		}
	}
	return out
}

// SetRates sets the full rates for a model ID, including cache prices.
// An exact ID takes precedence over normalized matching, so this is how to
// price a Bedrock inference profile, an application inference profile ARN, or
// any model not in the default table. Rates set here also take precedence
// over the free-system rule, so a local model you do pay for (e.g. on rented
// hardware) can be charged.
//
// Example:
//
//	tracker.Pricing().SetRates("us.anthropic.claude-sonnet-5",
//	    ModelRates{Input: 2.20, Output: 11.00, CacheWrite: 2.75, CacheRead: 0.22})
func (m *ModelPricing) SetRates(model string, rates ModelRates) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.pricing[model] = rates
	m.explicit[model] = true
}

// explicitRates returns the rates set for model with SetRates or
// UpdatePricing, matching exactly first and then after NormalizeModelID.
func (m *ModelPricing) explicitRates(model string) (ModelRates, bool) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	if m.explicit[model] {
		return m.pricing[model], true
	}
	if n := NormalizeModelID(model); m.explicit[n] {
		return m.pricing[n], true
	}
	return ModelRates{}, false
}

// Calculate computes the cost for a given number of tokens.
//
// Args:
//
//	model: Model identifier (e.g., "claude-sonnet-5" or a Bedrock ID)
//	tokens: Number of tokens
//	direction: "input" or "output"
//
// Returns:
//
//	Cost in dollars. Unknown models use the "default" rates and log a warning.
//
// Example:
//
//	pricing := NewModelPricing()
//	cost, _ := pricing.Calculate("claude-opus-5", 100000, "input")
//	fmt.Printf("$%.2f\n", cost) // $0.50
func (m *ModelPricing) Calculate(model string, tokens int, direction string) (float64, error) {
	if direction != "input" && direction != "output" {
		return 0, fmt.Errorf("direction must be 'input' or 'output', got: %s", direction)
	}

	m.mu.RLock()
	rates, exists := m.lookup(model)
	if !exists {
		rates = m.pricing["default"]
	}
	m.mu.RUnlock()

	if !exists {
		log.Printf("WARNING: Unknown model '%s', using default pricing", model)
	}

	pricePerMillion := rates.Input
	if direction == "output" {
		pricePerMillion = rates.Output
	}
	return (float64(tokens) / 1_000_000) * pricePerMillion, nil
}

// GetModelPricing returns pricing for a specific model.
//
// Args:
//
//	model: Model identifier
//
// Returns:
//
//	Map with "input", "output", "cache_read" and "cache_write" prices per 1M
//	tokens, or nil if the model is unknown
//
// Example:
//
//	pricing := NewModelPricing()
//	rates := pricing.GetModelPricing("claude-sonnet-5")
//	fmt.Println(rates["input"], rates["output"]) // 2 10
func (m *ModelPricing) GetModelPricing(model string) map[string]float64 {
	r, ok := m.Rates(model)
	if !ok {
		return nil
	}
	r = r.effective()
	return map[string]float64{
		"input":       r.Input,
		"output":      r.Output,
		"cache_read":  r.CacheRead,
		"cache_write": r.CacheWrite,
	}
}

// ListModels returns all supported model identifiers.
//
// Returns:
//
//	List of model identifiers (excluding "default")
func (m *ModelPricing) ListModels() []string {
	m.mu.RLock()
	defer m.mu.RUnlock()

	models := make([]string, 0, len(m.pricing))
	for model := range m.pricing {
		if model != "default" {
			models = append(models, model)
		}
	}
	return models
}

// UpdatePricing updates input and output pricing for a model (for testing or
// custom deployments). Cache prices are derived from the input price; use
// SetRates to set them explicitly.
//
// Args:
//
//	model: Model identifier
//	inputPrice: Price per 1M input tokens
//	outputPrice: Price per 1M output tokens
//
// Example:
//
//	pricing := NewModelPricing()
//	pricing.UpdatePricing("custom-model", 1.0, 5.0)
//	cost, _ := pricing.Calculate("custom-model", 1000000, "output")
//	fmt.Printf("$%.2f\n", cost) // $5.00
func (m *ModelPricing) UpdatePricing(model string, inputPrice, outputPrice float64) {
	m.SetRates(model, ModelRates{Input: inputPrice, Output: outputPrice})
	log.Printf("Updated pricing for %s: $%.2f/M input, $%.2f/M output", model, inputPrice, outputPrice)
}

// EstimateConversationCost estimates the cost for a multi-turn conversation.
//
// Args:
//
//	model: Model identifier
//	numTurns: Number of conversation turns
//	avgInputTokens: Average input tokens per turn
//	avgOutputTokens: Average output tokens per turn
//
// Returns:
//
//	Estimated total cost in dollars
//
// Example:
//
//	pricing := NewModelPricing()
//	cost, _ := pricing.EstimateConversationCost(
//	    "claude-sonnet-5",
//	    100,  // 100 turns
//	    1000, // 1000 input tokens per turn
//	    500,  // 500 output tokens per turn
//	)
//	fmt.Printf("Estimated: $%.2f\n", cost) // Estimated: $0.70
func (m *ModelPricing) EstimateConversationCost(model string, numTurns, avgInputTokens, avgOutputTokens int) (float64, error) {
	totalInput := numTurns * avgInputTokens
	totalOutput := numTurns * avgOutputTokens

	inputCost, err := m.Calculate(model, totalInput, "input")
	if err != nil {
		return 0, err
	}

	outputCost, err := m.Calculate(model, totalOutput, "output")
	if err != nil {
		return 0, err
	}

	return inputCost + outputCost, nil
}

// CompareModels compares costs across different models.
//
// Args:
//
//	models: List of model identifiers
//	inputTokens: Number of input tokens
//	outputTokens: Number of output tokens
//
// Returns:
//
//	Map from model to total cost
//
// Example:
//
//	pricing := NewModelPricing()
//	comparison, _ := pricing.CompareModels(
//	    []string{"claude-haiku-4-5", "claude-sonnet-5", "claude-opus-5-5"},
//	    100000, // input tokens
//	    50000,  // output tokens
//	)
//	// Returns: map[claude-haiku-4-5:0.35 claude-sonnet-5:0.70 claude-opus-5-5:1.40]
func (m *ModelPricing) CompareModels(models []string, inputTokens, outputTokens int) (map[string]float64, error) {
	costs := make(map[string]float64)

	for _, model := range models {
		inputCost, err := m.Calculate(model, inputTokens, "input")
		if err != nil {
			return nil, err
		}

		outputCost, err := m.Calculate(model, outputTokens, "output")
		if err != nil {
			return nil, err
		}

		costs[model] = inputCost + outputCost
	}

	return costs, nil
}

func maxFloat(a, b float64) float64 {
	if a > b {
		return a
	}
	return b
}

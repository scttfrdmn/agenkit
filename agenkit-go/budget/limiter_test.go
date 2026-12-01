package budget

import (
	"context"
	"encoding/json"
	"errors"
	"testing"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// usageAgent returns a fixed model and usage map, the shape an LLM adapter
// puts in response metadata, plus any extra metadata (e.g. gen_ai_system).
type usageAgent struct {
	model    string
	usage    map[string]interface{}
	metadata map[string]interface{}
}

func (a *usageAgent) Name() string           { return "usage-agent" }
func (a *usageAgent) Capabilities() []string { return nil }
func (a *usageAgent) Introspect() *agenkit.IntrospectionResult {
	return agenkit.DefaultIntrospectionResult(a)
}
func (a *usageAgent) Process(_ context.Context, _ *agenkit.Message) (*agenkit.Message, error) {
	r := agenkit.NewMessage("agent", "ok")
	for k, v := range a.metadata {
		r.Metadata[k] = v
	}
	r.Metadata["model"] = a.model
	r.Metadata["usage"] = a.usage
	return r, nil
}

func ptr(f float64) *float64 { return &f }

func newLimiter(t *testing.T, cfg BudgetLimiterConfig) (*BudgetLimiter, *CostTracker) {
	t.Helper()
	tracker := NewCostTracker(nil)
	l, err := NewBudgetLimiter(tracker, &cfg)
	if err != nil {
		t.Fatal(err)
	}
	return l, tracker
}

// jsonRoundTrip returns m after a JSON encode/decode, which turns every number
// into float64, as a remote agent's metadata arrives.
func jsonRoundTrip(t *testing.T, m map[string]interface{}) map[string]interface{} {
	t.Helper()
	b, err := json.Marshal(m)
	if err != nil {
		t.Fatal(err)
	}
	var out map[string]interface{}
	if err := json.Unmarshal(b, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// TestRecordsCostForEveryAdapterUsageShape feeds the usage metadata each Go LLM
// adapter produces (key names and value types taken from adapter/llm) through
// BudgetLimiter. Before #1114 the Bedrock, Gemini and Anthropic shapes all
// recorded $0.
func TestRecordsCostForEveryAdapterUsageShape(t *testing.T) {
	cases := []struct {
		adapter string
		model   string
		usage   map[string]interface{}
		want    float64
	}{
		{
			// adapter/llm/bedrock.go: aws.ToInt32, plus cache counts
			adapter: "bedrock", model: "us.anthropic.claude-sonnet-5",
			usage: map[string]interface{}{
				"prompt_tokens": int32(1_000_000), "completion_tokens": int32(1_000_000), "total_tokens": int32(2_000_000),
				"cache_read_tokens": int32(1_000_000), "cache_creation_tokens": int32(1_000_000),
			},
			want: 2.00 + 10.00 + 0.20 + 2.50,
		},
		{
			// adapter/llm/anthropic.go: input_tokens/output_tokens, int
			adapter: "anthropic", model: "claude-sonnet-5",
			usage: map[string]interface{}{"input_tokens": 1_000_000, "output_tokens": 1_000_000},
			want:  12.00,
		},
		{
			// adapter/llm/gemini.go: int32 from the genai SDK
			adapter: "gemini", model: "gemini-pro",
			usage: map[string]interface{}{"prompt_tokens": int32(1_000_000), "completion_tokens": int32(1_000_000)},
			want:  2.00,
		},
		{
			// adapter/llm/openai.go reports the served, dated model ID. Before
			// the ISO-date rule this was unknown, so a hard cap raised
			// UnknownModelError on every OpenAI response.
			adapter: "openai (dated served model)", model: "gpt-4o-2024-08-06",
			usage: map[string]interface{}{"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000},
			want:  12.50,
		},
		{
			adapter: "openai", model: "gpt-4o",
			usage: map[string]interface{}{"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000, "total_tokens": 2_000_000},
			want:  12.50,
		},
		{
			// adapter/llm/ollama.go and litellm.go: int
			adapter: "ollama", model: "gpt-3.5-turbo",
			usage: map[string]interface{}{"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000},
			want:  2.00,
		},
		{
			adapter: "remote (JSON round-trip, float64)", model: "us.anthropic.claude-sonnet-5",
			usage: jsonRoundTrip(t, map[string]interface{}{"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000}),
			want:  12.00,
		},
	}
	for _, tc := range cases {
		t.Run(tc.adapter, func(t *testing.T) {
			l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(1000), Action: "error"})
			agent := l.Wrap(&usageAgent{model: tc.model, usage: tc.usage})

			if _, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi")); err != nil {
				t.Fatalf("Process: %v", err)
			}
			got, _ := tracker.GetGlobalCost(context.Background(), nil, nil)
			if !approx(got, tc.want) {
				t.Errorf("recorded $%.4f, want $%.4f", got, tc.want)
			}
		})
	}
}

// TestIssue1114Reproduction is the reproduction from #1114: Bedrock usage
// (int32, inference-profile model ID) under a $0.50 hard global budget.
// Before the fix three calls recorded $0.0000 and none failed.
func TestIssue1114Reproduction(t *testing.T) {
	l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(0.50), Action: "error"})
	agent := l.Wrap(&usageAgent{
		model: "us.anthropic.claude-sonnet-5",
		usage: map[string]interface{}{
			"prompt_tokens": int32(1_000_000), "completion_tokens": int32(1_000_000), "total_tokens": int32(2_000_000),
		},
	})
	ctx := context.Background()

	if _, err := agent.Process(ctx, agenkit.NewMessage("user", "1")); err != nil {
		t.Fatalf("first call: %v", err)
	}
	if got, _ := tracker.GetGlobalCost(ctx, nil, nil); !approx(got, 12.00) {
		t.Fatalf("after one call: $%.4f recorded, want $12.00", got)
	}

	_, err := agent.Process(ctx, agenkit.NewMessage("user", "2"))
	var exceeded *BudgetExceededError
	if !errors.As(err, &exceeded) {
		t.Fatalf("second call: err = %v, want *BudgetExceededError", err)
	}
}

func TestUnknownModelUnderHardCapFailsAndRecordsConservatively(t *testing.T) {
	l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(100), Action: "error"})
	agent := l.Wrap(&usageAgent{
		model: "meta.llama3-1-70b-instruct-v1:0",
		usage: map[string]interface{}{"prompt_tokens": int32(1_000_000), "completion_tokens": int32(0)},
	})

	resp, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi"))
	var unknown *UnknownModelError
	if !errors.As(err, &unknown) || unknown.Model != "meta.llama3-1-70b-instruct-v1:0" {
		t.Fatalf("err = %v, want *UnknownModelError for the model", err)
	}
	if resp != nil {
		t.Error("response returned alongside the error")
	}
	// Recorded at the highest known input rate ($15/M), not the $0.01/M default.
	if got, _ := tracker.GetGlobalCost(context.Background(), nil, nil); !approx(got, 15.00) {
		t.Errorf("recorded $%.4f, want $15.00 (MaxRates)", got)
	}
}

func TestUnknownModelPolicies(t *testing.T) {
	cases := []struct {
		name   string
		action string
		policy string
		want   float64
	}{
		{"hard cap, explicit default_price", "error", UnknownModelDefaultPrice, 0.01},
		{"warning action defaults to default_price (pre-0.92.4 behaviour)", "warning", "", 0.01},
		{"max_known_price", "warning", UnknownModelMaxKnownPrice, 15.00},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(100), Action: tc.action, UnknownModelPolicy: tc.policy})
			agent := l.Wrap(&usageAgent{model: "local-model", usage: map[string]interface{}{"prompt_tokens": 1_000_000}})

			if _, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi")); err != nil {
				t.Fatalf("Process: %v", err)
			}
			if got, _ := tracker.GetGlobalCost(context.Background(), nil, nil); !approx(got, tc.want) {
				t.Errorf("recorded $%.4f, want $%.4f", got, tc.want)
			}
		})
	}
}

func TestPricingAModelClearsUnknownModelError(t *testing.T) {
	l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(100), Action: "error"})
	tracker.Pricing().SetRates("local-model", ModelRates{}) // a free local model
	agent := l.Wrap(&usageAgent{model: "local-model", usage: map[string]interface{}{"prompt_tokens": 1_000_000}})

	if _, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi")); err != nil {
		t.Fatalf("Process: %v", err)
	}
}

func TestInvalidUnknownModelPolicy(t *testing.T) {
	_, err := NewBudgetLimiter(NewCostTracker(nil), &BudgetLimiterConfig{Action: "error", UnknownModelPolicy: "free"})
	if err == nil {
		t.Fatal("NewBudgetLimiter accepted an invalid UnknownModelPolicy")
	}
}

func TestRecordedCostCarriesCacheBreakdown(t *testing.T) {
	tracker := NewCostTracker(nil)
	cost, err := tracker.RecordUsage(context.Background(), "s", "a", "global.anthropic.claude-opus-5-5",
		agenkit.Usage{PromptTokens: 1_000_000, CacheReadTokens: 1_000_000, CacheCreationTokens: 1_000_000}, nil)
	if err != nil {
		t.Fatal(err)
	}
	// Opus 5.5: $4 input, $0.20 cache read, $5 5m cache write.
	if !approx(cost.InputCost, 4.00) || !approx(cost.CacheReadCost, 0.20) || !approx(cost.CacheCreationCost, 5.00) || !approx(cost.TotalCost, 9.20) {
		t.Errorf("cost = %+v", cost)
	}
	m := cost.ToMap()
	if m["cache_read_tokens"] != 1_000_000 || m["cache_creation_cost"] != 5.00 {
		t.Errorf("ToMap missing cache fields: %v", m)
	}
}

// TestBudgetWarningRecordsBedrockCost covers the same parsing defect in
// BudgetWarning, which had its own copy of the int/float64-only extraction.
func TestBudgetWarningRecordsBedrockCost(t *testing.T) {
	tracker := NewCostTracker(nil)
	w := NewBudgetWarning(tracker, &BudgetWarningConfig{GlobalBudget: ptr(1), UnknownModelPolicy: "error"})
	agent := w.Wrap(&usageAgent{
		model: "us.anthropic.claude-sonnet-5",
		usage: map[string]interface{}{"prompt_tokens": int32(1_000_000), "completion_tokens": int32(1_000_000)},
	})
	if _, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi")); err != nil {
		t.Fatalf("Process: %v", err)
	}
	if got, _ := tracker.GetGlobalCost(context.Background(), nil, nil); !approx(got, 12.00) {
		t.Errorf("recorded $%.4f, want $12.00", got)
	}
}

// hardCapUsage is one million input and one million output tokens.
var hardCapUsage = map[string]interface{}{"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000}

// TestFreeSystemsUnderHardCap covers #1148: no price table lists a local
// model, so before the fix a hard cap with the "error" policy raised
// UnknownModelError on every Ollama call and recorded it at the highest known
// rates. A free response costs $0, never raises, and still records its tokens.
func TestFreeSystemsUnderHardCap(t *testing.T) {
	cases := []struct {
		name     string
		model    string
		metadata map[string]interface{}
	}{
		{
			// adapter/llm/ollama.go's default model and the system it stamps
			name: "ollama adapter default", model: "llama2",
			metadata: map[string]interface{}{agenkit.MetadataKeyGenAISystem: "ollama"},
		},
		{
			name: "system matched case-insensitively", model: "mistral",
			metadata: map[string]interface{}{agenkit.MetadataKeyGenAISystem: "Ollama"},
		},
		{name: "LiteLLM ollama/ model ID", model: "ollama/llama2"},
		{name: "LiteLLM ollama_chat/ model ID", model: "ollama_chat/llama3.3"},
		{
			// adapter/llm/litellm.go stamps the route prefix as the system;
			// the served model may be bare.
			name: "LiteLLM ollama_chat system, bare model ID", model: "llama2",
			metadata: map[string]interface{}{agenkit.MetadataKeyGenAISystem: "ollama_chat"},
		},
		{
			// LiteLLM may report the served model without its routing prefix;
			// the requested model still carries it.
			name: "LiteLLM prefix on the requested model only", model: "llama2",
			metadata: map[string]interface{}{
				agenkit.MetadataKeyGenAISystem:  "ollama_chat",
				agenkit.MetadataKeyRequestModel: "ollama_chat/llama2",
			},
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := context.Background()
			l, tracker := newLimiter(t, BudgetLimiterConfig{
				GlobalBudget: ptr(1), Action: "error", UnknownModelPolicy: UnknownModelErrorPolicy,
			})
			agent := l.Wrap(&usageAgent{model: tc.model, usage: hardCapUsage, metadata: tc.metadata})

			// Two calls: the second would hit the $1 cap had the first been
			// charged at any known rate.
			for i := 1; i <= 2; i++ {
				resp, err := agent.Process(ctx, agenkit.NewMessage("user", "hi"))
				if err != nil {
					t.Fatalf("call %d: %v", i, err)
				}
				if resp == nil {
					t.Fatalf("call %d: nil response", i)
				}
			}

			costs, err := tracker.storage.Query(ctx, "", "", nil, nil)
			if err != nil {
				t.Fatal(err)
			}
			if len(costs) != 2 {
				t.Fatalf("%d cost records, want 2", len(costs))
			}
			for _, c := range costs {
				if c.TotalCost != 0 {
					t.Errorf("recorded $%.4f, want $0", c.TotalCost)
				}
				if c.InputTokens != 1_000_000 || c.OutputTokens != 1_000_000 {
					t.Errorf("tokens = %d in / %d out, want 1000000 / 1000000", c.InputTokens, c.OutputTokens)
				}
			}
		})
	}
}

// TestUnknownCloudModelStillRaisesUnderHardCap is the negative control for
// TestFreeSystemsUnderHardCap: an unpriced model is free only when it runs on
// a free system, not because its name looks local.
func TestUnknownCloudModelStillRaisesUnderHardCap(t *testing.T) {
	cases := []struct {
		name     string
		model    string
		metadata map[string]interface{}
	}{
		{
			name: "unpriced OpenAI model", model: "gpt-7-preview",
			metadata: map[string]interface{}{agenkit.MetadataKeyGenAISystem: "openai"},
		},
		{
			name: "Llama on Bedrock", model: "meta.llama3-1-70b-instruct-v1:0",
			metadata: map[string]interface{}{agenkit.MetadataKeyGenAISystem: "aws.bedrock"},
		},
		{name: "local-looking model name, no system", model: "llama2"},
		{
			name: "LiteLLM non-Ollama prefix", model: "together_ai/llama2",
			metadata: map[string]interface{}{agenkit.MetadataKeyGenAISystem: "together_ai"},
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			l, tracker := newLimiter(t, BudgetLimiterConfig{
				GlobalBudget: ptr(100), Action: "error", UnknownModelPolicy: UnknownModelErrorPolicy,
			})
			agent := l.Wrap(&usageAgent{model: tc.model, usage: hardCapUsage, metadata: tc.metadata})

			_, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi"))
			var unknown *UnknownModelError
			if !errors.As(err, &unknown) {
				t.Fatalf("err = %v, want *UnknownModelError", err)
			}
			// MaxRates: $15 input + $75 output.
			if got, _ := tracker.GetGlobalCost(context.Background(), nil, nil); !approx(got, 90.00) {
				t.Errorf("recorded $%.4f, want $90.00 (MaxRates)", got)
			}
		})
	}
}

// TestExplicitRatesBeatFreeSystems: rates the user sets with SetRates or
// UpdatePricing come before the free rule, so a local model that does cost
// money (e.g. on rented hardware) can be charged. Rates set for another model
// leave the free rule alone.
func TestExplicitRatesBeatFreeSystems(t *testing.T) {
	ollama := map[string]interface{}{agenkit.MetadataKeyGenAISystem: "ollama"}
	cases := []struct {
		name     string
		price    func(*ModelPricing)
		model    string
		metadata map[string]interface{}
		want     float64
	}{
		{
			name:  "SetRates on the Ollama default",
			price: func(p *ModelPricing) { p.SetRates("llama2", ModelRates{Input: 0.50, Output: 1.00}) },
			model: "llama2", metadata: ollama, want: 1.50,
		},
		{
			name:  "UpdatePricing on a LiteLLM ollama/ ID",
			price: func(p *ModelPricing) { p.UpdatePricing("ollama/llama2", 0.50, 1.00) },
			model: "ollama/llama2", want: 1.50,
		},
		{
			name:  "rates for another model",
			price: func(p *ModelPricing) { p.SetRates("mistral", ModelRates{Input: 0.50, Output: 1.00}) },
			model: "llama2", metadata: ollama, want: 0,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			l, tracker := newLimiter(t, BudgetLimiterConfig{
				GlobalBudget: ptr(100), Action: "error", UnknownModelPolicy: UnknownModelErrorPolicy,
			})
			tc.price(tracker.Pricing())
			agent := l.Wrap(&usageAgent{model: tc.model, usage: hardCapUsage, metadata: tc.metadata})

			if _, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi")); err != nil {
				t.Fatalf("Process: %v", err)
			}
			if got, _ := tracker.GetGlobalCost(context.Background(), nil, nil); !approx(got, tc.want) {
				t.Errorf("recorded $%.4f, want $%.4f", got, tc.want)
			}
		})
	}
}

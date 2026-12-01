package budget

import (
	"math"
	"testing"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

func approx(a, b float64) bool { return math.Abs(a-b) < 1e-9 }

func TestNormalizeModelID(t *testing.T) {
	cases := map[string]string{
		"claude-sonnet-5":                            "claude-sonnet-5",
		"us.anthropic.claude-sonnet-5":               "claude-sonnet-5",
		"eu.anthropic.claude-opus-5-5":               "claude-opus-5-5",
		"apac.anthropic.claude-haiku-4-5":            "claude-haiku-4-5",
		"global.anthropic.claude-sonnet-5-5":         "claude-sonnet-5-5",
		"anthropic.claude-sonnet-4-5-20250929-v1:0":  "claude-sonnet-4-5",
		"us.anthropic.claude-opus-4-1-20250805-v1:0": "claude-opus-4-1",
		"claude-sonnet-4-20250514":                   "claude-sonnet-4",
		"claude-opus-4-5@20251101":                   "claude-opus-4-5",
		"arn:aws:bedrock:us-east-1:123456789012:inference-profile/global.anthropic.claude-opus-5-5": "claude-opus-5-5",
		"meta.llama3-1-70b-instruct-v1:0": "meta.llama3-1-70b-instruct",
		"gpt-4o":                          "gpt-4o",
		"gpt-4o-2024-08-06":               "gpt-4o",
		"o3-2025-04-16":                   "o3",
	}
	for in, want := range cases {
		if got := NormalizeModelID(in); got != want {
			t.Errorf("NormalizeModelID(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestRatesResolvesBedrockAndDatedIDs(t *testing.T) {
	p := NewModelPricing()
	for _, id := range []string{
		"claude-sonnet-5",
		"us.anthropic.claude-sonnet-5",
		"global.anthropic.claude-sonnet-5",
		"arn:aws:bedrock:us-west-2:1:inference-profile/us.anthropic.claude-sonnet-5",
	} {
		r, ok := p.Rates(id)
		if !ok {
			t.Fatalf("Rates(%q) unknown", id)
		}
		if r.Input != 2.00 || r.Output != 10.00 {
			t.Errorf("Rates(%q) = %+v, want Sonnet 5 $2/$10", id, r)
		}
	}
	if _, ok := p.Rates("default"); ok {
		t.Error(`Rates("default") reported known; "default" is the fallback, not a model`)
	}
	if _, ok := p.Rates("meta.llama3-1-70b-instruct-v1:0"); ok {
		t.Error("an unpriced Bedrock model reported known")
	}
}

func TestSetRatesExactIDBeatsNormalizedMatch(t *testing.T) {
	p := NewModelPricing()
	p.SetRates("us.anthropic.claude-sonnet-5", ModelRates{Input: 2.20, Output: 11.00})

	exact, _ := p.Rates("us.anthropic.claude-sonnet-5")
	base, _ := p.Rates("claude-sonnet-5")
	if exact.Input != 2.20 || base.Input != 2.00 {
		t.Errorf("exact = %+v, base = %+v; want the exact override only for the exact ID", exact, base)
	}
}

func TestCalculateUsesNormalizedRates(t *testing.T) {
	p := NewModelPricing()
	got, err := p.Calculate("us.anthropic.claude-opus-5-5", 1_000_000, "output")
	if err != nil {
		t.Fatal(err)
	}
	if !approx(got, 20.00) {
		t.Errorf("Calculate = %v, want 20.00 (Opus 5.5 output)", got)
	}
}

func TestCostPricesCacheTokens(t *testing.T) {
	p := NewModelPricing()
	r, _ := p.Rates("claude-sonnet-5")
	c := r.cost(agenkit.Usage{
		PromptTokens:        1_000_000,
		CompletionTokens:    1_000_000,
		CacheReadTokens:     1_000_000,
		CacheCreationTokens: 1_000_000,
	})
	// Sonnet 5: $2 input, $10 output, $0.20 cache read, $2.50 5m cache write.
	if !approx(c.input, 2.00) || !approx(c.output, 10.00) || !approx(c.cacheRead, 0.20) || !approx(c.cacheWrite, 2.50) {
		t.Errorf("cost = %+v, want input 2, output 10, cache read 0.20, cache write 2.50", c)
	}
}

func TestCostDerivesCacheRatesWhenUnset(t *testing.T) {
	r := ModelRates{Input: 10.00, Output: 20.00}
	c := r.cost(agenkit.Usage{CacheReadTokens: 1_000_000, CacheCreationTokens: 1_000_000})
	if !approx(c.cacheRead, 1.00) || !approx(c.cacheWrite, 12.50) {
		t.Errorf("cost = %+v, want derived 0.1x read (1.00) and 1.25x write (12.50)", c)
	}
}

func TestHaiku55LongContextTier(t *testing.T) {
	p := NewModelPricing()
	r, _ := p.Rates("claude-haiku-5-5")

	short := r.cost(agenkit.Usage{PromptTokens: 100_000, CompletionTokens: 1_000_000})
	if !approx(short.output, 0.50) {
		t.Errorf("prompt of exactly 100,000: output cost %v, want 0.50 (standard tier)", short.output)
	}

	// Cache tokens count toward prompt length: 60k input + 50k cache read > 100k.
	long := r.cost(agenkit.Usage{PromptTokens: 60_000, CacheReadTokens: 50_000, CompletionTokens: 1_000_000})
	if !approx(long.output, 2.50) || !approx(long.cacheRead, 50_000.0/1_000_000*0.05) {
		t.Errorf("prompt over 100,000: cost %+v, want long-context output 2.50 and cache read at $0.05", long)
	}
}

func TestMaxRatesCoversLongContextAndCache(t *testing.T) {
	m := NewModelPricing().MaxRates()
	// Highest list prices in the table: Opus 4/4.1 input $15, output $75,
	// cache write $18.75, cache read $1.50.
	if m.Input != 15.00 || m.Output != 75.00 || m.CacheWrite != 18.75 || m.CacheRead != 1.50 {
		t.Errorf("MaxRates = %+v", m)
	}
}

// TestCurrentOpenAIAndGeminiDefaultsArePriced covers the rows added in #1149:
// gemini-3.6-flash, the v0.92.7 Gemini default, priced at Google's 2027-01-01
// rate (the higher of its two), and gpt-6-luna, priced ahead of the v0.92.8
// OpenAI default switch (#1190).
func TestCurrentOpenAIAndGeminiDefaultsArePriced(t *testing.T) {
	p := NewModelPricing()
	cases := map[string]map[string]float64{
		"gpt-6-luna":            {"input": 0.10, "output": 0.50, "cache_read": 0.01},
		"gpt-6-luna-2026-10-01": {"input": 0.10, "output": 0.50, "cache_read": 0.01},
		"gemini-3.6-flash":      {"input": 1.50, "output": 7.50, "cache_read": 0.15},
	}
	for model, want := range cases {
		got := p.GetModelPricing(model)
		if got == nil {
			t.Errorf("%s: no price", model)
			continue
		}
		for k, v := range want {
			if !approx(got[k], v) {
				t.Errorf("%s %s = %v, want %v", model, k, got[k], v)
			}
		}
	}
}

func TestGetModelPricingIncludesCacheRates(t *testing.T) {
	got := NewModelPricing().GetModelPricing("us.anthropic.claude-opus-5-5")
	want := map[string]float64{"input": 4.00, "output": 20.00, "cache_read": 0.20, "cache_write": 5.00}
	for k, v := range want {
		if !approx(got[k], v) {
			t.Errorf("GetModelPricing[%s] = %v, want %v", k, got[k], v)
		}
	}
	if NewModelPricing().GetModelPricing("no-such-model") != nil {
		t.Error("GetModelPricing of an unknown model should be nil")
	}
}

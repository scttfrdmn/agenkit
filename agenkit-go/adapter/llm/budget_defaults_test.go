package llm

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
	"github.com/scttfrdmn/agenkit/agenkit-go/budget"
)

// responseAgent returns a fixed response, as an agent built on an LLM adapter does.
type responseAgent struct{ response *agenkit.Message }

func (a *responseAgent) Name() string           { return "response-agent" }
func (a *responseAgent) Capabilities() []string { return nil }
func (a *responseAgent) Introspect() *agenkit.IntrospectionResult {
	return agenkit.DefaultIntrospectionResult(a)
}
func (a *responseAgent) Process(_ context.Context, _ *agenkit.Message) (*agenkit.Message, error) {
	return a.response, nil
}

// hardCapped wraps a response in a BudgetLimiter with a hard cap and the
// "error" unknown-model policy, processes it once, and returns the cost
// records and Process's error.
func hardCapped(t *testing.T, response *agenkit.Message) ([]*budget.Cost, error) {
	t.Helper()
	globalCap := 1000.0
	storage := budget.NewMemoryStorage()
	limiter, err := budget.NewBudgetLimiter(budget.NewCostTracker(storage), &budget.BudgetLimiterConfig{
		GlobalBudget:       &globalCap,
		Action:             "error",
		UnknownModelPolicy: budget.UnknownModelErrorPolicy,
	})
	if err != nil {
		t.Fatal(err)
	}
	_, processErr := limiter.Wrap(&responseAgent{response: response}).Process(context.Background(), agenkit.NewMessage("user", "hi"))
	costs, err := storage.Query(context.Background(), "", "", nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	return costs, processErr
}

// TestDefaultModelsArePricedUnderHardCap is the #1149 guard: each adapter's
// default model must be the current one and must price under a hard cap with
// the "error" policy, or be free (#1148). Since #1131 an unpriced default fails
// every call.
func TestDefaultModelsArePricedUnderHardCap(t *testing.T) {
	ctx := context.Background()
	t.Setenv("AWS_PROFILE", "")
	bedrock, err := NewBedrockLLM(ctx, BedrockConfig{AccessKeyID: "test", SecretAccessKey: "test"})
	if err != nil {
		t.Fatal(err)
	}
	gemini, err := NewGeminiLLM("test-key", "")
	if err != nil {
		t.Fatal(err)
	}
	litellm := NewLiteLLMLLM("", "")

	cases := []struct {
		name   string
		llm    LLM
		want   string
		system string // the gen_ai_system the adapter stamps on its responses
		free   bool
	}{
		{"anthropic", NewAnthropicLLM("test-key", ""), "claude-sonnet-5-5", "anthropic", false},
		{"bedrock", bedrock, "us.anthropic.claude-sonnet-5-5", "aws.bedrock", false},
		{"openai", NewOpenAILLM("test-key", ""), "gpt-6-luna", "openai", false},
		{"gemini", gemini, "gemini-3.6-flash", "gcp.gemini", false},
		{"litellm", litellm, "gpt-6-luna", litellmProviderPrefix(litellm.Model()), false},
		{"ollama", NewOllamaLLM("", ""), "llama2", "ollama", true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			model := tc.llm.Model()
			if model != tc.want {
				t.Errorf("default model = %q, want %q", model, tc.want)
			}

			response := agenkit.NewMessage("agent", "ok")
			response.Metadata["model"] = model
			response.Metadata[agenkit.MetadataKeyGenAISystem] = tc.system
			response.Metadata[agenkit.MetadataKeyRequestModel] = model
			response.Metadata["usage"] = map[string]interface{}{"prompt_tokens": 1000, "completion_tokens": 1000}

			costs, err := hardCapped(t, response)
			var unknown *budget.UnknownModelError
			if errors.As(err, &unknown) {
				t.Fatalf("default model %q has no price: %v", model, err)
			}
			if err != nil {
				t.Fatal(err)
			}
			if len(costs) != 1 {
				t.Fatalf("%d cost records, want 1", len(costs))
			}
			switch got := costs[0].TotalCost; {
			case tc.free && got != 0:
				t.Errorf("free default %q recorded $%v, want $0", model, got)
			case !tc.free && got <= 0:
				t.Errorf("default %q recorded $%v, want a positive cost", model, got)
			}
		})
	}
}

// TestOllamaResponseIsFreeUnderHardCap runs a real Ollama Complete against a
// fake server and feeds the response through a hard-capped BudgetLimiter.
// Before #1148 the default model (llama2) had no price, so this raised
// UnknownModelError.
func TestOllamaResponseIsFreeUnderHardCap(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]interface{}{
			"model":             "llama2:latest",
			"message":           map[string]string{"role": "assistant", "content": "hi"},
			"done":              true,
			"prompt_eval_count": 12,
			"eval_count":        34,
		})
	}))
	defer srv.Close()

	response, err := NewOllamaLLM("", srv.URL).Complete(context.Background(), []*agenkit.Message{agenkit.NewMessage("user", "hi")})
	if err != nil {
		t.Fatal(err)
	}
	if got := response.Metadata[agenkit.MetadataKeyGenAISystem]; got != "ollama" {
		t.Fatalf("gen_ai_system = %v, want ollama", got)
	}

	costs, err := hardCapped(t, response)
	if err != nil {
		t.Fatalf("hard cap rejected an Ollama response: %v", err)
	}
	if len(costs) != 1 {
		t.Fatalf("%d cost records, want 1", len(costs))
	}
	if c := costs[0]; c.TotalCost != 0 || c.InputTokens != 12 || c.OutputTokens != 34 {
		t.Errorf("recorded $%v for %d/%d tokens, want $0 for 12/34", c.TotalCost, c.InputTokens, c.OutputTokens)
	}
}

// TestLiteLLMOllamaRoutesAreFreeUnderHardCap runs a real LiteLLM Complete
// against a fake proxy that, as LiteLLM can, reports the served model without
// its route prefix. The adapter stamps the prefix as gen_ai_system, so the
// response is free under a hard cap.
func TestLiteLLMOllamaRoutesAreFreeUnderHardCap(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]interface{}{
			"id":    "chatcmpl-1",
			"model": "llama2",
			"choices": []map[string]interface{}{{
				"index": 0, "finish_reason": "stop",
				"message": map[string]string{"role": "assistant", "content": "hi"},
			}},
			"usage": map[string]int{"prompt_tokens": 5, "completion_tokens": 7, "total_tokens": 12},
		})
	}))
	defer srv.Close()

	for route, system := range map[string]string{"ollama/llama2": "ollama", "ollama_chat/llama2": "ollama_chat"} {
		t.Run(route, func(t *testing.T) {
			response, err := NewLiteLLMLLM(srv.URL, route).Complete(context.Background(), []*agenkit.Message{agenkit.NewMessage("user", "hi")})
			if err != nil {
				t.Fatal(err)
			}
			if got := response.Metadata[agenkit.MetadataKeyGenAISystem]; got != system {
				t.Fatalf("gen_ai_system = %v, want %s", got, system)
			}
			costs, err := hardCapped(t, response)
			if err != nil {
				t.Fatalf("hard cap rejected a LiteLLM %s response: %v", route, err)
			}
			if len(costs) != 1 || costs[0].TotalCost != 0 || costs[0].InputTokens != 5 {
				t.Errorf("costs = %+v, want one $0 record with 5 input tokens", costs)
			}
		})
	}
}

// TestOllamaStreamChunksCarryGenAISystem checks that streamed chunks are marked
// as Ollama too, so a budget reading the final chunk prices it at $0.
func TestOllamaStreamChunksCarryGenAISystem(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		enc := json.NewEncoder(w)
		_ = enc.Encode(map[string]interface{}{"model": "llama2", "message": map[string]string{"role": "assistant", "content": "h"}})
		_ = enc.Encode(map[string]interface{}{"model": "llama2", "message": map[string]string{"role": "assistant", "content": "i"}, "done": true})
	}))
	defer srv.Close()

	stream, err := NewOllamaLLM("", srv.URL).Stream(context.Background(), []*agenkit.Message{agenkit.NewMessage("user", "hi")})
	if err != nil {
		t.Fatal(err)
	}
	n := 0
	for chunk := range stream {
		n++
		if got := chunk.Metadata[agenkit.MetadataKeyGenAISystem]; got != "ollama" {
			t.Errorf("chunk %d: gen_ai_system = %v, want ollama", n, got)
		}
	}
	if n != 2 {
		t.Errorf("%d chunks, want 2", n)
	}
}

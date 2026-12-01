package budget

import (
	"context"
	"errors"
	"fmt"
	"testing"
	"time"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// streamingUsageAgent streams chunks that each carry the cumulative usage so
// far, as providers that repeat usage on every event do. The last chunk's
// usage is the usageAgent's, so the whole stream costs what one Process call
// does.
type streamingUsageAgent struct {
	usageAgent
	chunks  int
	err     error // sent after the chunks when set
	streams int   // Stream calls
}

func (a *streamingUsageAgent) Stream(ctx context.Context, _ *agenkit.Message) (<-chan *agenkit.Message, <-chan error) {
	a.streams++
	out := make(chan *agenkit.Message)
	errs := make(chan error, 1)
	go func() {
		defer close(errs)
		defer close(out)
		for i := 1; i <= a.chunks; i++ {
			m := agenkit.NewMessage("agent", fmt.Sprintf("chunk %d", i))
			m.Metadata["model"] = a.model
			usage := map[string]interface{}{}
			for k, v := range a.usage {
				usage[k] = v.(int) * i / a.chunks
			}
			m.Metadata["usage"] = usage
			select {
			case out <- m:
			case <-ctx.Done():
				return
			}
		}
		if a.err != nil {
			errs <- a.err
		}
	}()
	return out, errs
}

// optionsUsageAgent is an agenkit.OptionsAgent that records the options it got.
type optionsUsageAgent struct {
	usageAgent
	processWithCalls int
	options          *agenkit.CallOptions
}

func (a *optionsUsageAgent) ProcessWith(ctx context.Context, m *agenkit.Message, opts ...agenkit.CallOption) (*agenkit.Message, error) {
	a.processWithCalls++
	a.options = agenkit.BuildCallOptions(opts...)
	return a.Process(ctx, m)
}

// streamingOptionsUsageAgent is both.
type streamingOptionsUsageAgent struct {
	streamingUsageAgent
}

func (a *streamingOptionsUsageAgent) ProcessWith(ctx context.Context, m *agenkit.Message, _ ...agenkit.CallOption) (*agenkit.Message, error) {
	return a.Process(ctx, m)
}

// sonnet5Usage costs $12 on claude-sonnet-5: $2 input + $10 output.
var sonnet5Usage = map[string]interface{}{"prompt_tokens": 1_000_000, "completion_tokens": 1_000_000}

// stream calls Stream on the wrapped agent, which must be an
// agenkit.StreamingAgent, and drains both channels.
func stream(t *testing.T, wrapped agenkit.Agent) (chunks []string, err error) {
	t.Helper()
	sa, ok := wrapped.(agenkit.StreamingAgent)
	if !ok {
		t.Fatalf("wrapped streaming agent is not an agenkit.StreamingAgent; Stream cannot be budgeted")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	msgs, errs := sa.Stream(ctx, agenkit.NewMessage("user", "hi"))
	for m := range msgs {
		chunks = append(chunks, m.ContentString())
	}
	for e := range errs {
		if e != nil && err == nil {
			err = e
		}
	}
	return chunks, err
}

func costRecords(t *testing.T, tracker *CostTracker) []*Cost {
	t.Helper()
	costs, err := tracker.storage.Query(context.Background(), "", "", nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	return costs
}

// TestWrapPreservesCapabilities: the wrapper is a StreamingAgent or an
// OptionsAgent exactly when the agent it wraps is.
func TestWrapPreservesCapabilities(t *testing.T) {
	plain := &usageAgent{model: "claude-sonnet-5"}
	cases := []struct {
		name                    string
		agent                   agenkit.Agent
		wantStream, wantOptions bool
	}{
		{"plain agent", plain, false, false},
		{"streaming agent", &streamingUsageAgent{usageAgent: *plain}, true, false},
		{"options agent", &optionsUsageAgent{usageAgent: *plain}, false, true},
		{"streaming options agent", &streamingOptionsUsageAgent{streamingUsageAgent{usageAgent: *plain}}, true, true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			l, _ := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(10), Action: "error"})
			wrapped := l.Wrap(tc.agent)
			if _, ok := wrapped.(agenkit.StreamingAgent); ok != tc.wantStream {
				t.Errorf("wrapped is a StreamingAgent: %v, want %v", ok, tc.wantStream)
			}
			if _, ok := wrapped.(agenkit.OptionsAgent); ok != tc.wantOptions {
				t.Errorf("wrapped is an OptionsAgent: %v, want %v", ok, tc.wantOptions)
			}
			if got := agenkit.SupportsOptions(wrapped); got != tc.wantOptions {
				t.Errorf("SupportsOptions(wrapped) = %v, want %v", got, tc.wantOptions)
			}
		})
	}
}

// TestStreamIsBudgeted covers #1150: Stream is checked against the budget
// before it starts and its usage is recorded once, from the final chunk, not
// per chunk.
func TestStreamIsBudgeted(t *testing.T) {
	l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(10), Action: "error"})
	inner := &streamingUsageAgent{usageAgent: usageAgent{model: "claude-sonnet-5", usage: sonnet5Usage}, chunks: 3}
	wrapped := l.Wrap(inner)

	chunks, err := stream(t, wrapped)
	if err != nil {
		t.Fatalf("first stream: %v", err)
	}
	if want := []string{"chunk 1", "chunk 2", "chunk 3"}; fmt.Sprint(chunks) != fmt.Sprint(want) {
		t.Errorf("chunks = %q, want %q", chunks, want)
	}
	costs := costRecords(t, tracker)
	if len(costs) != 1 {
		t.Fatalf("%d cost records after one stream of 3 chunks, want 1", len(costs))
	}
	if !approx(costs[0].TotalCost, 12.00) {
		t.Errorf("recorded $%.4f, want $12.00 (the final chunk's usage)", costs[0].TotalCost)
	}

	// $12 spent against a $10 cap: the next stream is rejected before it starts.
	chunks, err = stream(t, wrapped)
	var exceeded *BudgetExceededError
	if !errors.As(err, &exceeded) {
		t.Fatalf("stream over the cap: err = %v, want *BudgetExceededError", err)
	}
	if len(chunks) != 0 {
		t.Errorf("stream over the cap delivered %d chunks", len(chunks))
	}
	if inner.streams != 1 {
		t.Errorf("inner Stream called %d times, want 1 (not for the rejected call)", inner.streams)
	}
	if n := len(costRecords(t, tracker)); n != 1 {
		t.Errorf("%d cost records, want 1", n)
	}
}

// TestStreamUnknownModelUnderHardCap: an unpriced model fails a stream as it
// fails Process, after the chunks, with usage recorded once at MaxRates.
func TestStreamUnknownModelUnderHardCap(t *testing.T) {
	l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(1000), Action: "error"})
	wrapped := l.Wrap(&streamingUsageAgent{usageAgent: usageAgent{model: "gpt-7-preview", usage: sonnet5Usage}, chunks: 2})

	chunks, err := stream(t, wrapped)
	var unknown *UnknownModelError
	if !errors.As(err, &unknown) {
		t.Fatalf("err = %v, want *UnknownModelError", err)
	}
	if len(chunks) != 2 {
		t.Errorf("%d chunks, want 2", len(chunks))
	}
	costs := costRecords(t, tracker)
	if len(costs) != 1 || !approx(costs[0].TotalCost, 90.00) {
		t.Errorf("records = %d, want 1 at $90.00 (MaxRates)", len(costs))
	}
}

// TestStreamInnerErrorIsForwarded: an inner stream error reaches the caller,
// and the usage already reported is still recorded.
func TestStreamInnerErrorIsForwarded(t *testing.T) {
	l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(1000), Action: "error"})
	boom := errors.New("boom")
	wrapped := l.Wrap(&streamingUsageAgent{usageAgent: usageAgent{model: "claude-sonnet-5", usage: sonnet5Usage}, chunks: 2, err: boom})

	_, err := stream(t, wrapped)
	if !errors.Is(err, boom) {
		t.Fatalf("err = %v, want the inner stream's error", err)
	}
	if n := len(costRecords(t, tracker)); n != 1 {
		t.Errorf("%d cost records, want 1", n)
	}
}

// TestProcessWithIsBudgeted covers #1150: ProcessWith is enforced exactly as
// Process is, and the options reach the inner agent.
func TestProcessWithIsBudgeted(t *testing.T) {
	l, tracker := newLimiter(t, BudgetLimiterConfig{GlobalBudget: ptr(10), Action: "error"})
	inner := &optionsUsageAgent{usageAgent: usageAgent{model: "claude-sonnet-5", usage: sonnet5Usage}}
	wrapped := l.Wrap(inner)
	ctx := context.Background()

	if _, err := agenkit.ProcessWithOptions(ctx, wrapped, agenkit.NewMessage("user", "hi"), agenkit.WithTemperature(0.2)); err != nil {
		t.Fatalf("first call: %v", err)
	}
	if inner.processWithCalls != 1 || inner.options == nil || inner.options.Temperature == nil || *inner.options.Temperature != 0.2 {
		t.Fatalf("inner ProcessWith calls = %d, options = %+v; the options did not reach the inner agent",
			inner.processWithCalls, inner.options)
	}
	if got, _ := tracker.GetGlobalCost(ctx, nil, nil); !approx(got, 12.00) {
		t.Errorf("recorded $%.4f, want $12.00", got)
	}

	// $12 spent against a $10 cap.
	_, err := agenkit.ProcessWithOptions(ctx, wrapped, agenkit.NewMessage("user", "hi"), agenkit.WithTemperature(0.2))
	var exceeded *BudgetExceededError
	if !errors.As(err, &exceeded) {
		t.Fatalf("ProcessWith over the cap: err = %v, want *BudgetExceededError", err)
	}
	if inner.processWithCalls != 1 {
		t.Errorf("inner ProcessWith called %d times, want 1 (not for the rejected call)", inner.processWithCalls)
	}
}

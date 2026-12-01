package evaluation

import (
	"strings"
	"testing"
	"time"
)

func validInteractionDict() map[string]interface{} {
	return map[string]interface{}{
		"interaction_id": "i-1",
		"session_id":     "s-1",
		"input_message":  map[string]interface{}{"role": "user", "content": "hi", "metadata": map[string]interface{}{}},
		"output_message": map[string]interface{}{"role": "agent", "content": "hello", "metadata": map[string]interface{}{}},
		"timestamp":      time.Now().UTC().Format(time.RFC3339),
		"latency_ms":     12.5,
		"metadata":       map[string]interface{}{},
	}
}

// TestInteractionRecordFromDictCorrupt checks that a corrupt recorded
// interaction returns an error. Each case panicked on an unchecked type
// assertion before #1175.
func TestInteractionRecordFromDictCorrupt(t *testing.T) {
	if _, err := InteractionRecordFromDict(validInteractionDict()); err != nil {
		t.Fatalf("valid record: unexpected error: %v", err)
	}

	for _, field := range []string{"interaction_id", "session_id", "input_message", "output_message", "latency_ms"} {
		t.Run("missing "+field, func(t *testing.T) {
			data := validInteractionDict()
			delete(data, field)
			_, err := InteractionRecordFromDict(data)
			if err == nil || !strings.Contains(err.Error(), field) {
				t.Fatalf("expected error naming %s, got %v", field, err)
			}
		})
		t.Run("wrong-typed "+field, func(t *testing.T) {
			data := validInteractionDict()
			data[field] = true
			_, err := InteractionRecordFromDict(data)
			if err == nil || !strings.Contains(err.Error(), field) {
				t.Fatalf("expected error naming %s, got %v", field, err)
			}
		})
	}
}

func TestSessionRecordingFromDictCorrupt(t *testing.T) {
	valid := func() map[string]interface{} {
		return map[string]interface{}{
			"session_id":   "s-1",
			"agent_name":   "agent",
			"start_time":   time.Now().UTC().Format(time.RFC3339),
			"interactions": []interface{}{validInteractionDict()},
		}
	}
	rec, err := SessionRecordingFromDict(valid())
	if err != nil {
		t.Fatalf("valid recording: unexpected error: %v", err)
	}
	if rec.InteractionCount() != 1 {
		t.Fatalf("expected 1 interaction, got %d", rec.InteractionCount())
	}

	for _, field := range []string{"session_id", "agent_name"} {
		t.Run("missing "+field, func(t *testing.T) {
			data := valid()
			delete(data, field)
			_, err := SessionRecordingFromDict(data)
			if err == nil || !strings.Contains(err.Error(), field) {
				t.Fatalf("expected error naming %s, got %v", field, err)
			}
		})
	}
}

func TestReplayMalformedInputMessage(t *testing.T) {
	replay := NewSessionReplay()
	agent := &cannedAgent{reply: "ok"}

	valid, err := InteractionRecordFromDict(validInteractionDict())
	if err != nil {
		t.Fatalf("valid record: %v", err)
	}
	results, err := replay.Replay(&SessionRecording{SessionID: "s-1", Interactions: []*InteractionRecord{valid}}, agent, "")
	if err != nil {
		t.Fatalf("valid replay: unexpected error: %v", err)
	}
	if n := len(results["interactions"].([]map[string]interface{})); n != 1 {
		t.Fatalf("expected 1 replayed interaction, got %d", n)
	}

	for name, input := range map[string]map[string]interface{}{
		"missing role":        {"content": "hi"},
		"missing content":     {"role": "user"},
		"wrong-typed content": {"role": "user", "content": 42.0},
		"metadata wrong type": {"role": "user", "content": "hi", "metadata": "oops"},
	} {
		t.Run(name, func(t *testing.T) {
			bad := *valid
			bad.InputMessage = input
			_, err := replay.Replay(&SessionRecording{SessionID: "s-1", Interactions: []*InteractionRecord{&bad}}, agent, "")
			if err == nil || !strings.Contains(err.Error(), "invalid input message") {
				t.Fatalf("expected invalid input message error, got %v", err)
			}
		})
	}
}

// nilMetadataBenchmark returns a test case whose Metadata is nil, which
// GenerateAllTestCases used to write into (#1175).
type nilMetadataBenchmark struct{}

func (nilMetadataBenchmark) Name() string        { return "nil-metadata" }
func (nilMetadataBenchmark) Description() string { return "test case without metadata" }
func (nilMetadataBenchmark) GenerateTestCases() ([]*TestCase, error) {
	return []*TestCase{{Input: "q", Expected: "a"}}, nil
}

func TestGenerateAllTestCasesNilMetadata(t *testing.T) {
	suite := NewBenchmarkSuite([]Benchmark{nilMetadataBenchmark{}}, "suite")
	cases, err := suite.GenerateAllTestCases()
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if len(cases) != 1 {
		t.Fatalf("expected 1 case, got %d", len(cases))
	}
	metadata, ok := cases[0]["metadata"].(map[string]interface{})
	if !ok || metadata["benchmark_name"] != "nil-metadata" || metadata["suite_name"] != "suite" {
		t.Fatalf("unexpected metadata: %v", cases[0]["metadata"])
	}
}

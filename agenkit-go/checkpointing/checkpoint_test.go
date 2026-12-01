package checkpointing

import (
	"strings"
	"testing"
	"time"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

func TestFromJSONRoundTrip(t *testing.T) {
	parent := "cp-0"
	original := &Checkpoint{
		CheckpointID:       "cp-1",
		SessionID:          "s-1",
		AgentName:          "agent",
		Timestamp:          time.Now().UTC().Truncate(time.Second),
		StepNumber:         3,
		State:              map[string]interface{}{"k": "v"},
		Messages:           []agenkit.Message{{Role: "user", Content: "hi"}},
		Metadata:           map[string]interface{}{"m": 1.0},
		ParentCheckpointID: &parent,
	}
	raw, err := original.ToJSON()
	if err != nil {
		t.Fatalf("ToJSON: %v", err)
	}

	got, err := FromJSON(raw)
	if err != nil {
		t.Fatalf("FromJSON: %v", err)
	}
	if got.CheckpointID != "cp-1" || got.SessionID != "s-1" || got.AgentName != "agent" || got.StepNumber != 3 {
		t.Fatalf("unexpected checkpoint: %+v", got)
	}
	if !got.Timestamp.Equal(original.Timestamp) {
		t.Errorf("timestamp: got %v, want %v", got.Timestamp, original.Timestamp)
	}
	if len(got.Messages) != 1 || got.Messages[0].ContentString() != "hi" {
		t.Errorf("messages: got %+v", got.Messages)
	}
	if got.ParentCheckpointID == nil || *got.ParentCheckpointID != parent {
		t.Errorf("parent: got %v", got.ParentCheckpointID)
	}
}

// TestFromJSONCorruptRecord checks that a corrupt or truncated checkpoint
// returns an error. Each case panicked on an unchecked type assertion before
// #1175.
func TestFromJSONCorruptRecord(t *testing.T) {
	tests := []struct {
		name    string
		json    string
		wantErr string
	}{
		{"empty object", `{}`, `"checkpoint_id"`},
		{"missing session_id", `{"checkpoint_id":"c","agent_name":"a","step_number":1}`, `"session_id"`},
		{"missing agent_name", `{"checkpoint_id":"c","session_id":"s","step_number":1}`, `"agent_name"`},
		{"wrong-typed checkpoint_id", `{"checkpoint_id":7,"session_id":"s","agent_name":"a","step_number":1}`, `"checkpoint_id"`},
		{"missing step_number", `{"checkpoint_id":"c","session_id":"s","agent_name":"a"}`, `"step_number"`},
		{"wrong-typed step_number", `{"checkpoint_id":"c","session_id":"s","agent_name":"a","step_number":"1"}`, `"step_number"`},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			_, err := FromJSON(tt.json)
			if err == nil || !strings.Contains(err.Error(), tt.wantErr) {
				t.Fatalf("expected error mentioning %s, got %v", tt.wantErr, err)
			}
		})
	}
}

package codec

import (
	"encoding/json"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// TestMessageDataFromMap covers the shared decoder that replaced unchecked
// type assertions such as messageData["role"].(string), which panicked on a
// missing or wrong-typed field (#1175).
func TestMessageDataFromMap(t *testing.T) {
	ts := "2026-01-02T03:04:05.123456789Z"

	tests := []struct {
		name    string
		input   map[string]interface{}
		want    MessageData
		wantErr string // substring of the error; empty means success
	}{
		{
			name: "all fields",
			input: map[string]interface{}{
				"role":      "user",
				"content":   "hello",
				"metadata":  map[string]interface{}{"k": "v", "n": 1.5},
				"timestamp": ts,
			},
			want: MessageData{
				Role:      "user",
				Content:   "hello",
				Metadata:  map[string]interface{}{"k": "v", "n": 1.5},
				Timestamp: ts,
			},
		},
		{
			name:  "missing metadata and timestamp default",
			input: map[string]interface{}{"role": "user", "content": "hello"},
			want:  MessageData{Role: "user", Content: "hello", Metadata: map[string]interface{}{}},
		},
		{
			name: "null metadata and timestamp default",
			input: map[string]interface{}{
				"role": "user", "content": "hello", "metadata": nil, "timestamp": nil,
			},
			want: MessageData{Role: "user", Content: "hello", Metadata: map[string]interface{}{}},
		},
		{
			name: "typed nil metadata defaults",
			input: map[string]interface{}{
				"role": "user", "content": "hello", "metadata": map[string]interface{}(nil),
			},
			want: MessageData{Role: "user", Content: "hello", Metadata: map[string]interface{}{}},
		},
		{
			name: "metadata map[string]string from gRPC",
			input: map[string]interface{}{
				"role": "agent", "content": "hi", "metadata": map[string]string{"a": "1"},
			},
			want: MessageData{Role: "agent", Content: "hi", Metadata: map[string]interface{}{"a": "1"}},
		},
		{
			name:  "empty role and content are valid strings",
			input: map[string]interface{}{"role": "", "content": ""},
			want:  MessageData{Metadata: map[string]interface{}{}},
		},
		{
			name:    "empty map",
			input:   map[string]interface{}{},
			wantErr: `missing required field "role"`,
		},
		{
			name:    "nil map",
			input:   nil,
			wantErr: `missing required field "role"`,
		},
		{
			name:    "missing role",
			input:   map[string]interface{}{"content": "hello"},
			wantErr: `missing required field "role"`,
		},
		{
			name:    "wrong-typed role",
			input:   map[string]interface{}{"role": true, "content": "hello"},
			wantErr: `field "role" must be a string, got boolean`,
		},
		{
			name:    "missing content",
			input:   map[string]interface{}{"role": "user"},
			wantErr: `missing required field "content"`,
		},
		{
			name:    "null content",
			input:   map[string]interface{}{"role": "user", "content": nil},
			wantErr: `missing required field "content"`,
		},
		{
			name:    "wrong-typed content",
			input:   map[string]interface{}{"role": "user", "content": 42.0},
			wantErr: `field "content" must be a string, got number`,
		},
		{
			name: "structured content",
			input: map[string]interface{}{
				"role":    "user",
				"content": []interface{}{map[string]interface{}{"type": "text", "text": "hi"}},
			},
			wantErr: `field "content" must be a string, got array`,
		},
		{
			name:    "metadata wrong type",
			input:   map[string]interface{}{"role": "user", "content": "hello", "metadata": "oops"},
			wantErr: `field "metadata" must be an object, got string`,
		},
		{
			name:    "metadata array",
			input:   map[string]interface{}{"role": "user", "content": "hello", "metadata": []interface{}{}},
			wantErr: `field "metadata" must be an object, got array`,
		},
		{
			name:    "timestamp wrong type",
			input:   map[string]interface{}{"role": "user", "content": "hello", "timestamp": 1700000000.0},
			wantErr: `field "timestamp" must be a string, got number`,
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got, err := MessageDataFromMap(tt.input)
			if tt.wantErr != "" {
				if err == nil {
					t.Fatalf("expected error containing %q, got %+v", tt.wantErr, got)
				}
				if !strings.Contains(err.Error(), tt.wantErr) {
					t.Fatalf("expected error containing %q, got %q", tt.wantErr, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			if !reflect.DeepEqual(got, tt.want) {
				t.Fatalf("got %+v, want %+v", got, tt.want)
			}
			if got.Metadata == nil {
				t.Fatal("metadata must default to an empty map, not nil")
			}
		})
	}
}

// TestMessageDataFromMapDefaultsTimestamp checks that a message without a
// timestamp decodes with the current time, as DecodeMessage documents.
func TestMessageDataFromMapDefaultsTimestamp(t *testing.T) {
	data, err := MessageDataFromMap(map[string]interface{}{"role": "user", "content": "hi"})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	before := time.Now().UTC()
	msg, err := DecodeMessage(data)
	if err != nil {
		t.Fatalf("DecodeMessage: %v", err)
	}
	if msg.Timestamp.Before(before.Add(-time.Second)) {
		t.Fatalf("expected a current timestamp, got %v", msg.Timestamp)
	}
}

// TestMessageDataFromMapWireRoundTrip checks that a valid message decodes
// exactly as before: EncodeMessage -> JSON -> map -> MessageDataFromMap
// yields the MessageData that was encoded.
func TestMessageDataFromMapWireRoundTrip(t *testing.T) {
	original := EncodeMessage(agenkit.NewMessage("user", "round trip").
		WithMetadata("key", "value").
		WithMetadata("count", 3))

	raw, err := json.Marshal(original)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	var m map[string]interface{}
	if err := json.Unmarshal(raw, &m); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}

	got, err := MessageDataFromMap(m)
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	want := original
	want.Metadata = map[string]interface{}{"key": "value", "count": 3.0} // JSON numbers are float64
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %+v, want %+v", got, want)
	}
}

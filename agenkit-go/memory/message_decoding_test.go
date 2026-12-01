package memory

import (
	"context"
	"testing"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// TestRedisDeserializeMessage checks the stored-record decoder: a valid record
// decodes exactly as before, and a corrupt one is an error (which Retrieve
// skips) instead of a message with empty fields (#1175).
func TestRedisDeserializeMessage(t *testing.T) {
	r := &RedisMemory{}

	t.Run("round trip", func(t *testing.T) {
		stored, err := r.serializeMessage(agenkit.Message{Role: "user", Content: "hi"}, map[string]interface{}{"importance": 0.9})
		if err != nil {
			t.Fatalf("serialize: %v", err)
		}
		msg, metadata, err := r.deserializeMessage(stored)
		if err != nil {
			t.Fatalf("deserialize: %v", err)
		}
		if msg.Role != "user" || msg.ContentString() != "hi" || metadata["importance"] != 0.9 {
			t.Fatalf("unexpected result: %+v %v", msg, metadata)
		}
	})

	t.Run("null metadata defaults to empty map", func(t *testing.T) {
		_, metadata, err := r.deserializeMessage(`{"role":"user","content":"hi","metadata":null}`)
		if err != nil {
			t.Fatalf("deserialize: %v", err)
		}
		if metadata == nil || len(metadata) != 0 {
			t.Fatalf("expected empty metadata, got %v", metadata)
		}
	})

	for _, corrupt := range []string{
		`{}`,
		`{"role":"user"}`,
		`{"content":"hi"}`,
		`{"role":"user","content":42}`,
		`{"role":"user","content":"hi","metadata":"oops"}`,
	} {
		t.Run("corrupt "+corrupt, func(t *testing.T) {
			if _, _, err := r.deserializeMessage(corrupt); err == nil {
				t.Fatal("expected an error")
			}
		})
	}
}

type fakeEndlessClient struct {
	results []map[string]interface{}
}

func (f *fakeEndlessClient) StoreContext(context.Context, string, []map[string]interface{}, map[string]interface{}) error {
	return nil
}

func (f *fakeEndlessClient) RetrieveContext(context.Context, string, string, int) ([]map[string]interface{}, error) {
	return f.results, nil
}

func (f *fakeEndlessClient) SummarizeContext(context.Context, string) (string, error) {
	return "", nil
}

func (f *fakeEndlessClient) ClearContext(context.Context, string) error { return nil }

func TestEndlessRetrieveDecodesMessages(t *testing.T) {
	mem := NewEndlessMemory(&fakeEndlessClient{results: []map[string]interface{}{
		{"role": "user", "content": "hi"},
		{"role": "assistant", "content": "hello", "metadata": map[string]interface{}{"tag": "x"}},
	}})
	got, err := mem.Retrieve(context.Background(), "s", RetrieveOptions{})
	if err != nil {
		t.Fatalf("Retrieve: %v", err)
	}
	if len(got) != 2 || got[0].Role != "user" || got[1].ContentString() != "hello" {
		t.Fatalf("unexpected messages: %+v", got)
	}
}

func TestEndlessRetrieveRejectsMalformedMessage(t *testing.T) {
	mem := NewEndlessMemory(&fakeEndlessClient{results: []map[string]interface{}{
		{"role": "user", "content": "hi"},
		{"role": "user", "content": 42},
	}})
	if _, err := mem.Retrieve(context.Background(), "s", RetrieveOptions{}); err == nil {
		t.Fatal("expected an error for a wrong-typed content field")
	}
}

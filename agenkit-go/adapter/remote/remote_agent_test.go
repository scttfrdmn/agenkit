package remote

import (
	"context"
	stderrors "errors"
	"sync"
	"testing"
	"time"

	"github.com/scttfrdmn/agenkit/agenkit-go/adapter/codec"
	adaptererrors "github.com/scttfrdmn/agenkit/agenkit-go/adapter/errors"
	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// scriptedTransport answers each request with the next canned reply, built
// from the request's ID, so a test can play a misbehaving server.
type scriptedTransport struct {
	mu      sync.Mutex
	replies []func(requestID string) *codec.Envelope
	pending []string
}

func (s *scriptedTransport) Connect(ctx context.Context) error { return nil }
func (s *scriptedTransport) Close() error                      { return nil }
func (s *scriptedTransport) IsConnected() bool                 { return true }

func (s *scriptedTransport) SendFramed(ctx context.Context, data []byte) error {
	env, err := codec.DecodeBytes(data)
	if err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.pending = append(s.pending, env.ID)
	return nil
}

func (s *scriptedTransport) ReceiveFramed(ctx context.Context) ([]byte, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.replies) == 0 || len(s.pending) == 0 {
		return nil, stderrors.New("no scripted reply")
	}
	reply := s.replies[0]
	s.replies = s.replies[1:]
	return codec.EncodeBytes(reply(s.pending[0]))
}

func messageReply(envType string, message interface{}) func(string) *codec.Envelope {
	return func(id string) *codec.Envelope {
		return &codec.Envelope{
			Version:   codec.ProtocolVersion,
			Type:      envType,
			ID:        id,
			Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
			Payload:   map[string]interface{}{"message": message},
		}
	}
}

// malformedReplies are server responses whose message would have panicked the
// client on an unchecked type assertion before #1175.
var malformedReplies = []struct {
	name    string
	message map[string]interface{}
}{
	{"wrong-typed content", map[string]interface{}{"role": "agent", "content": 42}},
	{"missing content", map[string]interface{}{"role": "agent"}},
	{"missing role", map[string]interface{}{"content": "hi"}},
	{"metadata wrong type", map[string]interface{}{"role": "agent", "content": "hi", "metadata": []interface{}{}}},
	{"timestamp wrong type", map[string]interface{}{"role": "agent", "content": "hi", "timestamp": true}},
	{"empty message", map[string]interface{}{}},
}

func TestRemoteProcessMalformedResponseReturnsError(t *testing.T) {
	for _, tc := range malformedReplies {
		t.Run(tc.name, func(t *testing.T) {
			trans := &scriptedTransport{replies: []func(string) *codec.Envelope{
				messageReply(codec.TypeResponse, tc.message),
			}}
			agent := NewRemoteAgentWithTransport("remote", trans, time.Second)

			got, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi"))
			if err == nil {
				t.Fatalf("expected an error, got message %+v", got)
			}
			var invalid *adaptererrors.InvalidMessageError
			if !stderrors.As(err, &invalid) {
				t.Fatalf("expected *InvalidMessageError, got %T: %v", err, err)
			}
		})
	}
}

func TestRemoteProcessResponseWithoutOptionalFields(t *testing.T) {
	trans := &scriptedTransport{replies: []func(string) *codec.Envelope{
		messageReply(codec.TypeResponse, map[string]interface{}{"role": "agent", "content": "hi"}),
	}}
	agent := NewRemoteAgentWithTransport("remote", trans, time.Second)

	got, err := agent.Process(context.Background(), agenkit.NewMessage("user", "hi"))
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if got.Role != "agent" || got.ContentString() != "hi" {
		t.Fatalf("unexpected message: %+v", got)
	}
	if got.Metadata == nil || len(got.Metadata) != 0 {
		t.Errorf("expected empty metadata default, got %v", got.Metadata)
	}
	if got.Timestamp.IsZero() {
		t.Error("expected timestamp to default to now")
	}
}

func TestRemoteStreamMalformedChunkReturnsError(t *testing.T) {
	for _, tc := range malformedReplies {
		t.Run(tc.name, func(t *testing.T) {
			trans := &scriptedTransport{replies: []func(string) *codec.Envelope{
				messageReply(codec.TypeStreamChunk, map[string]interface{}{"role": "agent", "content": "first"}),
				messageReply(codec.TypeStreamChunk, tc.message),
			}}
			agent := NewRemoteAgentWithTransport("remote", trans, time.Second)

			messages, errs := agent.Stream(context.Background(), agenkit.NewMessage("user", "hi"))
			var chunks []*agenkit.Message
			for m := range messages {
				chunks = append(chunks, m)
			}
			err := <-errs

			if len(chunks) != 1 || chunks[0].ContentString() != "first" {
				t.Fatalf("expected the one valid chunk before the bad one, got %+v", chunks)
			}
			var invalid *adaptererrors.InvalidMessageError
			if !stderrors.As(err, &invalid) {
				t.Fatalf("expected *InvalidMessageError, got %T: %v", err, err)
			}
		})
	}
}

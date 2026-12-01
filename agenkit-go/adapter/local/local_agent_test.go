package local

import (
	"context"
	"encoding/binary"
	stderrors "errors"
	"io"
	"net"
	"testing"
	"time"

	"github.com/scttfrdmn/agenkit/agenkit-go/adapter/codec"
	adaptererrors "github.com/scttfrdmn/agenkit/agenkit-go/adapter/errors"
	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

type echoAgent struct{}

func (echoAgent) Name() string           { return "echo" }
func (echoAgent) Capabilities() []string { return nil }
func (echoAgent) Introspect() *agenkit.IntrospectionResult {
	return &agenkit.IntrospectionResult{AgentName: "echo"}
}

func (echoAgent) Process(ctx context.Context, m *agenkit.Message) (*agenkit.Message, error) {
	return agenkit.NewMessage("agent", "Echo: "+m.ContentString()), nil
}

func (echoAgent) Stream(ctx context.Context, m *agenkit.Message) (<-chan *agenkit.Message, <-chan error) {
	messages := make(chan *agenkit.Message, 1)
	errs := make(chan error)
	messages <- agenkit.NewMessage("agent", "Echo: "+m.ContentString())
	close(messages)
	close(errs)
	return messages, errs
}

func newTestLocalAgent(t *testing.T) *LocalAgent {
	t.Helper()
	l, err := NewLocalAgent(echoAgent{}, "tcp://127.0.0.1:0")
	if err != nil {
		t.Fatalf("NewLocalAgent: %v", err)
	}
	return l
}

func requestEnvelope(method string, message interface{}) *codec.Envelope {
	return codec.CreateRequestEnvelope(method, "", map[string]interface{}{"message": message})
}

// malformedMessages are client messages that panicked the server's connection
// goroutine, and with it the whole process, on an unchecked type assertion
// before #1175.
var malformedMessages = []struct {
	name    string
	message map[string]interface{}
}{
	{"wrong-typed content", map[string]interface{}{"role": "user", "content": 42}},
	{"missing content", map[string]interface{}{"role": "user"}},
	{"missing role", map[string]interface{}{"content": "hello"}},
	{"metadata wrong type", map[string]interface{}{"role": "user", "content": "hello", "metadata": "oops"}},
	{"empty message", map[string]interface{}{}},
}

func TestProcessRequestMalformedMessage(t *testing.T) {
	l := newTestLocalAgent(t)
	for _, tc := range malformedMessages {
		t.Run(tc.name, func(t *testing.T) {
			body, err := codec.EncodeBytes(requestEnvelope("process", tc.message))
			if err != nil {
				t.Fatalf("encode: %v", err)
			}
			_, err = l.processRequest(context.Background(), body)
			var invalid *adaptererrors.InvalidMessageError
			if !stderrors.As(err, &invalid) {
				t.Fatalf("expected *InvalidMessageError, got %T: %v", err, err)
			}
		})
	}
}

func TestProcessRequestWithoutOptionalFields(t *testing.T) {
	l := newTestLocalAgent(t)
	body, err := codec.EncodeBytes(requestEnvelope("process", map[string]interface{}{"role": "user", "content": "hi"}))
	if err != nil {
		t.Fatalf("encode: %v", err)
	}
	reply, err := l.processRequest(context.Background(), body)
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	env, err := codec.DecodeBytes(reply)
	if err != nil {
		t.Fatalf("decode reply: %v", err)
	}
	msg, ok := env.Payload["message"].(map[string]interface{})
	if env.Type != codec.TypeResponse || !ok || msg["content"] != "Echo: hi" {
		t.Fatalf("unexpected reply: %+v", env)
	}
}

func TestHandleStreamRequestMalformedMessage(t *testing.T) {
	l := newTestLocalAgent(t)
	for _, tc := range malformedMessages {
		t.Run(tc.name, func(t *testing.T) {
			server, client := net.Pipe()
			defer func() { _ = client.Close() }()

			done := make(chan struct{})
			go func() {
				defer close(done)
				defer func() { _ = server.Close() }()
				l.handleStreamRequest(context.Background(), server, requestEnvelope("stream", tc.message))
			}()

			env := readFramedEnvelope(t, client)
			if env.Type != codec.TypeError || env.Payload["error_code"] != "INVALID_MESSAGE" {
				t.Fatalf("expected INVALID_MESSAGE error envelope, got %+v", env)
			}
			<-done
		})
	}
}

func readFramedEnvelope(t *testing.T, conn net.Conn) *codec.Envelope {
	t.Helper()
	if err := conn.SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatalf("set read deadline: %v", err)
	}
	var length uint32
	if err := binary.Read(conn, binary.BigEndian, &length); err != nil {
		t.Fatalf("read length prefix: %v", err)
	}
	payload := make([]byte, length)
	if _, err := io.ReadFull(conn, payload); err != nil {
		t.Fatalf("read payload: %v", err)
	}
	env, err := codec.DecodeBytes(payload)
	if err != nil {
		t.Fatalf("decode envelope: %v", err)
	}
	return env
}

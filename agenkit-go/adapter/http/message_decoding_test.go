package http

import (
	"bytes"
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/gorilla/websocket"

	"github.com/scttfrdmn/agenkit/agenkit-go/adapter/codec"
	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

// echoStreamAgent echoes the input message, both for Process and as a
// single-chunk Stream, and records what it received.
type echoStreamAgent struct {
	testHealthAgent
	got chan *agenkit.Message
}

func newEchoStreamAgent() *echoStreamAgent {
	return &echoStreamAgent{got: make(chan *agenkit.Message, 16)}
}

func (a *echoStreamAgent) Process(ctx context.Context, message *agenkit.Message) (*agenkit.Message, error) {
	a.got <- message
	return a.testHealthAgent.Process(ctx, message)
}

func (a *echoStreamAgent) Stream(ctx context.Context, message *agenkit.Message) (<-chan *agenkit.Message, <-chan error) {
	a.got <- message
	messages := make(chan *agenkit.Message, 1)
	errs := make(chan error)
	messages <- agenkit.NewMessage("assistant", "Echo: "+message.ContentString())
	close(messages)
	close(errs)
	return messages, errs
}

// newDecodingTestServer serves an HTTPAgent's real mux, so a handler panic is
// recovered by net/http and the client sees a dropped connection, exactly as a
// remote caller would (#1175).
func newDecodingTestServer(t *testing.T) (*httptest.Server, *echoStreamAgent) {
	t.Helper()
	agent := newEchoStreamAgent()
	h := NewHTTPAgentWithOptions(agent, "127.0.0.1:0", ServerOptions{EnableDefaultMiddleware: false})
	srv := httptest.NewServer(h.mux)
	t.Cleanup(srv.Close)
	return srv, agent
}

// requestBody builds a request envelope whose payload["message"] is the given
// raw value, so tests can send messages EncodeMessage would never produce.
func requestBody(t *testing.T, method string, message interface{}) []byte {
	t.Helper()
	env := codec.CreateRequestEnvelope(method, "", map[string]interface{}{"message": message})
	b, err := codec.EncodeBytes(env)
	if err != nil {
		t.Fatalf("encode request: %v", err)
	}
	return b
}

// malformedMessages are request messages each handler must reject with
// INVALID_MESSAGE instead of panicking.
var malformedMessages = []struct {
	name    string
	message map[string]interface{}
}{
	{"wrong-typed content", map[string]interface{}{"role": "user", "content": 42}},
	{"structured content", map[string]interface{}{"role": "user", "content": []interface{}{"a"}}},
	{"missing content", map[string]interface{}{"role": "user"}},
	{"missing role", map[string]interface{}{"content": "hello"}},
	{"wrong-typed role", map[string]interface{}{"role": 7, "content": "hello"}},
	{"metadata wrong type", map[string]interface{}{"role": "user", "content": "hello", "metadata": "oops"}},
	{"timestamp wrong type", map[string]interface{}{"role": "user", "content": "hello", "timestamp": 12}},
	{"empty message", map[string]interface{}{}},
}

func TestHTTPProcessDecodesMessageWithoutOptionalFields(t *testing.T) {
	srv, agent := newDecodingTestServer(t)

	// No metadata, no timestamp: both are optional on the wire.
	body := requestBody(t, "process", map[string]interface{}{"role": "user", "content": "hello"})
	resp, err := http.Post(srv.URL+"/process", "application/json", bytes.NewReader(body))
	if err != nil {
		t.Fatalf("POST /process: %v (handler panicked?)", err)
	}
	defer func() { _ = resp.Body.Close() }()

	if resp.StatusCode != http.StatusOK {
		t.Fatalf("expected 200, got %d", resp.StatusCode)
	}
	env := decodeEnvelope(t, resp.Body)
	if env.Type != codec.TypeResponse {
		t.Fatalf("expected response envelope, got %q", env.Type)
	}
	msg, ok := env.Payload["message"].(map[string]interface{})
	if !ok || msg["content"] != "Echo: hello" {
		t.Fatalf("unexpected response message: %v", env.Payload["message"])
	}

	select {
	case got := <-agent.got:
		if got.Metadata == nil || len(got.Metadata) != 0 {
			t.Errorf("expected empty metadata default, got %v", got.Metadata)
		}
		if time.Since(got.Timestamp) > time.Minute {
			t.Errorf("expected timestamp to default to now, got %v", got.Timestamp)
		}
	default:
		t.Fatal("agent never received the message")
	}
}

func TestHTTPHandlersRejectMalformedMessage(t *testing.T) {
	srv, _ := newDecodingTestServer(t)

	for _, path := range []string{"/process", "/stream"} {
		method := strings.TrimPrefix(path, "/")
		for _, tc := range malformedMessages {
			t.Run(method+"/"+tc.name, func(t *testing.T) {
				body := requestBody(t, method, tc.message)
				resp, err := http.Post(srv.URL+path, "application/json", bytes.NewReader(body))
				if err != nil {
					t.Fatalf("POST %s: %v (handler panicked?)", path, err)
				}
				defer func() { _ = resp.Body.Close() }()

				if resp.StatusCode != http.StatusBadRequest {
					t.Fatalf("expected 400, got %d", resp.StatusCode)
				}
				env := decodeEnvelope(t, resp.Body)
				if env.Type != codec.TypeError || env.Payload["error_code"] != "INVALID_MESSAGE" {
					t.Fatalf("expected INVALID_MESSAGE error envelope, got %+v", env)
				}
			})
		}
	}

	t.Run("empty body", func(t *testing.T) {
		resp, err := http.Post(srv.URL+"/process", "application/json", http.NoBody)
		if err != nil {
			t.Fatalf("POST /process: %v", err)
		}
		defer func() { _ = resp.Body.Close() }()
		if resp.StatusCode != http.StatusBadRequest {
			t.Fatalf("expected 400, got %d", resp.StatusCode)
		}
	})
}

func TestHTTPStreamDecodesMessageWithoutOptionalFields(t *testing.T) {
	srv, _ := newDecodingTestServer(t)

	body := requestBody(t, "stream", map[string]interface{}{"role": "user", "content": "hello"})
	resp, err := http.Post(srv.URL+"/stream", "application/json", bytes.NewReader(body))
	if err != nil {
		t.Fatalf("POST /stream: %v (handler panicked?)", err)
	}
	defer func() { _ = resp.Body.Close() }()

	if resp.StatusCode != http.StatusOK {
		t.Fatalf("expected 200, got %d", resp.StatusCode)
	}
	events, err := io.ReadAll(resp.Body)
	if err != nil {
		t.Fatalf("read SSE body: %v", err)
	}
	if !strings.Contains(string(events), "Echo: hello") || !strings.Contains(string(events), codec.TypeStreamEnd) {
		t.Fatalf("unexpected SSE stream: %s", events)
	}
}

func TestWebSocketRejectsMalformedMessage(t *testing.T) {
	srv, _ := newDecodingTestServer(t)
	wsURL := "ws" + strings.TrimPrefix(srv.URL, "http") + "/ws"

	conn, resp, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	if resp != nil && resp.Body != nil {
		_ = resp.Body.Close()
	}
	defer func() { _ = conn.Close() }()

	roundTrip := func(t *testing.T, body []byte) *codec.Envelope {
		t.Helper()
		if err := conn.SetWriteDeadline(time.Now().Add(5 * time.Second)); err != nil {
			t.Fatalf("set write deadline: %v", err)
		}
		if err := conn.WriteMessage(websocket.BinaryMessage, body); err != nil {
			t.Fatalf("write: %v", err)
		}
		if err := conn.SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
			t.Fatalf("set read deadline: %v", err)
		}
		_, reply, err := conn.ReadMessage()
		if err != nil {
			t.Fatalf("read: %v (handler panicked and dropped the connection?)", err)
		}
		env, err := codec.DecodeBytes(reply)
		if err != nil {
			t.Fatalf("decode reply: %v", err)
		}
		return env
	}

	// Every malformed message gets an INVALID_MESSAGE reply on the same,
	// still-open connection.
	for _, method := range []string{"process", "stream"} {
		for _, tc := range malformedMessages {
			t.Run(method+"/"+tc.name, func(t *testing.T) {
				env := roundTrip(t, requestBody(t, method, tc.message))
				if env.Type != codec.TypeError || env.Payload["error_code"] != "INVALID_MESSAGE" {
					t.Fatalf("expected INVALID_MESSAGE error envelope, got %+v", env)
				}
			})
		}
	}

	// A valid message without metadata or timestamp still succeeds afterwards.
	env := roundTrip(t, requestBody(t, "process", map[string]interface{}{"role": "user", "content": "hello"}))
	if env.Type != codec.TypeResponse {
		t.Fatalf("expected response envelope, got %+v", env)
	}
	msg, ok := env.Payload["message"].(map[string]interface{})
	if !ok || msg["content"] != "Echo: hello" {
		t.Fatalf("unexpected response message: %v", env.Payload["message"])
	}
}

func decodeEnvelope(t *testing.T, r io.Reader) *codec.Envelope {
	t.Helper()
	b, err := io.ReadAll(r)
	if err != nil {
		t.Fatalf("read body: %v", err)
	}
	env, err := codec.DecodeBytes(b)
	if err != nil {
		t.Fatalf("decode envelope %q: %v", b, err)
	}
	return env
}

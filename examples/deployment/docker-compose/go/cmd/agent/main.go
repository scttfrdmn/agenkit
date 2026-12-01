// Command agent is the Go service behind the agenkit-go container in
// ../../docker-compose.yml.
//
// It serves an agenkit agent over plain HTTP:
//
//	GET  /health   {"status":"ok"} for the compose healthcheck
//	POST /agent    {"message":{"role":"user","content":"..."}} in, the reply out
//	               (nginx routes /api/go/* here)
//	GET  /metrics  Prometheus text on PROMETHEUS_PORT (8002 in compose)
//
// The agent is an echo stand-in so the stack starts without API keys. Replace
// newAgent with your own, for example patterns.NewConversationalAgent over an
// LLM adapter.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
	"github.com/scttfrdmn/agenkit/agenkit-go/middleware"
)

// maxBodyBytes caps a request body so one client cannot exhaust memory.
const maxBodyBytes = 1 << 20

// echoAgent answers with the text it was sent.
type echoAgent struct{}

func (a *echoAgent) Name() string           { return "agenkit-go" }
func (a *echoAgent) Capabilities() []string { return []string{"echo"} }
func (a *echoAgent) Introspect() *agenkit.IntrospectionResult {
	return agenkit.DefaultIntrospectionResult(a)
}

func (a *echoAgent) Process(_ context.Context, message *agenkit.Message) (*agenkit.Message, error) {
	return agenkit.NewMessage("assistant", "Echo: "+message.ContentString()), nil
}

// newAgent builds the served agent: the echo agent behind a timeout, with
// request metrics recorded for /metrics.
func newAgent() *middleware.MetricsDecorator {
	var agent agenkit.Agent = &echoAgent{}
	agent = middleware.NewTimeoutDecorator(agent, middleware.TimeoutConfig{Timeout: 30 * time.Second})
	return middleware.NewMetricsDecorator(agent)
}

// wireMessage is the JSON shape of a message on the /agent endpoint.
type wireMessage struct {
	Role    string `json:"role"`
	Content string `json:"content"`
}

type wireBody struct {
	Message wireMessage `json:"message"`
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	if err := json.NewEncoder(w).Encode(v); err != nil {
		log.Printf("failed to write response: %v", err)
	}
}

func handleHealth(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, map[string]string{"status": "ok"})
}

func handleAgent(agent agenkit.Agent) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			writeJSON(w, http.StatusMethodNotAllowed, map[string]string{"error": "method not allowed"})
			return
		}
		var req wireBody
		if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, maxBodyBytes)).Decode(&req); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid JSON body"})
			return
		}
		if req.Message.Content == "" {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "message.content is required"})
			return
		}
		role := req.Message.Role
		if role == "" {
			role = "user"
		}
		resp, err := agent.Process(r.Context(), agenkit.NewMessage(role, req.Message.Content))
		if err != nil {
			log.Printf("agent error: %v", err)
			writeJSON(w, http.StatusInternalServerError, map[string]string{"error": "agent failed"})
			return
		}
		writeJSON(w, http.StatusOK, wireBody{Message: wireMessage{Role: resp.Role, Content: resp.ContentString()}})
	}
}

func handleMetrics(agent *middleware.MetricsDecorator) http.HandlerFunc {
	return func(w http.ResponseWriter, _ *http.Request) {
		m := agent.GetMetrics().Snapshot()
		w.Header().Set("Content-Type", "text/plain; version=0.0.4")
		if _, err := fmt.Fprintf(w,
			"# TYPE agenkit_requests_total counter\nagenkit_requests_total %d\n"+
				"# TYPE agenkit_request_errors_total counter\nagenkit_request_errors_total %d\n"+
				"# TYPE agenkit_requests_in_flight gauge\nagenkit_requests_in_flight %d\n"+
				"# TYPE agenkit_request_latency_avg_seconds gauge\nagenkit_request_latency_avg_seconds %g\n",
			m.TotalRequests, m.ErrorRequests, m.InFlightRequests, m.AverageLatency().Seconds(),
		); err != nil {
			log.Printf("failed to write metrics: %v", err)
		}
	}
}

func newServer(addr string, handler http.Handler) *http.Server {
	return &http.Server{
		Addr:              addr,
		Handler:           handler,
		ReadHeaderTimeout: 10 * time.Second,
	}
}

func envOr(key, fallback string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return fallback
}

func main() {
	agent := newAgent()

	api := http.NewServeMux()
	api.HandleFunc("/health", handleHealth)
	api.HandleFunc("/agent", handleAgent(agent))
	metrics := http.NewServeMux()
	metrics.HandleFunc("/metrics", handleMetrics(agent))

	servers := []*http.Server{
		newServer(":"+envOr("PORT", "8000"), api),
		newServer(":"+envOr("PROMETHEUS_PORT", "8002"), metrics),
	}

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	for _, srv := range servers {
		go func(srv *http.Server) {
			log.Printf("listening on %s", srv.Addr)
			if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
				log.Printf("server on %s failed: %v", srv.Addr, err)
				stop()
			}
		}(srv)
	}

	<-ctx.Done()
	log.Println("shutting down")

	shutdownCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	for _, srv := range servers {
		if err := srv.Shutdown(shutdownCtx); err != nil {
			log.Printf("shutdown of %s failed: %v", srv.Addr, err)
		}
	}
}

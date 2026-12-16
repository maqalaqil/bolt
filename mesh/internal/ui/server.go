// Package ui is the local-only controller. Worker clients never expose this API.
package ui

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"strconv"
	"time"

	"boltrun.dev/mesh/internal/cluster"
)

type service struct {
	router    *cluster.Router
	host, key string
	gate      chan struct{}
}

func randomKey() string {
	var b [32]byte
	_, err := rand.Read(b[:])
	if err != nil {
		panic(err)
	}
	return hex.EncodeToString(b[:])
}
func Start(ctx context.Context, router *cluster.Router, port int) error {
	l, err := net.Listen("tcp4", net.JoinHostPort("127.0.0.1", strconv.Itoa(port)))
	if err != nil {
		return err
	}
	defer l.Close()
	a := &service{router: router, host: l.Addr().String(), key: randomKey(), gate: make(chan struct{}, 8)}
	server := &http.Server{Handler: a, ReadHeaderTimeout: 4 * time.Second, ReadTimeout: 15 * time.Second, WriteTimeout: 3 * time.Minute, IdleTimeout: 20 * time.Second, MaxHeaderBytes: 16384, BaseContext: func(net.Listener) context.Context { return ctx }}
	url := "http://" + a.host + "/"
	fmt.Fprintln(os.Stderr, "Loopback API", url+"v1")
	// Print once to the invoking terminal. No stored bearer token or URL parameter.
	fmt.Fprintln(os.Stdout, a.key)
	go func() { <-ctx.Done(); _ = server.Close() }()
	err = server.Serve(l)
	if errors.Is(err, http.ErrServerClosed) {
		return nil
	}
	return err
}
func (a *service) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	h := w.Header()
	h.Set("Cache-Control", "no-store")
	h.Set("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
	h.Set("Referrer-Policy", "no-referrer")
	h.Set("X-Content-Type-Options", "nosniff")
	if r.Host != a.host || r.URL.RawQuery != "" || r.URL.RawPath != "" || (r.Header.Get("Origin") != "" && r.Header.Get("Origin") != "http://"+a.host) {
		http.Error(w, "denied", 403)
		return
	}
	if subtle.ConstantTimeCompare([]byte("Bearer "+a.key), []byte(r.Header.Get("Authorization"))) != 1 {
		http.Error(w, "unauthorized", 401)
		return
	}
	select {
	case a.gate <- struct{}{}:
		defer func() { <-a.gate }()
	default:
		http.Error(w, "busy", 429)
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 150*time.Second)
	defer cancel()
	r = r.WithContext(ctx)
	r.Body = http.MaxBytesReader(w, r.Body, 64<<10)
	a.completions(w, r)
}
func fail(w http.ResponseWriter, status int, err error) {
	cluster.JSON(wrap(w, status), map[string]any{"error": map[string]string{"message": err.Error()}})
}
func wrap(w http.ResponseWriter, status int) http.ResponseWriter {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	return w
}
func (a *service) completions(w http.ResponseWriter, r *http.Request) {
	if r.Method == "GET" && r.URL.Path == "/v1/models" {
		list, err := a.router.Node.Cache.List()
		if err != nil {
			http.Error(w, "catalog unavailable", 500)
			return
		}
		var items []any
		for _, m := range list {
			id := m.ID()
			if id == cluster.SampleID {
				id = "stories"
			}
			items = append(items, map[string]string{"object": "model", "id": id, "owned_by": "local"})
		}
		cluster.JSON(w, map[string]any{"object": "list", "data": items})
		return
	}
	chat := r.URL.Path == "/v1/chat/completions"
	if r.Method != "POST" || (!chat && r.URL.Path != "/v1/completions") {
		http.NotFound(w, r)
		return
	}
	var q struct {
		Model    string  `json:"model"`
		Prompt   *string `json:"prompt"`
		Messages []struct {
			Role    string `json:"role"`
			Content string `json:"content"`
		} `json:"messages"`
		Tokens      int     `json:"max_tokens"`
		Stream      bool    `json:"stream"`
		Temperature float64 `json:"temperature"`
	}
	if cluster.Decode(r.Body, &q) != nil || q.Stream || q.Temperature != 0 || q.Model == "" || chat && (q.Prompt != nil || len(q.Messages) != 1 || q.Messages[0].Role != "user") || !chat && (q.Prompt == nil || q.Messages != nil) {
		fail(w, 400, errors.New("use a single prompt or user message, non-streaming, temperature zero"))
		return
	}
	if q.Tokens == 0 {
		q.Tokens = 32
	}
	if chat {
		q.Prompt = &q.Messages[0].Content
	}
	reply, e := a.router.Generate(r.Context(), cluster.Request{Model: cluster.ModelID(q.Model), Prompt: *q.Prompt, MaxTokens: q.Tokens})
	if e != nil {
		fail(w, 422, errors.New("check model, worker capacity and prompt length"))
		return
	}
	choice := map[string]any{"index": 0, "text": reply.Text}
	kind := "text_completion"
	if chat {
		delete(choice, "text")
		choice["message"] = map[string]string{"role": "assistant", "content": reply.Text}
		kind = "chat.completion"
	}
	cluster.JSON(w, map[string]any{"id": "mesh-" + randomKey()[:20], "model": q.Model, "object": kind, "created": time.Now().Unix(), "choices": []any{choice}})
}

// Package ui is the local-only controller. Worker clients never expose this API.
package ui

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"embed"
	"encoding/hex"
	"errors"
	"fmt"
	"log"
	"net"
	"net/http"
	"os"
	"os/exec"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"boltrun.dev/mesh/internal/cluster"
	"boltrun.dev/mesh/internal/trust"
)

//go:embed index.html app.js style.css
var assets embed.FS

type service struct {
	router    *cluster.Router
	host, key string
	desktop   bool
	gate      chan struct{}
	mu        sync.Mutex
	ticket    string
	expires   time.Time
}

func randomKey() string {
	var b [32]byte
	_, err := rand.Read(b[:])
	if err != nil {
		panic(err)
	}
	return hex.EncodeToString(b[:])
}
func Start(ctx context.Context, router *cluster.Router, port int, desktop, noOpen bool) error {
	l, err := net.Listen("tcp4", net.JoinHostPort("127.0.0.1", strconv.Itoa(port)))
	if err != nil {
		return err
	}
	defer l.Close()
	a := &service{router: router, host: l.Addr().String(), key: randomKey(), desktop: desktop, gate: make(chan struct{}, 8)}
	server := &http.Server{Handler: a, ReadHeaderTimeout: 4 * time.Second, ReadTimeout: 15 * time.Second, WriteTimeout: 3 * time.Minute, IdleTimeout: 20 * time.Second, MaxHeaderBytes: 16384, BaseContext: func(net.Listener) context.Context { return ctx }}
	url := "http://" + a.host + "/"
	if desktop {
		a.ticket = randomKey()
		a.expires = time.Now().Add(90 * time.Second)
		url += "#" + a.ticket
		if noOpen || launch(url) != nil {
			fmt.Fprintln(os.Stderr, "Private sign-in link (90 seconds, single use)", url)
		}
		fmt.Fprintln(os.Stderr, "Local Mesh dashboard. Press Ctrl+C to close.")
	} else {
		fmt.Fprintln(os.Stderr, "Loopback API", url+"v1")
		// Print once to the invoking terminal. No stored bearer token or URL parameter.
		fmt.Fprintln(os.Stdout, a.key)
	}
	go func() { <-ctx.Done(); _ = server.Close() }()
	err = server.Serve(l)
	if errors.Is(err, http.ErrServerClosed) {
		return nil
	}
	return err
}
func launch(url string) error {
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "darwin":
		cmd = exec.Command("/usr/bin/open", url)
	case "windows":
		cmd = exec.Command(os.Getenv("SystemRoot")+string(os.PathSeparator)+"System32"+string(os.PathSeparator)+"rundll32.exe", "url.dll,FileProtocolHandler", url)
	case "linux":
		cmd = exec.Command("/usr/bin/xdg-open", url)
	default:
		return errors.New("open the dashboard URL manually")
	}
	if err := cmd.Start(); err != nil {
		return err
	}
	go func() { _ = cmd.Wait() }()
	return nil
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
	if a.desktop && r.Method == "GET" {
		if mime, ok := map[string]string{"/": "text/html; charset=utf-8", "/style.css": "text/css", "/app.js": "text/javascript"}[r.URL.Path]; ok {
			name := strings.TrimPrefix(r.URL.Path, "/")
			if name == "" {
				name = "index.html"
			}
			data, _ := assets.ReadFile(name)
			h.Set("Content-Type", mime)
			_, _ = w.Write(data)
			return
		}
	}
	if a.desktop && r.Method == "POST" && r.URL.Path == "/session" {
		a.mu.Lock()
		defer a.mu.Unlock()
		if a.ticket == "" || time.Now().After(a.expires) || subtle.ConstantTimeCompare([]byte(a.ticket), []byte(r.Header.Get("X-Bolt-Ticket"))) != 1 {
			http.Error(w, "expired sign-in link", 403)
			return
		}
		a.ticket = ""
		cluster.JSON(w, map[string]string{"key": a.key})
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
	if a.desktop {
		a.dashboard(w, r)
		return
	}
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

// A manual selection carries the full fingerprint the operator saw. Requests
// from the separate inference API always use the launch-time route.
type destination struct {
	Mode string `json:"mode"`
	Name string `json:"name"`
	Pin  string `json:"pin"`
}

func (a *service) selectRoute(ctx context.Context, d destination) (context.Context, *cluster.Router, error) {
	n := a.router.Node
	switch d.Mode {
	case "":
		if d.Name == "" && d.Pin == "" {
			return ctx, a.router, nil
		}
	case "local":
		if d.Name == "" && d.Pin == "" {
			return ctx, &cluster.Router{Node: n}, nil
		}
	case "worker", "split":
		for _, p := range n.Trust.Peers() {
			if p.Name == d.Name && p.Fingerprint == d.Pin {
				routed := &cluster.Router{Node: n}
				if d.Mode == "split" {
					routed.SplitPeer = p.Name
				} else {
					routed.Names = []string{p.Name}
				}
				return trust.Scope(ctx, []trust.Peer{p}), routed, nil
			}
		}
	}
	return ctx, nil, errors.New("device selection changed, refresh and select again")
}

func (a *service) dashboard(w http.ResponseWriter, r *http.Request) {
	n := a.router.Node
	if r.Method == "GET" && r.URL.Path == "/state" {
		peers, err := n.Trust.List()
		if err != nil {
			http.Error(w, "cannot read paired devices", 500)
			return
		}
		var names []string
		for _, p := range peers {
			if slices.Contains(a.router.Names, p.Name) || p.Name == a.router.SplitPeer {
				names = append(names, p.Name)
			}
		}
		if peers == nil {
			peers = []trust.Peer{}
		}
		list, err := n.Cache.List()
		if err != nil {
			http.Error(w, "cannot read cache", 500)
			return
		}
		ids := []string{"stories"}
		for _, m := range list {
			if m.ID() != cluster.SampleID {
				ids = append(ids, m.ID())
			}
		}
		cluster.JSON(w, map[string]any{"pin": n.Trust.Fingerprint(), "local": n.Status(), "peers": peers, "reports": n.Probe(r.Context(), names), "models": ids, "targets": a.router.Names, "split": a.router.SplitPeer})
		return
	}
	if r.Method != "POST" {
		http.NotFound(w, r)
		return
	}
	switch r.URL.Path {
	case "/pair":
		var p struct {
			Name        string `json:"name"`
			Address     string `json:"address"`
			Fingerprint string `json:"fingerprint"`
		}
		if cluster.Decode(r.Body, &p) != nil || n.Trust.Pair(p.Name, p.Address, p.Fingerprint) != nil {
			http.Error(w, "Check the name, address and full fingerprint. Existing devices cannot be overwritten.", 400)
			return
		}
		log.Printf("added outgoing destination %q", p.Name)
		cluster.JSON(w, true)
	case "/probe":
		var d destination
		if cluster.Decode(r.Body, &d) != nil || d.Mode != "worker" {
			http.Error(w, "invalid selection", 400)
			return
		}
		ctx, route, err := a.selectRoute(r.Context(), d)
		if err != nil {
			http.Error(w, err.Error(), 409)
			return
		}
		cluster.JSON(w, n.Probe(ctx, route.Names)[0])
	case "/generate":
		var q struct {
			cluster.Request
			Target destination `json:"target"`
		}
		if cluster.Decode(r.Body, &q) != nil {
			http.Error(w, "invalid request", 400)
			return
		}
		q.Model = cluster.ModelID(q.Model)
		ctx, route, err := a.selectRoute(r.Context(), q.Target)
		if err != nil {
			http.Error(w, err.Error(), 409)
			return
		}
		out, err := route.Generate(ctx, q.Request)
		if err != nil {
			http.Error(w, "Cannot generate. Check context length, model availability, permissions and capacity.", 422)
			return
		}
		cluster.JSON(w, out)
	case "/jobs":
		var q struct {
			Target   destination `json:"target"`
			Template string      `json:"template"`
			Replicas int         `json:"replicas"`
		}
		if cluster.Decode(r.Body, &q) != nil {
			http.Error(w, "invalid job", 400)
			return
		}
		ctx, route, err := a.selectRoute(r.Context(), q.Target)
		if err != nil || len(route.Names) == 0 {
			http.Error(w, "select a paired worker first", 400)
			return
		}
		results, err := n.Run(ctx, route.Names, q.Template, q.Replicas)
		if err != nil {
			http.Error(w, "Template unavailable. Check worker permissions and capacity.", 409)
			return
		}
		cluster.JSON(w, results)
	case "/revoke":
		var q struct {
			Name string `json:"name"`
		}
		if cluster.Decode(r.Body, &q) != nil || n.Trust.Revoke(q.Name) != nil {
			http.Error(w, "revocation failed", 400)
			return
		}
		log.Printf("revoked %q", q.Name)
		cluster.JSON(w, true)
	default:
		http.NotFound(w, r)
	}
}

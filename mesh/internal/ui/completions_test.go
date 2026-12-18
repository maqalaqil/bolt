package ui

import (
	"encoding/json"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"

	"boltrun.dev/mesh/internal/cluster"
)

func testNode(t *testing.T) *cluster.Node {
	t.Helper()
	dir := t.TempDir()
	if err := os.Chmod(dir, 0700); err != nil {
		t.Fatal(err)
	}
	n, err := cluster.Open(cluster.Config{Dir: dir, CPUs: 1, MemoryMiB: 256, Share: []string{"stories"}})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(n.Close)
	return n
}

func testService(t *testing.T) *service {
	t.Helper()
	return &service{host: "127.0.0.1:9401", key: randomKey(), gate: make(chan struct{}, 2), router: &cluster.Router{Node: testNode(t)}}
}

func perform(t *testing.T, a *service, path, body string, status int) *httptest.ResponseRecorder {
	t.Helper()
	method := http.MethodPost
	if body == "" {
		method = http.MethodGet
	}
	r := httptest.NewRequest(method, "http://"+a.host+path, strings.NewReader(body))
	r.Header.Set("Authorization", "Bearer "+a.key)
	w := httptest.NewRecorder()
	a.ServeHTTP(w, r)
	if w.Code != status || w.Header().Get("Cache-Control") != "no-store" || strings.Contains(w.Body.String(), a.key) {
		t.Fatalf("unexpected %s status %d, unsafe response or caching policy", path, w.Code)
	}
	return w
}

func TestAPIInputBoundaries(t *testing.T) {
	a := testService(t)
	perform(t, a, "/v1/models/stories", "", 200)
	perform(t, a, "/v1/models/"+cluster.SampleID, "", 200)
	perform(t, a, "/v1/models/missing", "", 404)
	perform(t, a, "/v1/models?token=secret", "", 403)
	perform(t, a, "/v1/%6dodels", "", 403)
	for _, item := range []struct{ header, value string }{{"Origin", "https://foreign.invalid"}, {"Authorization", "Bearer another"}} {
		r := httptest.NewRequest("GET", "http://"+a.host+"/v1/models", nil)
		r.Header.Set("Authorization", "Bearer "+a.key)
		r.Header.Set("Origin", "http://"+a.host)
		r.Header.Add(item.header, item.value)
		w := httptest.NewRecorder()
		a.ServeHTTP(w, r)
		if w.Code != 401 && w.Code != 403 {
			t.Fatalf("accepted ambiguous %s", item.header)
		}
	}
	for _, field := range []string{`"on":"host"`, `"gpu":true`, `"split":["a","b"]`, `"model_path":"secret.gguf"`, `"max_tokens":513`, `"max_tokens":0`, `"n":2`, `"temperature":0.9`, `"stream_options":{}`, `"messages":[]`, `"tools":[]`} {
		perform(t, a, "/v1/completions", `{"model":"stories","prompt":"Hi",`+field+`}`, 400)
	}
	perform(t, a, "/v1/completions", `{"model":"../../private","prompt":"x"}`, 400)
	perform(t, a, "/v1/completions", `{"model":"stories","prompt":"`+strings.Repeat("x", 65536)+`"}`, 413)
	for _, messages := range []string{`[]`, `[{"role":"system","content":"Hi"}]`, `[{"role":"user","content":"Hi"},{"role":"user","content":"again"}]`, `[{"role":"tool","content":"run"}]`, `[{"role":"user","content":"hi","path":"secret"}]`} {
		perform(t, a, "/v1/chat/completions", `{"model":"stories","messages":`+messages+`}`, 400)
	}
	// Failure before the first token must not commit a 200 SSE response.
	w := perform(t, a, "/v1/completions", `{"model":"`+strings.Repeat("0", 64)+`","prompt":"hi","stream":true}`, 422)
	if w.Header().Get("Content-Type") != "application/json" {
		t.Fatal("wrong error media type")
	}
}

type wireResponse struct {
	ID      string
	Object  string
	Usage   map[string]int
	Choices []struct {
		Text           string
		Delta, Message struct{ Role, Content string }
		Reason         string `json:"finish_reason"`
	}
}

func readStream(t *testing.T, w *httptest.ResponseRecorder, chat bool) (text string, chunks int, usage map[string]int) {
	t.Helper()
	if !w.Flushed || w.Header().Get("Content-Type") != "text/event-stream" {
		t.Fatal("missing SSE flush or content type")
	}
	body, ok := strings.CutSuffix(w.Body.String(), "data: [DONE]\n\n")
	if !ok {
		t.Fatal("missing terminator")
	}
	id, role, reason := "", "", ""
	for _, frame := range strings.Split(strings.TrimSuffix(body, "\n\n"), "\n\n") {
		value, ok := strings.CutPrefix(frame, "data: ")
		var event wireResponse
		if !ok || json.Unmarshal([]byte(value), &event) != nil || event.ID == "" || id != "" && id != event.ID {
			t.Fatalf("bad SSE frame %q", frame)
		}
		id = event.ID
		if len(event.Choices) == 0 {
			if reason == "" || event.Usage == nil {
				t.Fatal("unexpected empty choices")
			}
			usage = event.Usage
			continue
		}
		choice := event.Choices[0]
		if reason != "" {
			t.Fatal("content after finish")
		}
		reason = choice.Reason
		piece := choice.Text
		if chat {
			if event.Object != "chat.completion.chunk" {
				t.Fatal("bad chunk type")
			}
			if choice.Delta.Role != "" {
				role = choice.Delta.Role
			}
			piece = choice.Delta.Content
		}
		if piece != "" {
			chunks++
			text += piece
		}
	}
	if reason == "" || chat && role != "assistant" {
		t.Fatal("missing finish or assistant role")
	}
	return
}

func TestMultiTurnAcrossThreeNodes(t *testing.T) {
	a := testService(t)
	const path = "/v1/chat/completions"
	const req = `{"model":"stories","max_completion_tokens":8,"messages":[{"role":"system","content":"Write."},{"role":"user","content":"Who?"},{"role":"assistant","content":"Lily."},{"role":"user","content":"Then?"}]`
	const stream = req + `,"stream":true,"stream_options":{"include_usage":true}}`
	var local wireResponse
	w := perform(t, a, path, req+"}", 200)
	if err := json.Unmarshal(w.Body.Bytes(), &local); err != nil || len(local.Choices) != 1 || local.Choices[0].Message.Role != "assistant" || local.Choices[0].Reason != "length" || local.Usage["completion_tokens"] != 8 {
		t.Fatalf("bad local reply %s", w.Body)
	}
	for _, name := range []string{"one", "two"} {
		n := testNode(t)
		l, err := net.Listen("tcp4", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = l.Close() })
		addr := l.Addr().String()
		if err = a.router.Node.Trust.Grant(name, addr, n.Trust.Fingerprint(), nil); err != nil {
			t.Fatal(err)
		}
		if err = n.Trust.Grant("controller", "127.0.0.1:9443", a.router.Node.Trust.Fingerprint(), []string{"infer", "shard", "status"}); err != nil {
			t.Fatal(err)
		}
		server := n.Server(addr)
		go server.ServeTLS(l, "", "")
		t.Cleanup(func() { _ = server.Close() })
	}
	for _, route := range []string{"local", "split", "worker"} {
		switch route {
		case "split":
			a.router.SplitPeer = "one,two"
		case "worker":
			a.router.SplitPeer = ""
			a.router.Names = []string{"one"}
		}
		text, chunks, usage := readStream(t, perform(t, a, path, stream, 200), true)
		if text != local.Choices[0].Message.Content || chunks == 0 {
			t.Fatalf("reply changed across %s: %q", route, text)
		}
		if route != "worker" && (chunks < 2 || usage["total_tokens"] != local.Usage["prompt_tokens"]+8) {
			t.Fatalf("missing token events or usage for %s", route)
		}
	}
}

func TestStreamText(t *testing.T) {
	a := testService(t)
	w := perform(t, a, "/v1/completions", `{"model":"stories","prompt":"Once upon a time","stream":true}`, 200)
	text, n, usage := readStream(t, w, false)
	if n < 2 || !strings.Contains(text, "Lily") || usage != nil {
		t.Fatalf("invalid text stream %q", text)
	}
}

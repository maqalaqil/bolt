package ui

import (
	"boltrun.dev/mesh/internal/cluster"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"
)

func TestLocalBoundary(t *testing.T) {
	d := t.TempDir()
	if e := os.Chmod(d, 0700); e != nil {
		t.Fatal(e)
	}
	n, e := cluster.Open(cluster.Config{Dir: d, CPUs: 1, MemoryMiB: 256})
	if e != nil {
		t.Fatal(e)
	}
	defer n.Close()
	a := &service{router: &cluster.Router{Node: n}, gate: make(chan struct{}, 2), key: randomKey(), ticket: randomKey(), host: "127.0.0.1:9401", expires: time.Now().Add(time.Minute)}
	test := func(path, body, host, origin, key, ticket string, code int, part string) {
		t.Helper()
		method := "GET"
		if body != "" {
			method = "POST"
		}
		req := httptest.NewRequest(method, "http://"+host+path, strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+key)
		req.Header.Set("Origin", origin)
		req.Header.Set("X-Bolt-Ticket", ticket)
		w := httptest.NewRecorder()
		a.ServeHTTP(w, req)
		if w.Code != code || !strings.Contains(w.Body.String(), part) {
			t.Fatalf("%s code %d, body %.150s", path, w.Code, w.Body.String())
		}
	}
	test("/v1/models", "", a.host, "", "", "", 401, "")
	test("/v1/models", "", "evil.invalid", "", a.key, "", 403, "")
	test("/v1/models", "", a.host, "https://example.com", a.key, "", 403, "")
	test("/v1/models", "", a.host, "", a.key, "", 200, "stories")
	test("/v1/completions", `{"model":"stories","prompt":"Once upon a time"}`, a.host, "", a.key, "", 200, "Lily")
	test("/v1/chat/completions", `{"model":"stories","messages":[{"role":"user","content":"Once upon a time"}]}`, a.host, "", a.key, "", 200, "Lily")
	test("/v1/chat/completions", `{"model":"stories","stream":true}`, a.host, "", a.key, "", 400, "")
	test("/revoke", `{"name":"a"}`, a.host, "", a.key, "", 404, "")
	a.desktop = true
	ticket := a.ticket
	test("/session", "{}", a.host, "", "", ticket, 200, a.key)
	test("/session", "{}", a.host, "", "", ticket, 403, "")
	test("/state", "", a.host, "", "", "", 401, "")
	test("/state", "", a.host, "", a.key, "", 200, n.Trust.Fingerprint())
	test("/generate", `{"model":"stories","prompt":"Once upon a time","max_tokens":32}`, a.host, "", a.key, "", 200, "Lily")
}

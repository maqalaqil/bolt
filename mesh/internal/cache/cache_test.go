package cache

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"boltrun.dev/mesh/internal/trust"
)

func opened(t *testing.T) *Store {
	t.Helper()
	s, e := Open(t.TempDir())
	if e != nil {
		t.Fatal(e)
	}
	return s
}
func add(t *testing.T, s *Store) Manifest {
	t.Helper()
	m, e := s.Import(strings.NewReader("weights"), strings.NewReader("tokenizer"))
	if e != nil {
		t.Fatal(e)
	}
	return m
}
func TestDigestAndRepair(t *testing.T) {
	s := opened(t)
	m := add(t, s)
	w := sha256.Sum256([]byte("weights"))
	v := sha256.Sum256([]byte("tokenizer"))
	id := sha256.Sum256([]byte(fmt.Sprintf("%x%x", w, v)))
	if m.ID() != hex.EncodeToString(id[:]) {
		t.Fatal("wrong addressing")
	}
	if m != add(t, s) {
		t.Fatal("non-idempotent")
	}
	entries, e := os.ReadDir(s.dir)
	if e != nil || len(entries) != 4 {
		t.Fatal("unexpected files", entries, e)
	}
	a, b, e := s.Resolve(m.ID())
	if e != nil {
		t.Fatal(e)
	}
	for _, p := range []string{a, b, s.manifestPath(m.ID())} {
		if e := os.WriteFile(p, []byte("bad"), 0600); e != nil {
			t.Fatal(e)
		}
		if _, _, e = s.Resolve(m.ID()); e == nil {
			t.Fatal("accepted corruption")
		}
		if items, e := s.List(); e != nil || len(items) != 0 {
			t.Fatal("published corrupt model", e)
		}
		if repaired := add(t, s); repaired != m {
			t.Fatal("wrong repair")
		}
		if _, _, e = s.Resolve(m.ID()); e != nil {
			t.Fatal(e)
		}
	}
}
func TestCrashRecoveryAndConcurrentWriters(t *testing.T) {
	root := t.TempDir()
	a, e := Open(root)
	if e != nil {
		t.Fatal(e)
	}
	b, e := Open(root)
	if e != nil {
		t.Fatal(e)
	}
	stale := filepath.Join(a.dir, ".pending-dead")
	if e := os.WriteFile(stale, []byte("partial"), 0600); e != nil {
		t.Fatal(e)
	}
	var wg sync.WaitGroup
	for i := 0; i < 10; i++ {
		wg.Add(1)
		go func(s *Store) {
			defer wg.Done()
			m, e := s.Import(strings.NewReader("weights"), strings.NewReader("tokenizer"))
			if e == nil {
				_, _, e = s.Resolve(m.ID())
			}
			if e != nil {
				t.Error(e)
			}
		}([]*Store{a, b}[i%2])
	}
	wg.Wait()
	if _, e := os.Stat(stale); !os.IsNotExist(e) {
		t.Fatal("staging not reclaimed")
	}
	if items, e := a.List(); e != nil || len(items) != 1 {
		t.Fatal("duplicate model", e)
	}
}
func TestRejectLinks(t *testing.T) {
	s := opened(t)
	m := add(t, s)
	target := filepath.Join(t.TempDir(), "external")
	if e := os.WriteFile(target, []byte("weights"), 0600); e != nil {
		t.Fatal(e)
	}
	path := s.blob(m.Weights)
	if e := os.Remove(path); e != nil {
		t.Fatal(e)
	}
	if e := os.Link(target, path); e != nil {
		t.Fatal(e)
	}
	if _, _, e := s.Resolve(m.ID()); e == nil {
		t.Fatal("accepted hard link")
	}
	if e := os.Remove(path); e != nil {
		t.Fatal(e)
	}
	if e := os.Symlink(target, path); e != nil {
		t.Skip("symlinks unavailable", e)
	}
	if _, _, e := s.Resolve(m.ID()); e == nil {
		t.Fatal("accepted symlink")
	}
	if _, e := s.Import(strings.NewReader("weights"), strings.NewReader("tokenizer")); e == nil {
		t.Fatal("accepted symlink during import")
	}
	if data, e := os.ReadFile(target); e != nil || string(data) != "weights" {
		t.Fatal("external target modified")
	}
}
func TestFailedImportIsNotVisible(t *testing.T) {
	s := opened(t)
	if _, e := s.Import(strings.NewReader("weights"), strings.NewReader("")); !errors.Is(e, errCorrupt) {
		t.Fatal(e)
	}
	if _, e := s.stage(context.Background(), strings.NewReader("too long"), "", 2); !errors.Is(e, errCorrupt) {
		t.Fatal(e)
	}
	if entries, e := s.List(); e != nil || len(entries) != 0 {
		t.Fatal(entries, e)
	}
	for _, id := range []string{"", strings.Repeat("A", 64), "../outside"} {
		if _, _, e := s.Resolve(id); e == nil {
			t.Fatal("invalid id", id)
		}
	}
}
func TestGrantAndPartBoundaries(t *testing.T) {
	s := opened(t)
	m := add(t, s)
	id := m.ID()
	for _, tt := range []struct {
		method, suffix string
		granted        bool
		want           int
	}{
		{"GET", "", false, 404}, {"GET", "/weights", false, 404}, {"GET", "/tokenizer", false, 404},
		{"GET", "/weights", true, 200}, {"GET", "/tokenizer", true, 200}, {"GET", "", true, 200},
		{"POST", "/weights", true, 404}, {"GET", "/other", true, 404}, {"GET", "/weights?name=x", true, 404},
		{"GET", "/../../other", true, 404}, {"GET", "/%77eights", true, 404},
	} {
		w := httptest.NewRecorder()
		s.Serve(w, httptest.NewRequest(tt.method, prefix+id+tt.suffix, nil), func(got string) bool { return tt.granted && got == id })
		if w.Code != tt.want {
			t.Errorf("%+v returned %d", tt, w.Code)
		}
	}
}
func TestTLSRetryAndTampering(t *testing.T) {
	src, dst := opened(t), opened(t)
	m := add(t, src)
	var weights, tokenizers atomic.Int32
	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/weights") {
			weights.Add(1)
		}
		if strings.HasSuffix(r.URL.Path, "/tokenizer") {
			switch tokenizers.Add(1) {
			case 1:
				w.Header().Set("Content-Length", "1000")
				io.WriteString(w, "truncated")
				return
			case 2:
				io.WriteString(w, "tampered")
				return
			}
		}
		src.Serve(w, r, func(id string) bool { return id == m.ID() })
	}))
	defer ts.Close()
	for i := 0; i < 2; i++ {
		if _, e := dst.Pull(context.Background(), ts.Client(), ts.URL, m.ID()); e == nil {
			t.Fatal("bad transfer accepted")
		}
		if _, _, e := dst.Resolve(m.ID()); e == nil {
			t.Fatal("partial model")
		}
	}
	for i := 0; i < 2; i++ {
		actual, e := dst.Pull(context.Background(), ts.Client(), ts.URL, m.ID())
		if e != nil || actual != m {
			t.Fatal(actual, e)
		}
	}
	if _, _, e := dst.Resolve(m.ID()); e != nil {
		t.Fatal(e)
	}
	if weights.Load() != 1 || tokenizers.Load() != 3 {
		t.Fatal("retransmitted complete blob")
	}
}
func TestRefuseRedirectAndWrongManifest(t *testing.T) {
	dst := opened(t)
	var redirects atomic.Int32
	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/elsewhere" {
			redirects.Add(1)
			return
		}
		if strings.HasSuffix(r.URL.Path, "a") {
			http.Redirect(w, r, "/elsewhere", 302)
			return
		}
		io.WriteString(w, `{"weights":"bad","tokenizer":"bad"}`)
	}))
	defer ts.Close()
	for _, ch := range []string{"a", "b"} {
		if _, e := dst.Pull(context.Background(), ts.Client(), ts.URL, strings.Repeat(ch, 64)); e == nil {
			t.Fatal("unsafe response accepted")
		}
	}
	if redirects.Load() != 0 {
		t.Fatal("followed redirect")
	}
}
func TestPinnedPull(t *testing.T) {
	src, dst := opened(t), opened(t)
	m := add(t, src)
	a, e := trust.Open(t.TempDir())
	if e != nil {
		t.Fatal(e)
	}
	b, e := trust.Open(t.TempDir())
	if e != nil {
		t.Fatal(e)
	}
	ts := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, ok := a.Authorize(r, "cache"); !ok {
			http.Error(w, "forbidden", 403)
			return
		}
		src.Serve(w, r, func(id string) bool { return id == m.ID() })
	}))
	ts.TLS = a.ServerTLS()
	ts.StartTLS()
	defer ts.Close()
	if e = a.Grant("client", "127.0.0.1:9443", b.Fingerprint(), []string{"status"}); e != nil {
		t.Fatal(e)
	}
	if e = b.Grant("source", ts.Listener.Addr().String(), a.Fingerprint(), nil); e != nil {
		t.Fatal(e)
	}
	c, e := b.Client("source")
	if e != nil {
		t.Fatal(e)
	}
	defer c.CloseIdleConnections()
	if _, e = dst.Pull(context.Background(), c, ts.URL, m.ID()); e == nil {
		t.Fatal("accepted status-only grant")
	}
	if e = a.Grant("client", "127.0.0.1:9443", b.Fingerprint(), []string{"cache"}); e != nil {
		t.Fatal(e)
	}
	if _, e = dst.Pull(context.Background(), c, ts.URL, m.ID()); e != nil {
		t.Fatal(e)
	}
	if e = a.Revoke("client"); e != nil {
		t.Fatal(e)
	}
	if _, e = dst.Pull(context.Background(), c, ts.URL, m.ID()); e == nil {
		t.Fatal("accepted revoked grant")
	}
}

func TestRejectCorruptOutboundAndCanceledTransfer(t *testing.T) {
	s := opened(t)
	m := add(t, s)
	request := func(ctx context.Context) *httptest.ResponseRecorder {
		w := httptest.NewRecorder()
		s.Serve(w, httptest.NewRequest("GET", prefix+m.ID()+"/weights", nil).WithContext(ctx), func(string) bool { return true })
		return w
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if w := request(ctx); w.Code == 200 {
		t.Fatal("served canceled request")
	}
	if e := os.WriteFile(s.blob(m.Weights), []byte("wrong"), 0600); e != nil {
		t.Fatal(e)
	}
	if w := request(context.Background()); w.Code == 200 || strings.Contains(w.Body.String(), "wrong") {
		t.Fatal("served corrupted blob")
	}
}
func TestQuotaPreservesCompleteModels(t *testing.T) {
	s := opened(t)
	m := add(t, s)
	stage := filepath.Join(s.dir, ".pending-quota")
	if e := os.WriteFile(stage, []byte("x"), 0600); e != nil {
		t.Fatal(e)
	}
	if e := s.publish(stage, s.blob(m.Weights), quota); !errors.Is(e, errFull) {
		t.Fatal(e)
	}
	if _, _, e := s.Resolve(m.ID()); e != nil {
		t.Fatal("discarded valid model", e)
	}
}

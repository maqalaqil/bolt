package trust

import (
	"context"
	"crypto/tls"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
)

func device(t *testing.T, dir string) *Store {
	t.Helper()
	s, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	return s
}
func check(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

func TestMutualPinsAndLiveRevocation(t *testing.T) {
	aDir, bDir := t.TempDir(), t.TempDir()
	a, b := device(t, aDir), device(t, bDir)
	var lastConn string
	var mu sync.Mutex
	server := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.TLS.Version != tls.VersionTLS13 {
			t.Error("wrong TLS version")
		}
		mu.Lock()
		lastConn = r.RemoteAddr
		mu.Unlock()
		if name, ok := b.Authorize(r, "status"); !ok || name != "alice" {
			http.Error(w, "no access", 403)
			return
		}
		if r.URL.Path == "/jump" {
			http.Redirect(w, r, "/", 302)
			return
		}
		w.WriteHeader(200)
	}))
	server.TLS = b.ServerTLS()
	server.Config.ErrorLog = log.New(io.Discard, "", 0)
	server.StartTLS()
	defer server.Close()
	addr := server.Listener.Addr().String()
	check(t, a.Grant("bob", addr, b.Fingerprint(), nil))
	c, err := a.Client("bob")
	check(t, err)
	defer c.CloseIdleConnections()
	expect := func(url string, code int) {
		t.Helper()
		r, e := c.Get(url)
		if e != nil {
			if code != 0 {
				t.Fatal(e)
			}
			return
		}
		defer r.Body.Close()
		_, _ = io.Copy(io.Discard, r.Body)
		if r.StatusCode != code {
			t.Fatalf("got %d, expected %d", r.StatusCode, code)
		}
	}
	expect(server.URL, 0)
	expect("http://"+addr, 0)
	expect("https://localhost:1", 0)
	check(t, b.Grant("alice", "localhost:4444", a.Fingerprint(), []string{"status"}))
	expect(server.URL+"/jump", 302)
	expect(server.URL, 200)
	mu.Lock()
	first := lastConn
	mu.Unlock()
	// A separate CLI instance removes status, then revokes all access, while
	// the server and client keep their original TLS connection alive.
	second := device(t, bDir)
	check(t, second.Grant("alice", "localhost:4444", a.Fingerprint(), []string{"jobs"}))
	expect(server.URL, 403)
	check(t, second.Revoke("alice"))
	expect(server.URL, 403)
	mu.Lock()
	if lastConn != first {
		t.Error("expected a reused connection")
	}
	mu.Unlock()
	check(t, second.Grant("alice", "localhost:4444", a.Fingerprint(), []string{"status"}))
	expect(server.URL, 200)
	check(t, device(t, aDir).Revoke("bob"))
	expect(server.URL, 0)
	check(t, a.Grant("wrong", addr, device(t, t.TempDir()).Fingerprint(), nil))
	wrong, err := a.Client("wrong")
	check(t, err)
	defer wrong.CloseIdleConnections()
	if resp, err := wrong.Get(server.URL); err == nil {
		resp.Body.Close()
		t.Fatal("accepted mismatched server pin")
	}
	if _, ok := b.Authorize(&http.Request{}, "status"); ok {
		t.Fatal("accepted unauthenticated request")
	}
}

func TestRejectAmbiguousGrants(t *testing.T) {
	root := t.TempDir()
	a, b := device(t, root), device(t, t.TempDir())
	pin := b.Fingerprint()
	const addr = "localhost:9010"
	check(t, a.Grant("bob", addr, strings.ToUpper(pin), []string{"status", "infer"}))
	if device(t, root).Fingerprint() != a.Fingerprint() {
		t.Fatal("identity changed")
	}
	for _, p := range []Peer{
		{"invalid name", addr, pin, nil}, {"bob", addr, strings.Repeat("a", 64), nil},
		{"another", addr, pin, nil}, {"local", addr, a.Fingerprint(), nil},
		{"bad", addr, "abc", nil}, {"bob", addr, pin, []string{"all"}},
		{"bob", addr, pin, []string{"status", "status"}},
	} {
		if err := a.Grant(p.Name, p.Address, p.Fingerprint, p.Grants); err == nil {
			t.Errorf("accepted %+v", p)
		}
	}
	for _, bad := range []string{"http://foo:80", "example.com/abc:1", "127.0.0.1:0", "foo@host:4444", ":4444", "224.0.0.1:12", "[::]:5", "localhost:65536", "host:01"} {
		if err := a.Grant("bob", bad, pin, nil); err == nil {
			t.Errorf("accepted %q", bad)
		}
	}
	if p := a.Peers(); len(p) != 1 || p[0].Name != "bob" || strings.Join(p[0].Grants, ",") != "infer,status" {
		t.Fatal(p)
	}
	check(t, a.Grant("bob", "[::1]:4545", pin, nil))
	if err := a.Revoke("missing"); err == nil {
		t.Fatal("silently ignored unknown peer")
	}
	check(t, os.WriteFile(filepath.Join(a.dir, "peers.json"), []byte("null"), 0600))
	if _, err := a.Client("bob"); err == nil {
		t.Fatal("accepted corrupt peer file")
	}
	if err := a.Grant("bob", addr, pin, nil); err == nil {
		t.Fatal("silently replaced corrupt peer file")
	}
}

func TestIdentityStateFailsClosed(t *testing.T) {
	dir := t.TempDir()
	s := device(t, dir)
	check(t, s.Grant("alice", "localhost:33", strings.Repeat("1", 64), []string{"status"}))
	key := filepath.Join(s.dir, "device.json")
	if runtime.GOOS != "windows" {
		check(t, os.Chmod(key, 0644))
		if _, err := Open(dir); err == nil {
			t.Fatal("read publicly accessible private key")
		}
	}
	check(t, os.Remove(key))
	if _, err := Open(dir); err == nil {
		t.Fatal("silently recreated missing key")
	}
}

func TestConcurrentPairing(t *testing.T) {
	dir := t.TempDir()
	s := device(t, dir)
	const count = 12
	results := make(chan error, count)
	for i := 1; i <= count; i++ {
		go func(i int) {
			d, err := Open(dir)
			if err == nil && d.Fingerprint() != s.Fingerprint() {
				err = fmt.Errorf("identity changed")
			}
			if err == nil {
				err = d.Grant(fmt.Sprintf("worker-%d", i), "localhost:1234", fmt.Sprintf("%064x", i), []string{"status"})
			}
			results <- err
		}(i)
	}
	for i := 0; i < count; i++ {
		check(t, <-results)
	}
	if len(s.Peers()) != count {
		t.Fatal("lost concurrent peer update")
	}
}

func TestDestinationScopeAndOutgoingPair(t *testing.T) {
	a, b, c := device(t, t.TempDir()), device(t, t.TempDir()), device(t, t.TempDir())
	addr := "127.0.0.1:9443"
	check(t, a.Grant("worker", addr, b.Fingerprint(), []string{"status"}))
	ctx := Scope(context.Background(), a.Peers())
	if a.Pair("worker", addr, b.Fingerprint()) == nil || len(a.Peers()[0].Grants) != 1 {
		t.Fatal("pair overwrote existing grants")
	}
	check(t, a.Revoke("worker"))
	check(t, a.Pair("worker", addr, c.Fingerprint()))
	if len(a.Peers()[0].Grants) != 0 {
		t.Fatal("incoming permissions")
	}
	client, err := a.Client("worker")
	check(t, err)
	req, err := http.NewRequestWithContext(ctx, "GET", "https://"+addr+"/v1/status", nil)
	check(t, err)
	if _, err = client.Transport.RoundTrip(req); err != errDenied {
		t.Fatal("stale selection did not fail before dial", err)
	}
}

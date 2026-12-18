package cache

import (
	"context"
	"crypto/sha256"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
)

func TestPinnedGGUF(t *testing.T) {
	for _, bad := range []string{"http://huggingface.co/a", "https://hf.co.example.com", "https://evil-hf.co", "https://a.hf.co:81", "https://me@cdn.hf.co"} {
		u, _ := url.Parse(bad)
		if redirectOK(u) {
			t.Fatal(bad)
		}
	}
	ctx := context.Background()
	s := opened(t)
	if _, err := s.Download(ctx, "https://example.com"); err == nil {
		t.Fatal("accepted custom URL")
	}
	payload := "GGUFfixture"
	m, err := s.ImportGGUF(ctx, strings.NewReader(payload))
	if err != nil || m.Weights != m.Tokenizer {
		t.Fatal(m, err)
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if _, _, err := s.ResolveContext(cancelled, m.ID()); err != context.Canceled {
		t.Fatal("cancelled digest", err)
	}
	if _, err := s.ListContext(cancelled); err != context.Canceled {
		t.Fatal("cancelled catalog", err)
	}
	w, tok, err := s.Resolve(m.ID())
	if err != nil || w != tok {
		t.Fatal(err)
	}
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		s.Serve(w, r, func(id string) bool { return id == m.ID() })
	}))
	defer server.Close()
	dest := opened(t)
	pulled, err := dest.Pull(ctx, server.Client(), server.URL, m.ID())
	if err != nil || pulled != m {
		t.Fatal(pulled, err)
	}
	if _, _, err = dest.Resolve(m.ID()); err != nil {
		t.Fatal(err)
	}
}

type transportFunc func(*http.Request) (*http.Response, error)

func (f transportFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }
func TestCatalogDigest(t *testing.T) {
	const body = "GGUFcontent"
	for _, payload := range []string{body, body + "!", body[:4], "GGUFchanged"} {
		s := opened(t)
		transport := transportFunc(func(r *http.Request) (*http.Response, error) {
			w := httptest.NewRecorder()
			w.WriteString(payload)
			return w.Result(), nil
		})
		e := entry{"test", fmt.Sprintf("%x", sha256.Sum256([]byte(body))), int64(len(body))}
		_, err := s.download(context.Background(), &http.Client{Transport: transport}, e)
		if (err == nil) != (payload == body) {
			t.Fatal(payload, err)
		}
		list, err := s.List()
		if err != nil || (len(list) == 1) != (payload == body) {
			t.Fatal(list, err)
		}
	}
}

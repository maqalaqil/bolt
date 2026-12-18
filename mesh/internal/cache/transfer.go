package cache

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
)

const prefix = "/v1/cache/"

// Serve is called only after the peer's cache grant has been checked. Bind
// each request to a shared model ID, never to a caller-supplied path or blob.
func (s *Store) Serve(w http.ResponseWriter, r *http.Request, allowed func(string) bool) {
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	path, ok := strings.CutPrefix(r.URL.Path, prefix)
	id, part, slash := strings.Cut(path, "/")
	if r.Method != http.MethodGet || !ok || r.URL.RawPath != "" || r.URL.RawQuery != "" || !valid(id) || allowed == nil || !allowed(id) {
		http.NotFound(w, r)
		return
	}
	m, e := s.manifest(id)
	if e != nil {
		http.NotFound(w, r)
		return
	}
	if !slash {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(m)
		return
	}
	var digest string
	var limit int64
	switch part {
	case "weights":
		digest, limit = m.Weights, maxWeights
	case "tokenizer":
		digest, limit = m.Tokenizer, maxTokenizer
	default:
		http.NotFound(w, r)
		return
	}
	f, e := s.verified(r.Context(), digest, limit)
	if e != nil {
		http.NotFound(w, r)
		return
	}
	defer f.Close()
	info, e := f.Stat()
	if e != nil {
		http.NotFound(w, r)
		return
	}
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", strconv.FormatInt(info.Size(), 10))
	_, _ = io.Copy(w, reader{r.Context(), io.LimitReader(f, info.Size())})
}

func fetch(ctx context.Context, client *http.Client, address string, limit int64) (io.ReadCloser, error) {
	req, e := http.NewRequestWithContext(ctx, http.MethodGet, address, nil)
	if e != nil {
		return nil, e
	}
	req.Header.Set("Accept-Encoding", "identity")
	res, e := client.Do(req)
	if e != nil {
		return nil, e
	}
	if res.StatusCode != http.StatusOK || res.ContentLength > limit || res.Header.Get("Content-Encoding") != "" {
		res.Body.Close()
		return nil, fmt.Errorf("cache request refused or invalid (HTTP %d)", res.StatusCode)
	}
	return res.Body, nil
}

// Pull requires a pinned client from trust.Client. It fetches no URLs from
// the response and uses no proxy or credential fallback.
func (s *Store) Pull(ctx context.Context, client *http.Client, baseURL, id string) (Manifest, error) {
	u, e := url.Parse(baseURL)
	if !valid(id) || client == nil || client.Transport == nil || e != nil || u.Scheme != "https" || u.Host == "" || u.User != nil || u.Path != "" || u.RawQuery != "" || u.ForceQuery || u.Fragment != "" || baseURL != "https://"+u.Host {
		return Manifest{}, errors.New("expected a pinned HTTPS peer and exact model ID")
	}
	transport := &http.Client{Transport: client.Transport, Timeout: client.Timeout, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	address := baseURL + prefix + id
	body, e := fetch(ctx, transport, address, maxManifest)
	if e != nil {
		return Manifest{}, e
	}
	raw, e := io.ReadAll(io.LimitReader(body, maxManifest+1))
	body.Close()
	if e != nil {
		return Manifest{}, e
	}
	m, e := parse(raw, id)
	if e != nil {
		return Manifest{}, e
	}
	release, e := s.begin()
	if e != nil {
		return Manifest{}, e
	}
	defer release()
	for _, part := range []struct {
		name, digest string
		limit        int64
	}{{"weights", m.Weights, maxWeights}, {"tokenizer", m.Tokenizer, maxTokenizer}} {
		if part.name == "tokenizer" && m.Weights == m.Tokenizer {
			continue
		}
		if e = s.has(ctx, part.digest, part.limit); e == nil {
			continue
		}
		if !errors.Is(e, errCorrupt) && !os.IsNotExist(e) {
			return Manifest{}, e
		}
		content, e := fetch(ctx, transport, address+"/"+part.name, part.limit)
		if e != nil {
			return Manifest{}, e
		}
		_, e = s.stage(ctx, content, part.digest, part.limit)
		content.Close()
		if e != nil {
			return Manifest{}, fmt.Errorf("receiving %s: %w", part.name, e)
		}
	}
	if e = ctx.Err(); e != nil {
		return Manifest{}, e
	}
	return s.commit(m)
}

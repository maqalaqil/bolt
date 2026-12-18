package cache

import (
	"context"
	"errors"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// Only local users can initiate a catalog download. Neither a worker nor a
// downloaded manifest can supply a URL, path, revision, size or digest.
type entry struct {
	path, digest string
	size         int64
}

var catalog = map[string]entry{
	"qwen-0.5b": {
		"Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/9217f5db79a29953eb74d5343926648285ec7e67/qwen2.5-0.5b-instruct-q4_k_m.gguf",
		"74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db", 491400032},
	"qwen-7b": {
		"bartowski/Qwen2.5-7B-Instruct-GGUF/resolve/8911e8a47f92bac19d6f5c64a2e2095bd2f7d031/Qwen2.5-7B-Instruct-Q4_K_M.gguf",
		"65b8fcd92af6b4fefa935c625d1ac27ea29dcb6ee14589c55a8f115ceaaa1423", 4683074240},
}

func redirectOK(u *url.URL) bool {
	h := u.Hostname()
	return u.Scheme == "https" && u.User == nil && u.Port() == "" && (h == "huggingface.co" || strings.HasSuffix(h, ".huggingface.co") || strings.HasSuffix(h, ".hf.co"))
}
func (s *Store) Download(ctx context.Context, name string) (Manifest, error) {
	e, ok := catalog[name]
	if !ok {
		return Manifest{}, errors.New("choose qwen-0.5b or qwen-7b")
	}
	client := &http.Client{Timeout: 2 * time.Hour, CheckRedirect: func(req *http.Request, via []*http.Request) error {
		if len(via) > 5 || !redirectOK(req.URL) {
			return http.ErrUseLastResponse
		}
		return nil
	}}
	return s.download(ctx, client, e)
}

func (s *Store) download(ctx context.Context, client *http.Client, e entry) (Manifest, error) {
	release, err := s.begin()
	if err != nil {
		return Manifest{}, err
	}
	defer release()
	if err = s.has(ctx, e.digest, e.size); err != nil {
		body, err := fetch(ctx, client, "https://huggingface.co/"+e.path, e.size)
		if err != nil {
			// Do not print signed CDN query strings.
			return Manifest{}, errors.New("could not download the pinned model from Hugging Face")
		}
		defer body.Close()
		if _, err = s.stage(ctx, body, e.digest, e.size); err != nil {
			return Manifest{}, err
		}
	}
	return s.commit(Manifest{e.digest, e.digest})
}

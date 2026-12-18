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
	"boltrun.dev/mesh/internal/shard"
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
	server := &http.Server{
		Handler:           a,
		ReadHeaderTimeout: 4 * time.Second,
		ReadTimeout:       15 * time.Second,
		// Allow the full inference deadline plus time to read the body and return an error.
		WriteTimeout:   shard.RunTimeout + 20*time.Second,
		IdleTimeout:    20 * time.Second,
		MaxHeaderBytes: 16384,
		BaseContext:    func(net.Listener) context.Context { return ctx },
	}
	url := "http://" + a.host + "/"
	fmt.Fprintln(os.Stderr, "Loopback API", url+"v1")
	// Print once to the invoking terminal. No stored bearer token or URL parameter.
	if _, err := fmt.Fprintln(os.Stdout, a.key); err != nil {
		return errors.New("could not deliver the local API key")
	}
	stop := context.AfterFunc(ctx, func() { _ = server.Close() })
	defer stop()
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
	origins := r.Header.Values("Origin")
	if r.Host != a.host || r.URL.RawQuery != "" || r.URL.ForceQuery || r.URL.RawPath != "" ||
		len(origins) > 1 || len(origins) == 1 && origins[0] != "" && origins[0] != "http://"+a.host {
		fail(w, http.StatusForbidden, "denied")
		return
	}
	if len(r.Header.Values("Authorization")) != 1 || subtle.ConstantTimeCompare([]byte("Bearer "+a.key), []byte(r.Header.Get("Authorization"))) != 1 {
		h.Set("WWW-Authenticate", "Bearer")
		fail(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	select {
	case a.gate <- struct{}{}:
		defer func() { <-a.gate }()
	default:
		fail(w, http.StatusTooManyRequests, "busy")
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), shard.RunTimeout)
	defer cancel()
	r = r.WithContext(ctx)
	r.Body = http.MaxBytesReader(w, r.Body, 64<<10)
	a.completions(w, r)
}

func fail(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	cluster.JSON(w, map[string]any{"error": map[string]string{"message": message}})
}

package shard

import (
	"bytes"
	"context"
	"encoding/hex"
	"errors"
	"io"
	"math"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"boltrun.dev/mesh/internal/model"
	"boltrun.dev/mesh/internal/trust"
)

var testID = strings.Repeat("ab", 32)
var files = Files{filepath.Join("..", "builtin", "stories260K.bin"), filepath.Join("..", "builtin", "tok512.bin")}

func lookup(_ context.Context, id string) (Files, error) {
	if id != testID {
		return Files{}, errors.New("model is not enabled")
	}
	return files, nil
}
func counted(t *testing.T) (*Server, *atomic.Int32) {
	t.Helper()
	var live atomic.Int32
	s := New(lookup, func(cpus, memory int) (func(), bool) {
		if cpus != 1 || memory < 9 {
			t.Errorf("invalid stage charge %d %d", cpus, memory)
		}
		live.Add(1)
		return func() { live.Add(-1) }, true
	})
	t.Cleanup(func() {
		s.Close()
		if live.Load() != 0 {
			t.Error("reservation leak")
		}
	})
	return s, &live
}

func TestSplitAcrossPinnedTLS(t *testing.T) {
	s, live := counted(t)
	c, err := model.Inspect(files.Weights)
	if err != nil {
		t.Fatal(err)
	}
	tok, err := model.LoadTokenizer(files.Tokenizer, c.Vocab)
	if err != nil {
		t.Fatal(err)
	}
	clientIdentity, err := trust.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	workerIdentity, err := trust.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	var steps atomic.Int32
	ts := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		user, ok := workerIdentity.Authorize(r, "shard")
		if !ok {
			http.Error(w, "denied", 403)
			return
		}
		if r.URL.Path == prefix+"step" {
			steps.Add(1)
		}
		s.Serve(w, r, user)
	}))
	addr := ts.Listener.Addr().String()
	if err = clientIdentity.Grant("worker", addr, workerIdentity.Fingerprint(), nil); err != nil {
		t.Fatal(err)
	}
	if err = workerIdentity.Grant("controller", "127.0.0.1:9000", clientIdentity.Fingerprint(), []string{"shard"}); err != nil {
		t.Fatal(err)
	}
	ts.TLS = workerIdentity.ServerTLS()
	ts.StartTLS()
	defer ts.Close()
	cl, err := clientIdentity.Client("worker")
	if err != nil {
		t.Fatal(err)
	}
	defer cl.CloseIdleConnections()
	ctx := context.Background()
	for i, example := range []struct {
		prompt   string
		split, n int
	}{
		{"Once upon a time", 0, 32},
		{"One day a little cat and a little dog met their friend in the forest. Together they decided to", 1, 12},
		{"", c.Layers - 1, 4},
		{"There was a girl", 2, 1},
	} {
		stage, err := model.Load(ctx, files.Weights, 0, c.Layers, c.SeqLen, 128*MiB)
		if err != nil {
			t.Fatal(err)
		}
		expected, err := model.Generate(ctx, stage, tok, example.prompt, example.n)
		if err != nil {
			t.Fatal(err)
		}
		steps.Store(0)
		got, err := Generate(ctx, cl, ts.URL, files, testID, example.split, example.prompt, example.n, 128)
		if err != nil || got != expected || i == 0 && got == "" {
			t.Fatalf("case %d got %q, want %q, err %v", i, got, expected, err)
		}
		ids, _ := tok.Encode(example.prompt)
		if int(steps.Load()) > (len(ids)+maxRows-1)/maxRows+example.n-1 {
			t.Fatal("prompt was not batched")
		}
		if live.Load() != 0 {
			t.Fatal("request did not close lease")
		}
	}
	if err = workerIdentity.Revoke("controller"); err != nil {
		t.Fatal(err)
	}
	if _, err = Generate(ctx, cl, ts.URL, files, testID, 2, "test", 1, 128); err == nil {
		t.Fatal("revoked peer")
	}
}

func post(t *testing.T, s *Server, op, principal string, body []byte, want int) []byte {
	t.Helper()
	r := httptest.NewRequest(http.MethodPost, prefix+op, bytes.NewReader(body))
	r.Header.Set("Content-Type", mime)
	w := httptest.NewRecorder()
	s.Serve(w, r, principal)
	if w.Code != want {
		t.Fatalf("%s returned %d, expected %d", op, w.Code, want)
	}
	return w.Body.Bytes()
}
func frame(id []byte, pos, count, size int) []byte {
	body := make([]byte, header+size)
	copy(body, id)
	order.PutUint16(body[keyLen:], uint16(pos))
	order.PutUint16(body[keyLen+2:], uint16(count))
	return body
}
func openFrame() []byte { b, _ := hex.DecodeString(testID); return frame(b, 2, 8, 0) }
func TestTicketScopeLimitsAndReplay(t *testing.T) {
	s, live := counted(t)
	post(t, s, "open", "", openFrame(), 403)
	key := post(t, s, "open", "controller", openFrame(), 200)
	other := post(t, s, "open", "controller", openFrame(), 200)
	if len(key) != keyLen || bytes.Equal(key, other) {
		t.Fatal("lease IDs")
	}
	post(t, s, "open", "controller", openFrame(), 429)
	step := frame(key, 0, 1, 64*4)
	post(t, s, "step", "other", step, 409)
	post(t, s, "close", "other", key, 204)
	if live.Load() != 2 {
		t.Fatal("foreign close released a reservation")
	}
	post(t, s, "step", "controller", step, 200)
	post(t, s, "step", "controller", step, 400)
	post(t, s, "step", "controller", frame(key, 1, 1, 64*4), 409)
	if live.Load() != 1 {
		t.Fatal("replay did not retire affected lease only")
	}
	post(t, s, "close", "controller", other, 204)
	post(t, s, "close", "controller", other, 204)
	if live.Load() != 0 {
		t.Fatal("reservation not released exactly once")
	}
}
func TestInvalidFramesAndBudget(t *testing.T) {
	s, live := counted(t)
	post(t, s, "open", "a", frame(nil, 1, 8, 0), 403)
	for _, m := range [][]byte{nil, make([]byte, header+1), frame(nil, 0, 8, 0), frame(nil, 1, model.MaxContext+1, 0)} {
		post(t, s, "open", "a", m, 400)
	}
	for _, m := range [][]byte{make([]byte, maxFrame+1), frame(nil, 0, 0, 0), frame(nil, 0, maxRows+1, 0)} {
		post(t, s, "step", "a", m, 400)
	}
	for _, kind := range []string{"width", "order", "exhaustion", "nan", "inf"} {
		id := post(t, s, "open", "a", openFrame(), 200)
		v := frame(id, 0, 1, 64*4)
		switch kind {
		case "width":
			v = v[:len(v)-1]
		case "order":
			order.PutUint16(v[keyLen:], 1)
		case "exhaustion":
			v = frame(id, 0, 9, 9*64*4)
		case "nan":
			order.PutUint32(v[header:], math.Float32bits(float32(math.NaN())))
		case "inf":
			order.PutUint32(v[header:], math.Float32bits(float32(math.Inf(-1))))
		}
		post(t, s, "step", "a", v, 400)
		if live.Load() != 0 {
			t.Fatal("invalid stage survived", kind)
		}
	}
	deny := New(lookup, func(int, int) (func(), bool) { return nil, false })
	defer deny.Close()
	post(t, deny, "open", "a", openFrame(), 409)
}
func TestLeaseExpiryAndShutdown(t *testing.T) {
	for _, idle := range []bool{true, false} {
		s, live := counted(t)
		if idle {
			s.idle = 20 * time.Millisecond
		} else {
			s.lifetime = 250 * time.Millisecond
		}
		id := post(t, s, "open", "a", openFrame(), 200)
		deadline := time.Now().Add(3 * time.Second)
		for live.Load() != 0 && time.Now().Before(deadline) {
			time.Sleep(5 * time.Millisecond)
		}
		if live.Load() != 0 {
			t.Fatal("lease did not expire")
		}
		post(t, s, "step", "a", frame(id, 0, 1, 64*4), 409)
		post(t, s, "open", "a", openFrame(), 200)
		s.Close()
		s.Close()
		if live.Load() != 0 {
			t.Fatal("shutdown leak")
		}
		post(t, s, "open", "a", openFrame(), 429)
	}
}
func TestConcurrentClose(t *testing.T) {
	s, live := counted(t)
	id := post(t, s, "open", "a", openFrame(), 200)
	var group sync.WaitGroup
	for i := 0; i < 16; i++ {
		group.Add(1)
		go func() {
			defer group.Done()
			r := httptest.NewRequest("POST", prefix+"step", bytes.NewReader(frame(id, 0, 1, 64*4)))
			r.Header.Set("Content-Type", mime)
			s.Serve(httptest.NewRecorder(), r, "a")
		}()
	}
	post(t, s, "close", "a", id, 204)
	s.Close()
	group.Wait()
	if live.Load() != 0 {
		t.Fatal("shutdown leak")
	}
}
func TestRejectUnexpectedReplyAndCleanup(t *testing.T) {
	for _, mode := range []string{"position", "vocab", "trailing", "cancel"} {
		ctx, cancel := context.WithCancel(context.Background())
		var closed atomic.Bool
		ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			_, _ = io.Copy(io.Discard, r.Body)
			switch r.URL.Path {
			case prefix + "open":
				response(w, make([]byte, keyLen))
			case prefix + "step":
				d := make([]byte, 6)
				order.PutUint16(d, 1)
				switch mode {
				case "position":
					order.PutUint16(d, 5)
				case "vocab":
					order.PutUint32(d[2:], 999999)
				case "trailing":
					d = append(d, 1)
				case "cancel":
					cancel()
					<-r.Context().Done()
					return
				}
				response(w, d)
			case prefix + "close":
				closed.Store(true)
				w.WriteHeader(204)
			}
		}))
		_, err := Generate(ctx, ts.Client(), ts.URL, files, testID, 2, "", 1, 128)
		cancel()
		ts.Close()
		if err == nil || !closed.Load() {
			t.Fatalf("%s did not fail and close", mode)
		}
	}
}
func TestClientBoundaries(t *testing.T) {
	for _, base := range []string{"http://host", "https://user:pass@host", "https://host/extra", "https://host?query"} {
		if _, err := Generate(context.Background(), http.DefaultClient, base, files, testID, 2, "", 1, 128); err == nil {
			t.Fatal("invalid base URL")
		}
	}
	c, err := model.Inspect(files.Weights)
	if err != nil {
		t.Fatal(err)
	}
	for _, split := range []int{-1, 5, 6} {
		if _, _, err := plan(c, split, 4, 128); err == nil {
			t.Fatal("invalid layer split")
		}
	}
	if _, _, err := plan(c, 0, 4, 64); err == nil {
		t.Fatal("insufficient capacity")
	}
	if _, _, err := plan(c, 0, c.SeqLen+1, 128); err == nil {
		t.Fatal("context overflow")
	}
}

func TestNoRedirect(t *testing.T) {
	var forwarded atomic.Bool
	ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != prefix+"open" {
			forwarded.Store(true)
			return
		}
		http.Redirect(w, r, "/untrusted", http.StatusTemporaryRedirect)
	}))
	defer ts.Close()
	_, err := Generate(context.Background(), ts.Client(), ts.URL, files, testID, 1, "", 1, 128)
	if err == nil || forwarded.Load() {
		t.Fatal("followed a worker redirect")
	}
}

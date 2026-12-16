package jobs

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func nodes() []Node {
	offer := []Offer{{Name: "test", CPUs: 2, MemoryMiB: 128}}
	return []Node{{"a", 4, 1024, offer}, {"b", 16, 128, offer}, {"b", 16, 128, offer}, {"low", 1, 32, offer}, {"wrong", 4, 4096, nil}}
}

func TestFanout(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	started := make(chan string, 6)
	gate := make(chan struct{})
	var active, high atomic.Int32
	go func() {
		for range 3 {
			select {
			case <-started:
			case <-ctx.Done():
				return
			}
		}
		close(gate)
	}()
	results, err := Schedule(ctx, "test", 6, nodes(), func(ctx context.Context, host string, r Request) (Result, error) {
		n := active.Add(1)
		defer active.Add(-1)
		for old := high.Load(); old < n && !high.CompareAndSwap(old, n); old = high.Load() {
		}
		started <- host
		select {
		case <-ctx.Done():
			return Result{}, ctx.Err()
		case <-gate:
		}
		return Result{ID: r.ID, Node: "spoof", Output: host}, nil
	})
	if err != nil || len(results) != 6 || high.Load() != 3 {
		t.Fatal(err, results, high.Load())
	}
	seen := map[string]bool{}
	for i, r := range results {
		if seen[r.ID] || !validID.MatchString(r.ID) || r.Output != r.Node || r.Error != "" {
			t.Fatalf("bad response %d: %+v", i, r)
		}
		seen[r.ID] = true
	}
	if results[0].Node != "a" || results[1].Node != "b" || results[2].Node != "a" {
		t.Fatal(results)
	}
}

func TestNoUncertainRetry(t *testing.T) {
	var calls atomic.Int32
	run := func(_ context.Context, _ string, r Request) (Result, error) {
		calls.Add(1)
		return Result{}, errors.New("private transport details")
	}
	got, err := Schedule(context.Background(), "test", 8, nodes(), run)
	if err != nil || calls.Load() != 3 {
		t.Fatal(got, err, calls.Load())
	}
	for _, r := range got {
		if r.ExitCode != -1 || r.Error == "" || strings.Contains(r.Error, "private") {
			t.Fatal(r)
		}
	}
	for _, tt := range []struct {
		template string
		n        int
	}{{"unknown", 1}, {"test", 0}, {"test", 257}, {"-bad", 1}} {
		if _, err := Schedule(context.Background(), tt.template, tt.n, nodes(), run); err == nil {
			t.Fatal(tt)
		}
	}
	if calls.Load() != 3 {
		t.Fatal("invalid or duplicated dispatch")
	}
}

func TestCancellationAndResponseLimits(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	results, err := Schedule(ctx, "test", 5, nodes()[1:2], func(ctx context.Context, _ string, r Request) (Result, error) {
		cancel()
		return Result{ID: r.ID, Output: strings.Repeat("x", maxOutput+1)}, nil
	})
	if !errors.Is(err, context.Canceled) || len(results[0].Output) != maxOutput || !results[0].Truncated || results[1].Node != "" {
		t.Fatal("cancellation or output bound missing")
	}
	results, err = Schedule(context.Background(), "test", 1, nodes(), func(context.Context, string, Request) (Result, error) { return Result{ID: "wrong"}, nil })
	if err != nil || results[0].ExitCode != -1 {
		t.Fatal(results, err)
	}
}

func TestDisabled(t *testing.T) {
	w, err := Open(t.TempDir(), nil)
	if err != nil || len(w.Templates()) != 0 {
		t.Fatal(err)
	}
	if _, err := w.Run(context.Background(), "alice", Request{ID: strings.Repeat("a", 32), Template: "anything"}); !errors.Is(err, ErrDenied) {
		t.Fatal(err)
	}
}

func TestConcurrentClaim(t *testing.T) {
	if os.PathSeparator == '\\' {
		t.Skip("worker journal is Linux only")
	}
	d := t.TempDir()
	var quota, launched atomic.Int32
	w := &Worker{byName: map[string]template{"check": {Offer: Offer{"check", 1, 128}, TimeoutSeconds: 1}},
		claims: d,
		reserve: func(c, m int) (func(), bool) {
			if c != 1 || m != 128 {
				t.Error("invalid quota")
			}
			quota.Add(1)
			return func() { quota.Add(-1) }, true
		},
		launch: func(_ context.Context, _ config, _ template, id string) (Result, error) {
			launched.Add(1)
			return Result{ID: id, ExitCode: 5}, nil
		},
	}
	var wg sync.WaitGroup
	req := Request{ID: strings.Repeat("b", 32), Template: "check"}
	for range 20 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			r, err := w.Run(context.Background(), "peer", req)
			if !errors.Is(err, ErrDuplicate) && (err != nil || r.ExitCode != 5) {
				t.Error(r, err)
			}
		}()
	}
	wg.Wait()
	if quota.Load() != 0 || launched.Load() != 1 {
		t.Fatal(quota.Load(), launched.Load())
	}
	restart := &Worker{claims: d}
	if err := restart.claim("peer", req.ID); !errors.Is(err, ErrDuplicate) {
		t.Fatal(err)
	}
	for _, bad := range []Request{{ID: "invalid", Template: "check"}, {ID: req.ID, Template: "unknown"}} {
		if _, err := w.Run(context.Background(), "peer", bad); !errors.Is(err, ErrDenied) {
			t.Fatal(err)
		}
	}
	w.reserve = func(int, int) (func(), bool) { return nil, false }
	if _, err := w.Run(context.Background(), "peer", req); !errors.Is(err, ErrBusy) {
		t.Fatal(err)
	}
}

func TestNoRemoteRunOptions(t *testing.T) {
	cmd := args(template{Offer: Offer{"check", 1, 128}, Argv: []string{"/bin/echo", "--privileged", "-v", "/etc"}}, "mesh-tag")
	expected := "[run --rm --network none --read-only --cap-drop ALL --security-opt no-new-privileges --cpus 1 --memory-mb 128 --pids-limit 64 --entrypoint  mesh-tag /bin/echo --privileged -v /etc]"
	if fmt.Sprint(cmd) != expected {
		t.Fatal(cmd)
	}
	d := t.TempDir()
	if err := os.WriteFile(filepath.Join(d, "jobs.json"), []byte(`{"templates":[],"remote_command":true}`), 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := Open(d, func(int, int) (func(), bool) { return nil, false }); err == nil {
		t.Fatal("unsafe configuration accepted")
	}
}

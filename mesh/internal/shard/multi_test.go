package shard

import (
	"context"
	"fmt"
	"io"
	"math"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"

	"boltrun.dev/mesh/internal/model"
	"boltrun.dev/mesh/internal/trust"
)

// Each test worker has its own TLS key, grant store, stage leases and budget.
// Only the controller knows the other workers or can connect to them.
func testWorkers(t *testing.T, count int) ([]Peer, []*atomic.Int32, []*atomic.Int32) {
	t.Helper()
	controller, err := trust.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	var peers []Peer
	var live, steps []*atomic.Int32
	for i := 0; i < count; i++ {
		identity, err := trust.Open(t.TempDir())
		if err != nil {
			t.Fatal(err)
		}
		if err := identity.Grant("controller", "127.0.0.1:9443", controller.Fingerprint(), []string{"shard"}); err != nil {
			t.Fatal(err)
		}
		server, reservations := counted(t)
		var calls atomic.Int32
		ts := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if _, ok := identity.Authorize(r, "shard"); !ok {
				http.Error(w, "denied", 403)
				return
			}
			if r.URL.Path == prefix+"step" {
				calls.Add(1)
			}
			server.Serve(w, r, controller.Fingerprint())
		}))
		name := fmt.Sprintf("worker%d", i)
		if err := controller.Grant(name, ts.Listener.Addr().String(), identity.Fingerprint(), nil); err != nil {
			t.Fatal(err)
		}
		ts.TLS = identity.ServerTLS()
		ts.StartTLS()
		t.Cleanup(ts.Close)
		client, err := controller.Client(name)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(client.CloseIdleConnections)
		peers = append(peers, Peer{Client: client, BaseURL: ts.URL})
		live = append(live, reservations)
		steps = append(steps, &calls)
	}
	return peers, live, steps
}

func TestPinnedThreeToFiveStages(t *testing.T) {
	ctx := context.Background()
	peers, live, steps := testWorkers(t, 4)
	c, err := model.Inspect(files.Weights)
	if err != nil {
		t.Fatal(err)
	}
	tok, err := model.LoadTokenizer(files.Tokenizer, c.Vocab)
	if err != nil {
		t.Fatal(err)
	}
	prompt := "One day a little cat and a little dog met their friend in the forest. Together they decided to"
	stage, err := model.Load(ctx, files.Weights, 0, c.Layers, c.SeqLen, 128*MiB)
	if err != nil {
		t.Fatal(err)
	}
	expected, err := model.Generate(ctx, stage, tok, prompt, 16)
	if err != nil || expected == "" {
		t.Fatalf("local reference: %q, %v", expected, err)
	}
	for n := 2; n <= len(peers); n++ {
		got, err := GenerateMulti(ctx, peers[:n], files, testID, 0, prompt, 16, 128)
		if err != nil || got != expected {
			t.Fatalf("%d stages: got %q, expected %q, error %v", n+1, got, expected, err)
		}
		calls := steps[0].Load()
		if calls < 2 {
			t.Fatal("expected a multi-batch run")
		}
		for i := range peers {
			if live[i].Load() != 0 {
				t.Fatalf("worker %d leaked its stage", i)
			}
			want := calls
			if i >= n {
				want = 0
			}
			if stepCount := steps[i].Swap(0); stepCount != want {
				t.Fatalf("worker %d had %d steps, expected %d", i, stepCount, want)
			}
		}
	}
}

func TestMultiAdmissionAndRecovery(t *testing.T) {
	peers, live, steps := testWorkers(t, 5)
	for _, tc := range []struct {
		peers []Peer
		at    int
	}{
		{nil, 0},
		{[]Peer{peers[0], peers[0]}, 0},
		{peers[:2], 1},
		{peers, 0}, // The sample has only five layers, including the local stage.
		{make([]Peer, MaxWorkers+1), 0},
		{[]Peer{peers[0], {Client: http.DefaultClient, BaseURL: "https://unused.invalid"}}, 0},
	} {
		if _, err := GenerateMulti(context.Background(), tc.peers, files, testID, tc.at, "a", 1, 128); err == nil {
			t.Fatal("admitted invalid pipeline")
		}
	}
	if model.GPUName() != "" {
		t.Fatal("GPU must remain disabled until explicitly enabled")
	}
	for _, i := range []int{0, 1, 2} {
		peers[i].RequireGPU = true
		_, err := GenerateMulti(context.Background(), peers[:3], files, testID, 0, "a", 1, 128)
		peers[i].RequireGPU = false
		if err == nil || !strings.Contains(err.Error(), "HTTP 409") {
			t.Fatalf("worker %d accepted required GPU with no GPU enabled: %v", i, err)
		}
		for j := range peers {
			if steps[j].Load() != 0 || live[j].Load() != 0 {
				t.Fatalf("partial admission leaked data or capacity on worker %d", j)
			}
		}
	}
	if _, err := GenerateMulti(context.Background(), peers[:3], files, testID, 0, "a", 1, 128); err != nil {
		t.Fatal("failed to recover", err)
	}
}

func TestIntermediateRangesAndIsolation(t *testing.T) {
	s, live := counted(t)
	for _, end := range []uint16{0, 1, 2, 5, 6, 65535} {
		post(t, s, "open-range", "client", order.AppendUint16(openFrame(), end), 400)
	}
	post(t, s, "open-range", "client", openFrame(), 400)
	post(t, s, "open-range", "client", append(openFrame(), 0), 400)
	post(t, s, "open", "client", order.AppendUint16(openFrame(), 3), 400)
	key := post(t, s, "open-range", "client", order.AppendUint16(openFrame(), 4), 200)
	msg := frame(key, 0, 2, 2*64*4)
	post(t, s, "step", "other", msg, 409)
	result := post(t, s, "step", "client", msg, 200)
	if len(result) != 4+2*64*4 || order.Uint16(result) != 2 || order.Uint16(result[2:]) != 2 {
		t.Fatal("unexpected intermediate wire shape")
	}
	post(t, s, "step", "client", msg, 400)
	if live.Load() != 0 {
		t.Fatal("replay retained active lease")
	}
}

func TestIntermediateFailureNeverRelayed(t *testing.T) {
	peers, live, steps := testWorkers(t, 2)
	for _, kind := range []string{"position", "rows", "truncated", "extra", "nan", "inf", "cancel"} {
		t.Run(kind, func(t *testing.T) {
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			var closed atomic.Bool
			ts := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				_, _ = io.Copy(io.Discard, r.Body)
				switch r.URL.Path {
				case prefix + "open-range":
					response(w, make([]byte, keyLen))
				case prefix + "step":
					data := make([]byte, 4+64*4)
					order.PutUint16(data, 1)
					order.PutUint16(data[2:], 1)
					switch kind {
					case "position":
						order.PutUint16(data, 0)
					case "rows":
						order.PutUint16(data[2:], 2)
					case "truncated":
						data = data[:len(data)-1]
					case "extra":
						data = append(data, 0)
					case "nan":
						order.PutUint32(data[4:], math.Float32bits(float32(math.NaN())))
					case "inf":
						order.PutUint32(data[4:], math.Float32bits(float32(math.Inf(-1))))
					case "cancel":
						cancel()
						<-r.Context().Done()
						return
					}
					response(w, data)
				case prefix + "close":
					closed.Store(true)
					w.WriteHeader(204)
				}
			}))
			defer ts.Close()
			route := []Peer{peers[0], {Client: ts.Client(), BaseURL: ts.URL}, peers[1]}
			_, err := GenerateMulti(ctx, route, files, testID, 0, "", 1, 128)
			if err == nil || !closed.Load() || live[0].Load() != 0 || live[1].Load() != 0 || steps[1].Load() != 0 {
				t.Fatalf("malformed intermediate was relayed or leaked capacity: %v", err)
			}
		})
	}
}

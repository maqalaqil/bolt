package cluster

import (
	"context"
	"strings"
	"testing"

	"boltrun.dev/mesh/internal/shard"
)

func TestSplitPreflightUsesPinnedCapacityAndGrants(t *testing.T) {
	ctx := context.Background()
	ctrl, a, b := fixture(t, false), fixture(t, true), fixture(t, true)
	pair(t, ctrl, a, "a", "status", "shard")
	pair(t, ctrl, b, "b", "shard")
	names := []string{"a", "b"}
	var peers []shard.Peer
	for _, name := range names {
		client, base, err := ctrl.peer(name)
		if err != nil {
			t.Fatal(err)
		}
		defer client.CloseIdleConnections()
		peers = append(peers, shard.Peer{Client: client, BaseURL: base})
	}
	if err := splitCapacity(ctx, peers, names, SampleID); err != nil || peers[0].FreeMemoryMiB != 256 || peers[1].FreeMemoryMiB != 0 {
		t.Fatalf("shard-only fallback: %v, %v", peers, err)
	}
	q := Request{Model: SampleID, Prompt: "Once upon a time", MaxTokens: 10}
	if _, err := ctrl.Split(ctx, "a,b", 0, q); err != nil {
		t.Fatal(err)
	}
	peers[0].RequireGPU = true
	if err := splitCapacity(ctx, peers, names, SampleID); err == nil || !strings.Contains(err.Error(), "GPU") {
		t.Fatalf("GPU preflight: %v", err)
	}
	if err := b.Trust.Grant("control", "127.0.0.1:9443", ctrl.Trust.Fingerprint(), []string{"shard", "status"}); err != nil {
		t.Fatal(err)
	}
	release, ok := b.pool.reserve(1, 64)
	if !ok {
		t.Fatal("worker busy")
	}
	before := a.Status().Completed
	if _, err := ctrl.Split(ctx, "a,b", 0, q); err == nil || !strings.Contains(err.Error(), "worker b") {
		t.Fatalf("busy worker: %v", err)
	}
	if before != a.Status().Completed {
		t.Fatal("stage opened despite failed preflight")
	}
	release()
	if _, err := ctrl.Split(ctx, "a,b", 0, q); err != nil {
		t.Fatal(err)
	}
	if err := b.Trust.Grant("control", "127.0.0.1:9443", ctrl.Trust.Fingerprint(), []string{"status"}); err != nil {
		t.Fatal(err)
	}
	if _, err := ctrl.Split(ctx, "a,b", 0, q); err == nil {
		t.Fatal("status alone allowed split")
	}
}

package cluster

import (
	"context"
	"net"
	"os"
	"strings"
	"testing"
	"time"
)

func fixture(t *testing.T, share bool) *Node {
	t.Helper()
	dir := t.TempDir()
	if err := os.Chmod(dir, 0700); err != nil {
		t.Fatal(err)
	}
	c := Config{Dir: dir, CPUs: 1, MemoryMiB: 256}
	if share {
		c.Share = []string{"stories"}
	}
	n, e := Open(c)
	if e != nil {
		t.Fatal(e)
	}
	t.Cleanup(n.Close)
	return n
}
func pair(t *testing.T, a, b *Node, name string, grants ...string) string {
	t.Helper()
	l, e := net.Listen("tcp4", "127.0.0.1:0")
	if e != nil {
		t.Fatal(e)
	}
	address := l.Addr().String()
	if e = a.Trust.Grant(name, address, b.Trust.Fingerprint(), nil); e != nil {
		t.Fatal(e)
	}
	if e = b.Trust.Grant("control", "127.0.0.1:9443", a.Trust.Fingerprint(), grants); e != nil {
		t.Fatal(e)
	}
	srv := b.Server(address)
	go srv.ServeTLS(l, "", "")
	t.Cleanup(func() { _ = srv.Close() })
	return address
}
func TestFullStack(t *testing.T) {
	a := fixture(t, false)
	b := fixture(t, true)
	c := fixture(t, true)
	pair(t, a, b, "a", "status", "cache", "shard", "infer")
	pair(t, a, c, "b", "status", "infer")
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	q := Request{Model: SampleID, Prompt: "Once upon a time", MaxTokens: 16}
	local, e := a.Local(ctx, q)
	if e != nil || !strings.Contains(local.Text, "Lily") {
		t.Fatalf("%v %v", local, e)
	}
	split, e := a.Split(ctx, "a", 2, q)
	if e != nil || split.Text != local.Text {
		t.Fatalf("%v %v", split, e)
	}
	m, e := a.Pull(ctx, "a", SampleID)
	if e != nil || m.ID() != SampleID {
		t.Fatal(e)
	}
	if _, e = a.Pull(ctx, "b", SampleID); e == nil {
		t.Fatal("download without grant")
	}
	if _, e = a.Split(ctx, "b", 0, q); e == nil {
		t.Fatal("shard without grant")
	}
	release, ok := b.pool.reserve(1, 128)
	if !ok {
		t.Fatal("leaked admission")
	}
	router := Router{Node: a, Names: []string{"a", "b"}}
	out, e := router.Generate(ctx, q)
	if e != nil || out.Worker != "b" || out.Text != local.Text {
		t.Fatalf("routing %v %v", out, e)
	}
	release()
	release()
	if b.Status().FreeCPU != 1 {
		t.Fatal("incorrect CPU accounting")
	}
	if e = b.Trust.Revoke("control"); e != nil {
		t.Fatal(e)
	}
	if _, e = a.Split(ctx, "a", 0, q); e == nil {
		t.Fatal("revoked")
	}
	if e = c.Trust.Grant("control", "127.0.0.1:9443", a.Trust.Fingerprint(), []string{"status"}); e != nil {
		t.Fatal(e)
	}
	if _, e = router.Generate(ctx, q); e == nil {
		t.Fatal("unexpected implicit local fallback")
	}
}
func TestDenyUnshared(t *testing.T) {
	a := fixture(t, false)
	b := fixture(t, false)
	pair(t, a, b, "worker", "infer", "shard", "cache", "jobs")
	ctx := context.Background()
	q := Request{Model: SampleID, Prompt: "Hi", MaxTokens: 10}
	r := Router{Node: a, Names: []string{"worker"}}
	if _, e := r.Generate(ctx, q); e == nil {
		t.Fatal("inference without sharing")
	}
	if _, e := a.Split(ctx, "worker", 0, q); e == nil {
		t.Fatal("shard without sharing")
	}
	if _, e := a.Pull(ctx, "worker", SampleID); e == nil {
		t.Fatal("cache without sharing")
	}
	if _, e := a.Run(ctx, []string{"worker"}, "arbitrary", 1); e == nil {
		t.Fatal("jobs without status or templates")
	}
}

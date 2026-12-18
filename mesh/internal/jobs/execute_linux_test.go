//go:build linux

package jobs

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func policy(t *testing.T) (string, *Worker) {
	t.Helper()
	d := t.TempDir()
	// A group-writable umask must not turn the valid fixture into an
	// insecure store. Keep the production ownership checks in force.
	if err := os.Chmod(d, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(d, "tags"), 0700); err != nil {
		t.Fatal(err)
	}
	bin := filepath.Join(d, "bolt")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\necho test\n"), 0700); err != nil {
		t.Fatal(err)
	}
	c := fmt.Sprintf(`{"bolt":%q,"store":%q,"templates":[{"name":"check","image":"trusted","image_id":"sha256:%s","argv":["/bin/echo","ok"],"cpus":1,"memory_mib":128,"timeout_seconds":1}]}`, bin, d, strings.Repeat("a", 64))
	if err := os.WriteFile(filepath.Join(d, "jobs.json"), []byte(c), 0600); err != nil {
		t.Fatal(err)
	}
	w, err := Open(d, func(int, int) (func(), bool) { return func() {}, true })
	if err != nil {
		t.Fatal(err)
	}
	return d, w
}

func TestGroupWritableStoreRejected(t *testing.T) {
	dir, w := policy(t)
	if err := os.Chmod(dir, 0770); err != nil {
		t.Fatal(err)
	}
	if _, err := Open(dir, w.reserve); err == nil {
		t.Fatal("group-writable store accepted")
	}
}

func TestPrivatePinnedReference(t *testing.T) {
	d, w := policy(t)
	ref := filepath.Join(d, "tags", "trusted")
	spec := w.byName["check"]
	if _, _, err := pin(w.cfg, spec); err == nil {
		t.Fatal("pending tag allowed")
	}
	for _, data := range []string{strings.Repeat("a", 64), `{"version":1,"rootfs":"abc","config":{}}`} {
		if len(data) != 64 {
			spec.ImageID = fmt.Sprintf("sha256:%x", sha256.Sum256([]byte(data)))
		}
		if err := os.WriteFile(ref, []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
		name, clean, err := pin(w.cfg, spec)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(ref, []byte(strings.Repeat("b", 64)), 0600); err != nil {
			t.Fatal(err)
		}
		alias := filepath.Join(d, "tags", name)
		got, err := os.ReadFile(alias)
		if err != nil || string(got) != data {
			t.Fatal(string(got), err)
		}
		clean()
		if _, err := os.Stat(alias); !errors.Is(err, os.ErrNotExist) {
			t.Fatal("alias leaked")
		}
		if _, _, err := pin(w.cfg, spec); err == nil {
			t.Fatal("mutable tag accepted")
		}
	}
	if err := os.Remove(ref); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("other", ref); err != nil {
		t.Fatal(err)
	}
	if _, _, err := pin(w.cfg, spec); err == nil {
		t.Fatal("symlink accepted")
	}
	if err := os.Chmod(filepath.Join(d, "jobs.json"), 0644); err != nil {
		t.Fatal(err)
	}
	if _, err := Open(d, w.reserve); err == nil {
		t.Fatal("world-readable job policy accepted")
	}
}

func TestDeadline(t *testing.T) {
	_, w := policy(t)
	w.launch = func(ctx context.Context, _ config, _ template, _ string) (Result, error) {
		d, ok := ctx.Deadline()
		if !ok || time.Until(d) > time.Second {
			t.Fatal("timeout not applied")
		}
		<-ctx.Done()
		return Result{}, ctx.Err()
	}
	_, err := w.Run(context.Background(), "peer", Request{strings.Repeat("1", 32), "check"})
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatal(err)
	}
}

func TestCapped(t *testing.T) {
	c := &capped{}
	raw := []byte(strings.Repeat("x", maxOutput*2))
	if n, err := c.Write(raw); err != nil || n != len(raw) || len(c.buf) != maxOutput || !c.truncated {
		t.Fatal(n, err)
	}
}

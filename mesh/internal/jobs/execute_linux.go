//go:build linux

package jobs

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"time"
)

func owned(info os.FileInfo) bool { return info.Sys().(*syscall.Stat_t).Uid == uint32(os.Geteuid()) }

func validatePaths(c config) error {
	if !filepath.IsAbs(c.Bolt) || !filepath.IsAbs(c.Store) {
		return errors.New("jobs require absolute bolt and store paths")
	}
	b, err := os.Lstat(c.Bolt)
	if err != nil || !b.Mode().IsRegular() || b.Mode().Perm()&0022 != 0 || b.Mode().Perm()&0111 == 0 ||
		(!owned(b) && b.Sys().(*syscall.Stat_t).Uid != 0) || b.Mode()&(os.ModeSetuid|os.ModeSetgid) != 0 {
		return errors.New("bolt must be a trusted, non-writable executable")
	}
	for _, p := range []string{c.Store, filepath.Join(c.Store, "tags")} {
		d, err := os.Lstat(p)
		if err != nil || !d.IsDir() || !owned(d) || d.Mode().Perm()&0022 != 0 {
			return errors.New("store and tags must be worker-owned directories without group or other write access")
		}
	}
	return nil
}

// Snapshot a v1 reference to a fresh private alias, avoiding a mutable tag
// between verification and run. Never trigger registry resolution on a miss.
// Bolt's store owner and locally extracted content must remain trusted.
func pin(c config, t template) (string, func(), error) {
	tags := filepath.Join(c.Store, "tags")
	ref, err := os.OpenFile(filepath.Join(tags, t.Image), os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", nil, err
	}
	defer ref.Close()
	fi, err := ref.Stat()
	const limit = (128 << 10) + 256
	if err != nil || !fi.Mode().IsRegular() || fi.Size() > limit || !owned(fi) || fi.Mode().Perm()&0022 != 0 {
		return "", nil, ErrUnavailable
	}
	raw, err := io.ReadAll(io.LimitReader(ref, limit+1))
	if err != nil || len(raw) > limit {
		return "", nil, ErrUnavailable
	}
	digest := sha256.Sum256(raw)
	id := hex.EncodeToString(digest[:])
	if len(raw) == 64 {
		if !validDigest.MatchString("sha256:" + string(raw)) {
			return "", nil, ErrUnavailable
		}
		id = string(raw)
	}
	if "sha256:"+id != t.ImageID {
		return "", nil, ErrUnavailable
	}
	suffix, err := newID()
	if err != nil {
		return "", nil, err
	}
	alias := "mesh-" + suffix
	path := filepath.Join(tags, alias)
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if err != nil {
		return "", nil, err
	}
	cleanup := func() { _ = os.Remove(path) }
	_, writeErr := f.Write(raw)
	closeErr := f.Close()
	if writeErr != nil || closeErr != nil {
		cleanup()
		return "", nil, ErrUnavailable
	}
	return alias, cleanup, nil
}

type capped struct {
	buf       []byte
	truncated bool
}

func (c *capped) Write(p []byte) (int, error) {
	n := min(maxOutput-len(c.buf), len(p))
	c.buf = append(c.buf, p[:n]...)
	if n < len(p) {
		c.truncated = true
	}
	return len(p), nil
}

func launch(ctx context.Context, c config, t template, id string) (Result, error) {
	if os.Geteuid() == 0 || !filepath.IsAbs(os.Getenv("BOLT_CGROUP_PARENT")) {
		return Result{}, ErrUnavailable
	}
	alias, cleanup, err := pin(c, t)
	if err != nil {
		return Result{}, err
	}
	defer cleanup()
	cmd := exec.CommandContext(ctx, c.Bolt, args(t, alias)...)
	cmd.Dir = c.Store
	// Pass only the account environment needed by the rootless engine.
	cmd.Env = []string{"PATH=/usr/bin:/bin", "HOME=" + os.Getenv("HOME"), "BOLT_HOME=" + c.Store, "BOLT_CGROUP_PARENT=" + os.Getenv("BOLT_CGROUP_PARENT")}
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true, Pdeathsig: syscall.SIGKILL}
	cmd.Cancel = func() error {
		err := syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL)
		if errors.Is(err, syscall.ESRCH) {
			return os.ErrProcessDone
		}
		return err
	}
	cmd.WaitDelay = 2 * time.Second
	out := &capped{}
	cmd.Stdout = out
	// Do not forward engine diagnostics or inherited daemon descriptors.
	err = cmd.Run()
	var exit *exec.ExitError
	if err != nil && !errors.As(err, &exit) {
		return Result{}, err
	}
	if cmd.ProcessState.ExitCode() < 0 {
		return Result{}, ErrUnavailable
	}
	return Result{ID: id, ExitCode: cmd.ProcessState.ExitCode(), Output: strings.ToValidUTF8(string(out.buf), "?"), Truncated: out.truncated}, nil
}

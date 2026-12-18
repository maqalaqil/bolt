// Package cache stores content-addressed model pairs. A manifest is the commit
// point. A blob on disk by itself never makes a model available to inference.
package cache

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"

	"boltrun.dev/mesh/internal/trust"
)

const (
	maxWeights   int64 = 64 << 30
	maxTokenizer int64 = 8 << 20
	maxManifest  int64 = 1024
	quota        int64 = 128 << 30
	maxFiles           = 4096
)

var (
	errCorrupt = errors.New("model content does not match its digest or size limit")
	errUnsafe  = errors.New("unsafe cache entry")
	errFull    = errors.New("cache limit reached")
)

type Manifest struct {
	Weights   string `json:"weights"`
	Tokenizer string `json:"tokenizer"`
}

func (m Manifest) ID() string {
	sum := sha256.Sum256([]byte(m.Weights + m.Tokenizer))
	return hex.EncodeToString(sum[:])
}
func valid(s string) bool {
	if len(s) != 64 {
		return false
	}
	for _, c := range s {
		if !(c >= 'a' && c <= 'f' || c >= '0' && c <= '9') {
			return false
		}
	}
	return true
}
func parse(data []byte, id string) (Manifest, error) {
	var m Manifest
	d := json.NewDecoder(bytes.NewReader(data))
	d.DisallowUnknownFields()
	if int64(len(data)) > maxManifest || d.Decode(&m) != nil || d.Decode(new(any)) != io.EOF || !valid(m.Weights) || !valid(m.Tokenizer) || m.ID() != id {
		return Manifest{}, errCorrupt
	}
	return m, nil
}

type Store struct {
	dir  string
	root os.FileInfo
}

func Open(dir string) (*Store, error) {
	if dir == "" {
		return nil, errUnsafe
	}
	base, e := filepath.Abs(dir)
	if e != nil {
		return nil, e
	}
	if e = os.MkdirAll(base, 0700); e != nil {
		return nil, e
	}
	p := filepath.Join(base, "cache-v1")
	if e = trust.PrivateDir(p); e != nil {
		return nil, e
	}
	info, e := os.Lstat(p)
	if e != nil {
		return nil, e
	}
	return &Store{dir: p, root: info}, nil
}

func (s *Store) check() error {
	fi, err := os.Lstat(s.dir)
	if err != nil || !fi.IsDir() || !os.SameFile(fi, s.root) {
		return errUnsafe
	}
	return nil
}
func (s *Store) blob(digest string) string     { return filepath.Join(s.dir, "blob-"+digest) }
func (s *Store) manifestPath(id string) string { return filepath.Join(s.dir, "model-"+id) }
func (s *Store) manifest(id string) (Manifest, error) {
	if !valid(id) {
		return Manifest{}, errCorrupt
	}
	if err := s.check(); err != nil {
		return Manifest{}, err
	}
	f, e := readFile(s.manifestPath(id))
	if e != nil {
		return Manifest{}, e
	}
	defer f.Close()
	b, e := io.ReadAll(io.LimitReader(f, maxManifest+1))
	if e != nil {
		return Manifest{}, e
	}
	return parse(b, id)
}

// Check cancellation between chunks, including after revocation of an open transfer.
type reader struct {
	ctx context.Context
	r   io.Reader
}

func (r reader) Read(p []byte) (int, error) {
	if err := r.ctx.Err(); err != nil {
		return 0, err
	}
	return r.r.Read(p)
}
func (s *Store) verified(ctx context.Context, digest string, limit int64) (*os.File, error) {
	if !valid(digest) {
		return nil, errCorrupt
	}
	if err := s.check(); err != nil {
		return nil, err
	}
	f, err := readFile(s.blob(digest))
	if err != nil {
		return nil, err
	}
	h := sha256.New()
	n, err := io.Copy(h, io.LimitReader(reader{ctx, f}, limit+1))
	if err == nil && (n < 1 || n > limit || hex.EncodeToString(h.Sum(nil)) != digest) {
		err = errCorrupt
	}
	if err == nil {
		_, err = f.Seek(0, 0)
	}
	if err != nil {
		f.Close()
		return nil, err
	}
	return f, nil
}
func (s *Store) has(ctx context.Context, digest string, limit int64) error {
	f, e := s.verified(ctx, digest, limit)
	if e != nil {
		return e
	}
	return f.Close()
}

func (s *Store) Resolve(id string) (string, string, error) {
	return s.ResolveContext(context.Background(), id)
}

// ResolveContext stops hashing large models on disconnect or revocation.
func (s *Store) ResolveContext(ctx context.Context, id string) (string, string, error) {
	m, e := s.manifest(id)
	if e != nil {
		return "", "", e
	}
	if e = s.has(ctx, m.Weights, maxWeights); e != nil {
		return "", "", e
	}
	if m.Weights == m.Tokenizer {
		return s.blob(m.Weights), s.blob(m.Weights), nil
	}
	if e = s.has(ctx, m.Tokenizer, maxTokenizer); e != nil {
		return "", "", e
	}
	return s.blob(m.Weights), s.blob(m.Tokenizer), nil
}
func (s *Store) List() ([]Manifest, error) {
	return s.ListContext(context.Background())
}

func (s *Store) ListContext(ctx context.Context) ([]Manifest, error) {
	if e := s.check(); e != nil {
		return nil, e
	}
	items, e := os.ReadDir(s.dir)
	if e != nil {
		return nil, e
	}
	out := []Manifest{}
	for _, item := range items {
		id, ok := strings.CutPrefix(item.Name(), "model-")
		if !ok {
			continue
		}
		m, e := s.manifest(id)
		if e != nil {
			continue
		}
		if _, _, e = s.ResolveContext(ctx, id); e == nil {
			out = append(out, m)
		}
	}
	return out, ctx.Err()
}

// Serialize writers across processes. Verified readers never take this lock.
// Remove only our own uncommitted temporary files left by a crashed writer.
func (s *Store) begin() (func(), error) {
	if e := s.check(); e != nil {
		return nil, e
	}
	release, e := writerLock(filepath.Join(s.dir, "lock"))
	if e != nil {
		return nil, e
	}
	entries, e := os.ReadDir(s.dir)
	if e == nil {
		for _, entry := range entries {
			if strings.HasPrefix(entry.Name(), ".pending-") && entry.Type().IsRegular() {
				if e = os.Remove(filepath.Join(s.dir, entry.Name())); e != nil {
					break
				}
			}
		}
	}
	if e != nil {
		release()
		return nil, e
	}
	return release, nil
}

// The process can stage one extra bounded blob. Quota counts all completed
// blobs, including verified components retained for a later retry.
func (s *Store) publish(tmp, dest string, size int64) error {
	if err := s.check(); err != nil {
		return err
	}
	entries, err := os.ReadDir(s.dir)
	if err != nil {
		return err
	}
	count := 1
	for _, item := range entries {
		path := filepath.Join(s.dir, item.Name())
		if path == tmp || path == dest || item.Name() == "lock" {
			continue
		}
		info, e := item.Info()
		if e != nil {
			return e
		}
		count++
		size += info.Size()
		if count > maxFiles || size > quota {
			return errFull
		}
	}
	if info, e := os.Lstat(dest); e == nil {
		if !info.Mode().IsRegular() {
			return errUnsafe
		}
	} else if !os.IsNotExist(e) {
		return e
	}
	if err = os.Rename(tmp, dest); err != nil {
		return err
	}
	return syncDirectory(s.dir)
}

func (s *Store) stage(ctx context.Context, r io.Reader, expected string, limit int64) (string, error) {
	if r == nil {
		return "", errCorrupt
	}
	f, e := os.CreateTemp(s.dir, ".pending-*")
	if e != nil {
		return "", e
	}
	defer os.Remove(f.Name())
	h := sha256.New()
	n, e := io.Copy(io.MultiWriter(f, h), io.LimitReader(reader{ctx, r}, limit+1))
	digest := hex.EncodeToString(h.Sum(nil))
	if e == nil && (n == 0 || n > limit || expected != "" && expected != digest) {
		e = errCorrupt
	}
	if e == nil {
		e = f.Sync()
	}
	if closeErr := f.Close(); e == nil {
		e = closeErr
	}
	if e != nil {
		return "", e
	}
	if e = s.has(ctx, digest, limit); e == nil {
		return digest, nil
	}
	if !errors.Is(e, errCorrupt) && !os.IsNotExist(e) {
		return "", e
	}
	if e = s.publish(f.Name(), s.blob(digest), n); e != nil {
		return "", e
	}
	return digest, nil
}

func (s *Store) commit(m Manifest) (Manifest, error) {
	if old, e := s.manifest(m.ID()); e == nil && m == old {
		return m, nil
	} else if e != nil && !errors.Is(e, errCorrupt) && !os.IsNotExist(e) {
		return Manifest{}, e
	}
	f, e := os.CreateTemp(s.dir, ".pending-*")
	if e != nil {
		return Manifest{}, e
	}
	defer os.Remove(f.Name())
	data, _ := json.Marshal(m)
	if _, e = f.Write(data); e == nil {
		e = f.Sync()
	}
	if closeErr := f.Close(); e == nil {
		e = closeErr
	}
	if e == nil {
		e = s.publish(f.Name(), s.manifestPath(m.ID()), int64(len(data)))
	}
	if e != nil {
		return Manifest{}, e
	}
	return m, nil
}

// ImportGGUF binds both manifest entries to the one self-contained blob.
// Older readers cannot silently interpret a large model as a legacy tokenizer.
func (s *Store) ImportGGUF(ctx context.Context, weights io.Reader) (Manifest, error) {
	release, err := s.begin()
	if err != nil {
		return Manifest{}, err
	}
	defer release()
	w, err := s.stage(ctx, weights, "", maxWeights)
	if err != nil {
		return Manifest{}, fmt.Errorf("GGUF: %w", err)
	}
	return s.commit(Manifest{w, w})
}
func (s *Store) Import(weights, tokenizer io.Reader) (Manifest, error) {
	release, e := s.begin()
	if e != nil {
		return Manifest{}, e
	}
	defer release()
	w, e := s.stage(context.Background(), weights, "", maxWeights)
	if e != nil {
		return Manifest{}, fmt.Errorf("weights: %w", e)
	}
	t, e := s.stage(context.Background(), tokenizer, "", maxTokenizer)
	if e != nil {
		return Manifest{}, fmt.Errorf("tokenizer: %w", e)
	}
	return s.commit(Manifest{w, t})
}

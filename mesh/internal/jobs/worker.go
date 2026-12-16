package jobs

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
	"regexp"
	"runtime"
	"sort"
	"strings"
	"sync"
	"time"
)

var (
	validImage     = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_.:-]{0,127}$`)
	validDigest    = regexp.MustCompile(`^sha256:[a-f0-9]{64}$`)
	ErrDenied      = errors.New("job template unavailable")
	ErrDuplicate   = errors.New("job ID already claimed")
	ErrBusy        = errors.New("job capacity unavailable")
	ErrUnavailable = errors.New("local job unavailable")
)

type template struct {
	Offer
	Image          string   `json:"image"`
	ImageID        string   `json:"image_id"`
	Argv           []string `json:"argv"`
	TimeoutSeconds int      `json:"timeout_seconds"`
}

type config struct {
	Bolt      string     `json:"bolt"`
	Store     string     `json:"store"`
	Templates []template `json:"templates"`
}

type Worker struct {
	cfg     config
	byName  map[string]template
	reserve func(int, int) (func(), bool)
	launch  func(context.Context, config, template, string) (Result, error)
	claims  string
	mu      sync.Mutex
	count   int
}

// Open requires a private local administrator policy. An absent policy disables
// execution. Neither registry pulls nor remote-supplied commands are available.
func Open(dir string, reserve func(cpus, memoryMiB int) (release func(), ok bool)) (*Worker, error) {
	w := &Worker{byName: map[string]template{}, reserve: reserve, launch: launch, claims: filepath.Join(dir, "job-claims")}
	path := filepath.Join(dir, "jobs.json")
	fi, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return w, nil
	}
	if err != nil {
		return nil, err
	}
	if runtime.GOOS != "linux" {
		return nil, errors.New("container workers require native Linux")
	}
	if !fi.Mode().IsRegular() || fi.Mode().Perm()&0077 != 0 || fi.Size() > 65536 || !owned(fi) {
		return nil, errors.New("jobs.json must be a private regular file owned by the worker, at most 64 KiB")
	}
	if reserve == nil {
		return nil, errors.New("jobs require resource admission")
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	dec := json.NewDecoder(bytes.NewReader(data))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&w.cfg); err != nil || dec.Decode(new(any)) != io.EOF {
		return nil, errors.New("invalid jobs.json")
	}
	if len(w.cfg.Templates) == 0 || len(w.cfg.Templates) > 64 {
		return nil, errors.New("jobs.json requires 1 to 64 templates")
	}
	if err := validatePaths(w.cfg); err != nil {
		return nil, err
	}
	for _, t := range w.cfg.Templates {
		if !validName.MatchString(t.Name) || !validImage.MatchString(t.Image) || !validDigest.MatchString(t.ImageID) ||
			t.CPUs < 1 || t.CPUs > 4096 || t.MemoryMiB < 1 || t.MemoryMiB > 1<<26 || t.TimeoutSeconds < 1 || t.TimeoutSeconds > 3600 ||
			len(t.Argv) == 0 || len(t.Argv) > 128 || !filepath.IsAbs(t.Argv[0]) {
			return nil, errors.New("invalid job template, image pin, resource limits or argv")
		}
		for _, arg := range t.Argv {
			if strings.ContainsRune(arg, 0) {
				return nil, errors.New("invalid command argument")
			}
		}
		if _, found := w.byName[t.Name]; found {
			return nil, errors.New("duplicate job template")
		}
		w.byName[t.Name] = t
	}
	if err := os.Mkdir(w.claims, 0700); err != nil && !errors.Is(err, os.ErrExist) {
		return nil, err
	}
	fi, err = os.Lstat(w.claims)
	if err != nil || !fi.IsDir() || fi.Mode().Perm()&0077 != 0 || !owned(fi) {
		return nil, errors.New("job claims must be a private worker directory")
	}
	entries, err := os.ReadDir(w.claims)
	if err != nil {
		return nil, err
	}
	w.count = len(entries)
	return w, nil
}

func (w *Worker) Templates() []Offer {
	offers := make([]Offer, 0, len(w.byName))
	for _, t := range w.byName {
		offers = append(offers, t.Offer)
	}
	sort.Slice(offers, func(i, j int) bool { return offers[i].Name < offers[j].Name })
	return offers
}

// Persist before launch. A crash can lose a result but cannot replay a task.
// The fixed quota fails closed and never evicts replay protection silently.
func (w *Worker) claim(principal, id string) error {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.count >= 65536 {
		return ErrBusy
	}
	key := sha256.Sum256([]byte(principal + "\x00" + id))
	f, err := os.OpenFile(filepath.Join(w.claims, hex.EncodeToString(key[:])), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if errors.Is(err, os.ErrExist) {
		return ErrDuplicate
	}
	if err != nil {
		return ErrUnavailable
	}
	w.count++
	if err := f.Close(); err != nil {
		return ErrUnavailable
	}
	dir, err := os.Open(w.claims)
	if err != nil {
		return ErrUnavailable
	}
	defer dir.Close()
	if err := dir.Sync(); err != nil {
		return ErrUnavailable
	}
	return nil
}

func (w *Worker) Run(ctx context.Context, principal string, req Request) (Result, error) {
	denied := Result{ID: req.ID, ExitCode: -1}
	t, ok := w.byName[req.Template]
	if !ok || !validID.MatchString(req.ID) || principal == "" || len(principal) > 256 {
		return denied, ErrDenied
	}
	if err := ctx.Err(); err != nil {
		return denied, err
	}
	release, ok := w.reserve(t.CPUs, t.MemoryMiB)
	if !ok || release == nil {
		return denied, ErrBusy
	}
	defer release()
	if err := w.claim(principal, req.ID); err != nil {
		return denied, err
	}
	ctx, cancel := context.WithTimeout(ctx, time.Duration(t.TimeoutSeconds)*time.Second)
	defer cancel()
	result, err := w.launch(ctx, w.cfg, t, req.ID)
	if ctx.Err() != nil {
		return denied, ctx.Err()
	}
	if err != nil {
		return denied, ErrUnavailable
	}
	result.ID = req.ID
	return result, nil
}

func args(t template, alias string) []string {
	return append([]string{"run", "--rm", "--network", "none", "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
		"--cpus", fmt.Sprint(t.CPUs), "--memory-mb", fmt.Sprint(t.MemoryMiB), "--pids-limit", "64", "--entrypoint", "", alias}, t.Argv...)
}

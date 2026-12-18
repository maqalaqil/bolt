// Package cluster owns the opt-in Mesh worker and its resource admission policy.
package cluster

import (
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"crypto/tls"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"runtime"
	"sort"
	"strings"
	"sync"
	"time"

	"boltrun.dev/mesh/internal/builtin"
	"boltrun.dev/mesh/internal/cache"
	"boltrun.dev/mesh/internal/jobs"
	"boltrun.dev/mesh/internal/model"
	"boltrun.dev/mesh/internal/shard"
	"boltrun.dev/mesh/internal/trust"
)

type Config struct {
	Dir             string
	CPUs, MemoryMiB int
	EnableJobs      bool
	Share           []string
}
type Node struct {
	Trust  *trust.Store
	Cache  *cache.Store
	jobs   *jobs.Worker
	shards *shard.Server
	shared map[string]bool
	pool   budget
	active chan struct{}
}
type budget struct {
	sync.Mutex
	cpu, ram, usedCPU, usedRAM int
	completed                  uint64
}

func (b *budget) reserve(cpu, ram int) (func(), bool) {
	b.Lock()
	defer b.Unlock()
	if cpu < 1 || ram < 1 || cpu > b.cpu-b.usedCPU || ram > b.ram-b.usedRAM {
		return nil, false
	}
	b.usedCPU += cpu
	b.usedRAM += ram
	var once sync.Once
	return func() { once.Do(func() { b.Lock(); b.usedCPU -= cpu; b.usedRAM -= ram; b.completed++; b.Unlock() }) }, true
}

var SampleID = (cache.Manifest{Weights: builtin.Weights, Tokenizer: builtin.Vocab}).ID()

func ModelID(name string) string {
	if name == "stories" {
		return SampleID
	}
	return name
}
func validID(id string) bool {
	if len(id) != 64 || strings.ToLower(id) != id {
		return false
	}
	_, err := hex.DecodeString(id)
	return err == nil
}

func Open(c Config) (*Node, error) {
	if c.CPUs < 1 || c.CPUs > runtime.NumCPU() || c.MemoryMiB < 64 || c.MemoryMiB > 1<<20 {
		return nil, errors.New("invalid CPU or memory share (1 to host CPU count, 64 to 1048576 MiB)")
	}
	if c.Dir == "" {
		return nil, errors.New("empty state directory")
	}
	if err := os.MkdirAll(c.Dir, 0700); err != nil {
		return nil, err
	}
	fi, err := os.Lstat(c.Dir)
	if err != nil || !trust.OwnedState(fi) {
		return nil, errors.New("use a private state directory (0700 on Unix)")
	}
	ts, err := trust.Open(c.Dir)
	if err != nil {
		return nil, err
	}
	cs, err := cache.Open(c.Dir)
	if err != nil {
		return nil, err
	}
	n := &Node{Trust: ts, Cache: cs, shared: map[string]bool{}, pool: budget{cpu: c.CPUs, ram: c.MemoryMiB}, active: make(chan struct{}, 16)}
	if _, _, err = cs.Resolve(SampleID); err != nil {
		w, e := builtin.Read("stories260K.bin")
		if e != nil {
			return nil, e
		}
		defer w.Close()
		t, e := builtin.Read("tok512.bin")
		if e != nil {
			return nil, e
		}
		defer t.Close()
		m, e := cs.Import(w, t)
		if e != nil {
			return nil, e
		}
		if m.ID() != SampleID {
			return nil, errors.New("embedded model integrity error")
		}
	}
	for _, s := range c.Share {
		id := ModelID(s)
		if !validID(id) {
			return nil, errors.New("invalid model ID")
		}
		if _, _, err = cs.Resolve(id); err != nil {
			return nil, fmt.Errorf("model %s unavailable: %w", id, err)
		}
		n.shared[id] = true
	}
	if c.EnableJobs {
		n.jobs, err = jobs.Open(c.Dir, n.pool.reserve)
		if err != nil {
			return nil, err
		}
	}
	n.shards = shard.New(func(ctx context.Context, id string) (shard.Files, error) {
		if !n.shared[id] {
			return shard.Files{}, errors.New("unavailable model")
		}
		w, t, e := cs.ResolveContext(ctx, id)
		return shard.Files{Weights: w, Tokenizer: t}, e
	}, n.pool.reserve)
	return n, nil
}
func (n *Node) Close() { n.shards.Close() }

type Status struct {
	GPU        string       `json:"gpu"`
	OS         string       `json:"os"`
	Arch       string       `json:"arch"`
	CPUs       int          `json:"cpus"`
	Memory     int          `json:"memory_mib"`
	FreeCPU    int          `json:"free_cpus"`
	FreeMemory int          `json:"free_memory_mib"`
	Completed  uint64       `json:"completed_reservations"`
	Models     []string     `json:"models"`
	Templates  []jobs.Offer `json:"templates,omitempty"`
}

func (n *Node) Status() Status {
	b := &n.pool
	b.Lock()
	s := Status{GPU: model.GPUName(), OS: runtime.GOOS, Arch: runtime.GOARCH, CPUs: b.cpu, Memory: b.ram, FreeCPU: b.cpu - b.usedCPU, FreeMemory: b.ram - b.usedRAM, Completed: b.completed, Models: []string{}}
	b.Unlock()
	for id := range n.shared {
		s.Models = append(s.Models, id)
	}
	sort.Strings(s.Models)
	if n.jobs != nil {
		s.Templates = n.jobs.Templates()
	}
	return s
}

type Request struct {
	Messages  []model.Message `json:"messages,omitempty"`
	Model     string          `json:"model"`
	Prompt    string          `json:"prompt"`
	MaxTokens int             `json:"max_tokens"`
}
type Reply struct {
	Text   string `json:"text"`
	Worker string `json:"worker"`
}

func (r Request) validate() error {
	if r.Messages != nil && (r.Prompt != "" || model.ValidateMessages(r.Messages) != nil) {
		return errors.New("invalid chat messages")
	}
	if !validID(r.Model) || r.MaxTokens < 1 || r.MaxTokens > model.MaxNewTokens || len(r.Prompt) > model.MaxPromptBytes {
		return errors.New("invalid model, prompt or token limit")
	}
	return nil
}
func (n *Node) Local(ctx context.Context, r Request) (Reply, error) {
	if err := r.validate(); err != nil {
		return Reply{}, err
	}
	w, t, err := n.Cache.ResolveContext(ctx, r.Model)
	if err != nil {
		return Reply{}, err
	}
	c, err := model.Inspect(w)
	if err != nil {
		return Reply{}, err
	}
	count := min(c.SeqLen, model.MaxContext)
	bytes, err := c.MemoryBytes(0, c.Layers, count)
	if err != nil {
		return Reply{}, err
	}
	// Reserve room for tokenization and temporary buffers as well as layer weights.
	mib := int((bytes+(1<<20)-1)>>20) + 64
	free, ok := n.pool.reserve(1, mib)
	if !ok {
		return Reply{}, errors.New("model exceeds available worker budget")
	}
	defer free()
	tok, err := model.LoadTokenizer(t, c.Vocab)
	if err != nil {
		return Reply{}, err
	}
	s, err := model.Load(ctx, w, 0, c.Layers, count, bytes)
	if err != nil {
		return Reply{}, err
	}
	out, err := model.Generate(model.WithChat(ctx, r.Messages), s, tok, r.Prompt, r.MaxTokens)
	return Reply{Text: out, Worker: "local"}, err
}
func Decode(r io.Reader, v any) error {
	d := json.NewDecoder(r)
	d.DisallowUnknownFields()
	if err := d.Decode(v); err != nil {
		return err
	}
	if d.Decode(new(any)) != io.EOF {
		return errors.New("unexpected trailing data")
	}
	return nil
}
func JSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(v)
}
func (n *Node) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	if r.URL.RawQuery != "" || r.URL.RawPath != "" || r.Header.Get("Origin") != "" {
		http.Error(w, "denied", 403)
		return
	}
	var grant string
	switch {
	case r.Method == "GET" && r.URL.Path == "/v1/status":
		grant = "status"
	case r.Method == "POST" && r.URL.Path == "/v1/jobs":
		grant = "jobs"
	case r.Method == "POST" && (r.URL.Path == "/v1/infer" || r.URL.Path == "/v1/infer-gpu"):
		grant = "infer"
	case r.Method == "POST" && strings.HasPrefix(r.URL.Path, "/v1/shard/"):
		grant = "shard"
	case r.Method == "GET" && strings.HasPrefix(r.URL.Path, "/v1/cache/"):
		grant = "cache"
	default:
		http.NotFound(w, r)
		return
	}
	peer, allowed := n.Trust.Authorize(r, grant)
	if !allowed {
		http.Error(w, "denied", 403)
		return
	}
	select {
	case n.active <- struct{}{}:
		defer func() { <-n.active }()
	default:
		http.Error(w, "busy", 429)
		return
	}
	// Bind long-lived operations to the actual certificate, not a reusable label.
	if r.TLS == nil || len(r.TLS.PeerCertificates) != 1 {
		http.Error(w, "denied", 403)
		return
	}
	pin := fmt.Sprintf("%x", sha256.Sum256(r.TLS.PeerCertificates[0].Raw))
	start := time.Now()
	result := &auditWriter{ResponseWriter: w, code: 200}
	defer func() {
		log.Printf("peer=%s device=%s action=%s status=%d elapsed_ms=%d", peer, pin[:12], grant, result.code, time.Since(start).Milliseconds())
	}()
	w = result
	timeout := 2 * time.Minute
	if grant == "cache" || grant == "shard" || grant == "infer" {
		timeout = 15 * time.Minute
	}
	ctx, cancel := context.WithTimeout(r.Context(), timeout)
	defer cancel()
	// A grant removed while a job is running cancels the request as well.
	go func() {
		tick := time.NewTicker(time.Second)
		defer tick.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-tick.C:
				if current, ok := n.Trust.Authorize(r, grant); !ok || subtle.ConstantTimeCompare([]byte(current), []byte(peer)) != 1 {
					cancel()
					return
				}
			}
		}
	}()
	req := r.WithContext(ctx)
	req.Body = http.MaxBytesReader(w, r.Body, 2<<20)
	switch grant {
	case "status":
		JSON(w, n.Status())
	case "cache":
		n.Cache.Serve(w, req, func(id string) bool { return n.shared[id] })
	case "shard":
		n.shards.Serve(w, req, pin)
	case "jobs":
		var j jobs.Request
		if n.jobs == nil {
			http.Error(w, "job execution disabled", 403)
			return
		}
		if Decode(req.Body, &j) != nil {
			http.Error(w, "bad request", 400)
			return
		}
		out, err := n.jobs.Run(ctx, pin, j)
		if err != nil {
			http.Error(w, "job declined", 409)
			return
		}
		JSON(w, out)
	case "infer":
		if r.URL.Path == "/v1/infer-gpu" && model.GPUName() == "" {
			http.Error(w, "GPU not enabled", 409)
			return
		}
		var q Request
		if Decode(req.Body, &q) != nil || q.validate() != nil {
			http.Error(w, "bad request", 400)
			return
		}
		if !n.shared[q.Model] {
			http.Error(w, "model unavailable", 403)
			return
		}
		out, err := n.Local(ctx, q)
		if err != nil {
			http.Error(w, "cannot run under this model or budget", 409)
			return
		}
		JSON(w, out)
	}
}

type auditWriter struct {
	http.ResponseWriter
	code int
}

func (w *auditWriter) WriteHeader(code int) { w.code = code; w.ResponseWriter.WriteHeader(code) }
func (n *Node) Server(addr string) *http.Server {
	return &http.Server{Addr: addr, Handler: n, TLSConfig: n.Trust.ServerTLS(), ReadHeaderTimeout: 5 * time.Second, ReadTimeout: 30 * time.Second, WriteTimeout: 16 * time.Minute, IdleTimeout: 20 * time.Second, MaxHeaderBytes: 16384, TLSNextProto: map[string]func(*http.Server, *tls.Conn, http.Handler){}}
}

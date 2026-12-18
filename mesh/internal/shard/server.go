// Package shard runs contiguous ranges of a transformer on separate hosts.
// The caller supplies the authenticated principal and a grant-checked model lookup.
package shard

import (
	"context"
	"crypto/rand"
	"encoding/binary"
	"encoding/hex"
	"io"
	"math"
	"net/http"
	"sync"
	"time"

	"boltrun.dev/mesh/internal/model"
)

type Files struct{ Weights, Tokenizer string }
type Lookup func(ctx context.Context, id string) (Files, error)
type Reserve func(cpus, memoryMiB int) (release func(), ok bool)

// All wire fields use fixed widths. One frame never exceeds 513 KiB.
// open = 32 bytes of model digest, split uint16, context uint16
// open-range = open followed by exclusive end layer uint16
// Either open can require a local GPU by appending "-gpu" to the path.
// An intermediate step returns next position, rows and row-major FP32.
// A final step returns next position and greedy token ID.
// step = 32 bytes of ticket, position uint16, rows uint16, row-major FP32
// close = 32 bytes of ticket
const (
	prefix            = "/v1/shard/"
	mime              = "application/octet-stream"
	keyLen            = 32
	header            = keyLen + 4
	maxRows           = 16
	maxFrame          = header + maxRows*8192*4
	maxLeases         = 16
	perPeer           = 2
	MiB               = 1 << 20
	RunTimeout        = 15 * time.Minute
	workerOverheadMiB = 8
)

var order = binary.LittleEndian

type ticket [keyLen]byte

type lease struct {
	principal    string
	ctx          context.Context
	cancel       context.CancelFunc
	idle         *time.Timer
	busy         bool
	stage        *model.Stage
	release      func()
	next, limit  int
	intermediate bool
}

type Server struct {
	lookup         Lookup
	reserve        Reserve
	mu             sync.Mutex
	active         sync.WaitGroup
	leases         map[ticket]*lease
	closed         bool
	lifetime, idle time.Duration
}

func New(lookup Lookup, reserve Reserve) *Server {
	return &Server{lookup: lookup, reserve: reserve, leases: make(map[ticket]*lease), lifetime: RunTimeout, idle: 2 * time.Minute}
}

// stopLocked signals cancellation immediately. A stage still executing is
// charged until finish releases its last reference, even on disconnect.
func (s *Server) stopLocked(id ticket, l *lease) {
	l.cancel()
	if l.idle != nil {
		l.idle.Stop()
	}
	if !l.busy {
		delete(s.leases, id)
		l.stage = nil
		if l.release != nil {
			l.release()
			l.release = nil
		}
	}
}
func (s *Server) Close() {
	s.mu.Lock()
	s.closed = true
	for id, l := range s.leases {
		s.stopLocked(id, l)
	}
	s.mu.Unlock()
	s.active.Wait()
}
func (s *Server) expire(id ticket, l *lease) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.leases[id] == l {
		s.stopLocked(id, l)
	}
}
func (s *Server) create(owner string) (ticket, *lease) {
	var id ticket
	if _, err := rand.Read(id[:]); err != nil {
		return id, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed || s.leases[id] != nil || len(s.leases) >= maxLeases {
		return id, nil
	}
	count := 0
	for _, l := range s.leases {
		if owner == l.principal {
			count++
		}
	}
	if count >= perPeer {
		return id, nil
	}
	ctx, cancel := context.WithTimeout(context.Background(), s.lifetime)
	l := &lease{principal: owner, ctx: ctx, cancel: cancel, busy: true}
	s.leases[id] = l
	s.active.Add(1)
	context.AfterFunc(ctx, func() { s.expire(id, l) })
	return id, l
}
func (s *Server) finish(id ticket, l *lease, keep bool) {
	defer s.active.Done()
	s.mu.Lock()
	defer s.mu.Unlock()
	l.busy = false
	if !keep || l.ctx.Err() != nil {
		s.stopLocked(id, l)
		return
	}
	l.idle = time.AfterFunc(s.idle, func() { s.expire(id, l) })
}
func (s *Server) acquire(id ticket, owner string) *lease {
	s.mu.Lock()
	defer s.mu.Unlock()
	l := s.leases[id]
	if s.closed || l == nil || l.principal != owner || l.busy || l.ctx.Err() != nil {
		return nil
	}
	if l.idle == nil || !l.idle.Stop() {
		return nil
	}
	l.busy = true
	s.active.Add(1)
	return l
}

func response(w http.ResponseWriter, b []byte) bool {
	w.Header().Set("Content-Type", mime)
	n, e := w.Write(b)
	return e == nil && n == len(b)
}
func (s *Server) Serve(w http.ResponseWriter, r *http.Request, principal string) {
	w.Header().Set("Cache-Control", "no-store")
	if principal == "" || len(principal) > 256 {
		http.Error(w, "denied", 403)
		return
	}
	if r.Method != http.MethodPost || r.Header.Get("Content-Type") != mime || r.URL.RawQuery != "" || r.URL.RawPath != "" {
		http.Error(w, "invalid shard request", 400)
		return
	}
	var maxSize int
	var opening, intermediate bool
	switch r.URL.Path {
	case prefix + "open", prefix + "open-gpu":
		opening, maxSize = true, header
	case prefix + "open-range", prefix + "open-range-gpu":
		opening, intermediate, maxSize = true, true, header+2
	case prefix + "step":
		maxSize = maxFrame
	case prefix + "close":
		maxSize = keyLen
	default:
		http.NotFound(w, r)
		return
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, int64(maxSize+1)))
	if err != nil || len(body) > maxSize || len(body) < keyLen || r.Context().Err() != nil {
		http.Error(w, "invalid frame", 400)
		return
	}
	id := ticket(body[:keyLen])
	if r.URL.Path == prefix+"close" {
		if len(body) != keyLen {
			http.Error(w, "invalid close", 400)
			return
		}
		s.mu.Lock()
		l := s.leases[id]
		if l != nil && l.principal == principal {
			s.stopLocked(id, l)
		}
		s.mu.Unlock()
		// Closing a missing or foreign lease is intentionally indistinguishable.
		w.WriteHeader(http.StatusNoContent)
		return
	}
	if len(body) < header {
		http.Error(w, "short frame", 400)
		return
	}
	a, b := int(order.Uint16(body[keyLen:])), int(order.Uint16(body[keyLen+2:]))
	if opening {
		if len(body) != maxSize {
			http.Error(w, "invalid open frame", 400)
			return
		}
		if (r.URL.Path == prefix+"open-gpu" || r.URL.Path == prefix+"open-range-gpu") && model.GPUName() == "" {
			http.Error(w, "GPU sharing unavailable", 409)
			return
		}
		end := 0
		if intermediate {
			end = int(order.Uint16(body[header:]))
			if end <= a {
				http.Error(w, "invalid intermediate range", 400)
				return
			}
		}
		s.open(w, r.Context(), principal, hex.EncodeToString(id[:]), a, end, b)
		return
	}
	s.step(w, r.Context(), principal, id, a, b, body[header:])
}

func (s *Server) open(w http.ResponseWriter, ctx context.Context, owner, modelID string, split, end, limit int) {
	if split < 1 || limit < 2 || limit > model.MaxContext {
		http.Error(w, "invalid stage", 400)
		return
	}
	id, l := s.create(owner)
	if l == nil {
		http.Error(w, "no lease available", 429)
		return
	}
	keep := false
	defer func() { s.finish(id, l, keep) }()
	stop := context.AfterFunc(ctx, l.cancel)
	defer stop()
	files, err := s.lookup(l.ctx, modelID)
	if err != nil {
		http.Error(w, "model unavailable", 403)
		return
	}
	c, err := model.Inspect(files.Weights)
	if err != nil {
		http.Error(w, "model unavailable", 403)
		return
	}
	l.intermediate = end != 0
	if l.intermediate && end >= c.Layers {
		http.Error(w, "intermediate stage must leave at least one final layer", 400)
		return
	}
	need, err := c.MemoryBytes(split, end, limit)
	if err != nil {
		http.Error(w, "invalid stage", 400)
		return
	}
	release, ok := s.reserve(1, int((need+MiB-1)/MiB)+workerOverheadMiB)
	if !ok || release == nil {
		http.Error(w, "insufficient worker capacity", 409)
		return
	}
	l.release = release
	l.stage, err = model.Load(l.ctx, files.Weights, split, end, limit, need)
	if err != nil || ctx.Err() != nil || l.ctx.Err() != nil || l.stage.Config() != c {
		http.Error(w, "stage unavailable", 409)
		return
	}
	l.limit = limit
	keep = response(w, id[:])
}

func (s *Server) step(w http.ResponseWriter, ctx context.Context, owner string, id ticket, pos, count int, raw []byte) {
	if count < 1 || count > maxRows {
		http.Error(w, "invalid row count", 400)
		return
	}
	l := s.acquire(id, owner)
	if l == nil {
		http.Error(w, "lease unavailable", 409)
		return
	}
	// A malformed or ambiguous step invalidates the lease. No retries can
	// accidentally append twice to another sequence's attention history.
	keep := false
	defer func() { s.finish(id, l, keep) }()
	stop := context.AfterFunc(ctx, l.cancel)
	defer stop()
	dim := l.stage.Config().Dim
	if pos != l.next || pos+count > l.limit || len(raw) != count*dim*4 {
		http.Error(w, "invalid activation frame", 400)
		return
	}
	vector := make([]float32, dim)
	var activations []byte
	if l.intermediate {
		activations = make([]byte, 4, 4+len(raw))
		order.PutUint16(activations, uint16(pos+count))
		order.PutUint16(activations[2:], uint16(count))
	}
	next := -1
	for row := 0; row < count; row++ {
		for j := range vector {
			vector[j] = math.Float32frombits(order.Uint32(raw))
			raw = raw[4:]
		}
		var err error
		var out []float32
		// Only the last prediction is part of this frame's response.
		step := l.stage.Step
		if !l.intermediate && row+1 < count {
			step = l.stage.Prefill
		}
		out, next, err = step(l.ctx, l.next, 0, vector)
		if err != nil || ctx.Err() != nil {
			http.Error(w, "invalid activation", 400)
			return
		}
		if l.intermediate {
			for _, v := range out {
				activations = order.AppendUint32(activations, math.Float32bits(v))
			}
		}
		l.next++
	}
	if l.intermediate {
		keep = response(w, activations) && l.next < l.limit
		return
	}
	var result [6]byte
	order.PutUint16(result[:], uint16(l.next))
	order.PutUint32(result[2:], uint32(next))
	keep = response(w, result[:]) && l.next < l.limit
}

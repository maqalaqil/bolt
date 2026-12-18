package cluster

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"

	"boltrun.dev/mesh/internal/cache"
	"boltrun.dev/mesh/internal/jobs"
	"boltrun.dev/mesh/internal/model"
	"boltrun.dev/mesh/internal/shard"
)

func (n *Node) peer(name string) (*http.Client, string, error) {
	list, err := n.Trust.List()
	if err != nil {
		return nil, "", err
	}
	for _, p := range list {
		if p.Name == name {
			client, e := n.Trust.Client(name)
			return client, "https://" + p.Address, e
		}
	}
	return nil, "", errors.New("unpaired worker")
}
func (n *Node) rpc(ctx context.Context, name, path string, input, output any) error {
	c, base, err := n.peer(name)
	if err != nil {
		return err
	}
	defer c.CloseIdleConnections()
	return pinnedRPC(ctx, c, base, path, input, output)
}

type workerHTTPError int

func (s workerHTTPError) Error() string { return fmt.Sprintf("worker returned HTTP %d", int(s)) }

func pinnedRPC(ctx context.Context, c *http.Client, base, path string, input, output any) error {
	var body io.Reader
	method := http.MethodGet
	if input != nil {
		data, err := json.Marshal(input)
		if err != nil {
			return err
		}
		body = bytes.NewReader(data)
		method = http.MethodPost
	}
	r, err := http.NewRequestWithContext(ctx, method, base+path, body)
	if err != nil {
		return err
	}
	if input != nil {
		r.Header.Set("Content-Type", "application/json")
	}
	resp, err := c.Do(r)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return workerHTTPError(resp.StatusCode)
	}
	data, err := io.ReadAll(io.LimitReader(resp.Body, 1<<20+1))
	if err != nil || len(data) > 1<<20 {
		return errors.New("invalid response size")
	}
	return Decode(bytes.NewReader(data), output)
}

type Report struct {
	Name   string `json:"name"`
	Online bool   `json:"online"`
	RTT    int64  `json:"status_ms"`
	Status
}

func (s Status) validCapacity() bool {
	return s.FreeCPU >= 0 && s.FreeMemory >= 0 && s.FreeCPU <= s.CPUs && s.FreeMemory <= s.Memory &&
		s.CPUs > 0 && s.CPUs <= 65536 && s.Memory >= 64 && s.Memory <= 1<<20 && len(s.Templates) <= 256 && len(s.Models) <= 256
}

func (n *Node) Probe(ctx context.Context, names []string) []Report {
	result := make([]Report, len(names))
	var wg sync.WaitGroup
	sem := make(chan struct{}, 12)
	for i, name := range names {
		wg.Add(1)
		go func() {
			defer wg.Done()
			result[i].Name = name
			sem <- struct{}{}
			defer func() { <-sem }()
			start := time.Now()
			child, cancel := context.WithTimeout(ctx, 4*time.Second)
			defer cancel()
			var s Status
			if err := n.rpc(child, name, "/v1/status", nil, &s); err != nil {
				return
			}
			if !s.validCapacity() {
				return
			}
			result[i] = Report{Name: name, Online: true, RTT: time.Since(start).Milliseconds(), Status: s}
		}()
	}
	wg.Wait()
	return result
}
func (n *Node) Run(ctx context.Context, names []string, template string, replicas int) ([]jobs.Result, error) {
	var nodes []jobs.Node
	for _, r := range n.Probe(ctx, names) {
		if r.Online {
			nodes = append(nodes, jobs.Node{Name: r.Name, CPUs: r.FreeCPU, MemoryMiB: r.FreeMemory, Templates: r.Templates})
		}
	}
	return jobs.Schedule(ctx, template, replicas, nodes, func(ctx context.Context, name string, q jobs.Request) (jobs.Result, error) {
		var result jobs.Result
		err := n.rpc(ctx, name, "/v1/jobs", q, &result)
		return result, err
	})
}
func (n *Node) Pull(ctx context.Context, name, id string) (cache.Manifest, error) {
	if !validID(id) {
		return cache.Manifest{}, errors.New("expected model digest")
	}
	c, b, e := n.peer(name)
	if e != nil {
		return cache.Manifest{}, e
	}
	defer c.CloseIdleConnections()
	return n.Cache.Pull(ctx, c, b, id)
}

// A capacity snapshot can guide placement but never authorizes a stage. Use
// the exact same pinned transports for preflight and for the subsequent opens.
func splitCapacity(ctx context.Context, peers []shard.Peer, names []string, id string) error {
	ctx, cancel := context.WithTimeout(ctx, 4*time.Second)
	defer cancel()
	errs := make([]error, len(peers))
	var wg sync.WaitGroup
	for i := range peers {
		wg.Add(1)
		go func() {
			defer wg.Done()
			p := &peers[i]
			p.FreeMemoryMiB = 0
			var s Status
			err := pinnedRPC(ctx, p.Client, p.BaseURL, "/v1/status", nil, &s)
			switch {
			case err == workerHTTPError(http.StatusForbidden):
				// A worker can allow shard without granting status. The
				// authenticated open still enforces every grant and budget.
				return
			case err != nil:
				errs[i] = err
			case !s.validCapacity():
				errs[i] = errors.New("invalid capacity report")
			case !slices.Contains(s.Models, id):
				errs[i] = errors.New("requested model is not shared")
			case s.FreeCPU < 1 || s.FreeMemory <= 8:
				errs[i] = errors.New("no free CPU slot or memory for a split stage")
			case p.RequireGPU && s.GPU == "":
				errs[i] = errors.New("GPU sharing is not enabled")
			default:
				p.FreeMemoryMiB = s.FreeMemory
			}
		}()
	}
	wg.Wait()
	for i, err := range errs {
		if err != nil {
			return fmt.Errorf("worker %s: %w", names[i], err)
		}
	}
	return ctx.Err()
}

func (n *Node) Split(ctx context.Context, name string, split int, r Request) (Reply, error) {
	return n.split(ctx, name, split, r, false)
}

func (n *Node) split(ctx context.Context, name string, split int, r Request, gpu bool) (Reply, error) {
	if e := r.validate(); e != nil {
		return Reply{}, e
	}
	names, e := Names(name)
	if e != nil || len(names) < 1 || len(names) > 7 || len(names) > 1 && split != 0 {
		return Reply{}, errors.New("choose one to seven distinct split workers, with --at only for one worker")
	}
	if gpu && model.GPUName() == "" {
		return Reply{}, errors.New("local GPU unavailable")
	}
	peers := make([]shard.Peer, 0, len(names))
	for _, who := range names {
		c, b, e := n.peer(who)
		if e != nil {
			return Reply{}, e
		}
		defer c.CloseIdleConnections()
		peers = append(peers, shard.Peer{Client: c, BaseURL: b, RequireGPU: gpu})
	}
	w, t, e := n.Cache.ResolveContext(ctx, r.Model)
	if e != nil {
		return Reply{}, e
	}
	release, ok := n.pool.reserve(1, n.pool.ram)
	if !ok {
		return Reply{}, errors.New("controller busy")
	}
	defer release()
	if err := splitCapacity(ctx, peers, names, r.Model); err != nil {
		return Reply{}, err
	}
	out, err := shard.GenerateMulti(model.WithChat(ctx, r.Messages), peers, shard.Files{Weights: w, Tokenizer: t}, r.Model, split, r.Prompt, r.MaxTokens, n.pool.ram)
	return Reply{Text: out, Worker: "local+" + strings.Join(names, "+")}, err
}

// A routing group is an explicit data-sharing decision. A failed completion
// can restart only before any text has been delivered and only inside the group.
type Router struct {
	Node       *Node
	Names      []string
	SplitPeer  string
	SplitAt    int
	RequireGPU bool
	mu         sync.Mutex
	inflight   map[string]int
}

func (r *Router) Generate(ctx context.Context, q Request) (Reply, error) {
	if e := q.validate(); e != nil {
		return Reply{}, e
	}
	if r.SplitPeer != "" {
		return r.Node.split(ctx, r.SplitPeer, r.SplitAt, q, r.RequireGPU)
	}
	if len(r.Names) == 0 {
		if r.RequireGPU && model.GPUName() == "" {
			return Reply{}, errors.New("local GPU unavailable")
		}
		return r.Node.Local(ctx, q)
	}
	names := slices.Clone(r.Names)
	var hosts []Report
	if len(names) == 1 {
		hosts = []Report{{Name: names[0], Online: true, Status: Status{FreeCPU: 1}}}
	} else {
		for _, s := range r.Node.Probe(ctx, names) {
			if s.Online && (!r.RequireGPU || s.GPU != "") && s.FreeCPU > 0 && s.FreeMemory > 0 && slices.Contains(s.Models, q.Model) {
				hosts = append(hosts, s)
			}
		}
	}
	var last error
	for len(hosts) > 0 {
		if ctx.Err() != nil {
			return Reply{}, ctx.Err()
		}
		r.mu.Lock()
		if r.inflight == nil {
			r.inflight = map[string]int{}
		}
		score := func(h Report) int { return h.FreeCPU - r.inflight[h.Name] }
		sort.SliceStable(hosts, func(i, j int) bool {
			a, b := hosts[i], hosts[j]
			if score(a) != score(b) {
				return score(a) > score(b)
			}
			return a.RTT < b.RTT
		})
		host := hosts[0].Name
		hosts = hosts[1:]
		r.inflight[host]++
		r.mu.Unlock()
		var reply Reply
		child, cancel := context.WithTimeout(ctx, shard.RunTimeout)
		path := "/v1/infer"
		if r.RequireGPU {
			path = "/v1/infer-gpu"
		}
		last = r.Node.rpc(child, host, path, q, &reply)
		cancel()
		r.mu.Lock()
		r.inflight[host]--
		r.mu.Unlock()
		if last == nil {
			reply.Worker = host
			return reply, nil
		}
	}
	if last != nil {
		return Reply{}, fmt.Errorf("no selected worker completed inference: %w", last)
	}
	return Reply{}, errors.New("no selected worker reported free capacity and the requested model")
}
func Names(s string) ([]string, error) {
	if s == "" {
		return nil, nil
	}
	names := strings.Split(s, ",")
	seen := map[string]bool{}
	for _, name := range names {
		if name == "" || name == "local" || len(name) > 63 || seen[name] || len(names) > 32 {
			return nil, errors.New("expected 1 to 32 distinct peer names (local is reserved)")
		}
		seen[name] = true
	}
	return names, nil
}

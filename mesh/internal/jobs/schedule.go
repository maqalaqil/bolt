// Package jobs schedules independent, administrator-defined Bolt jobs.
// Only a template name and an opaque request ID cross the wire.
package jobs

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"regexp"
	"strings"
	"sync"
)

const (
	MaxReplicas = 256
	maxParallel = 32
	maxOutput   = 32768
)

var (
	validName = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_-]{0,62}$`)
	validID   = regexp.MustCompile(`^[a-f0-9]{32}$`)
)

type Offer struct {
	Name      string `json:"name"`
	CPUs      int    `json:"cpus"`
	MemoryMiB int    `json:"memory_mib"`
}

type Node struct {
	Name      string  `json:"name"`
	CPUs      int     `json:"cpus"`
	MemoryMiB int     `json:"memory_mib"`
	Templates []Offer `json:"templates"`
}

type Request struct {
	ID       string `json:"id"`
	Template string `json:"template"`
}

type Result struct {
	ID        string `json:"id"`
	Node      string `json:"node,omitempty"`
	ExitCode  int    `json:"exit_code"`
	Output    string `json:"output,omitempty"`
	Truncated bool   `json:"truncated,omitempty"`
	Error     string `json:"error,omitempty"`
}

func newID() (string, error) {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(b[:]), nil
}

// Schedule interleaves available slots across workers. Faster workers claim
// additional replicas from the queue. A failed RPC has an unknown outcome and
// is never replayed, even on another host.
func Schedule(ctx context.Context, template string, replicas int, nodes []Node,
	run func(context.Context, string, Request) (Result, error)) ([]Result, error) {
	if !validName.MatchString(template) || replicas < 1 || replicas > MaxReplicas || run == nil {
		return nil, errors.New("expected a template and 1 to 256 replicas")
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	capacity := map[string]int{}
	var names []string
	for _, n := range nodes {
		if n.Name == "" || len(n.Name) > 128 || n.CPUs <= 0 || n.MemoryMiB <= 0 {
			continue
		}
		if _, seen := capacity[n.Name]; seen {
			continue
		}
		for _, o := range n.Templates {
			if o.Name == template && o.CPUs > 0 && o.MemoryMiB > 0 {
				slots := min(n.CPUs/o.CPUs, n.MemoryMiB/o.MemoryMiB)
				if slots > 0 {
					capacity[n.Name] = slots
					names = append(names, n.Name)
				}
				break
			}
		}
	}
	if len(names) == 0 {
		return nil, errors.New("no worker offers this template within available CPU and memory budgets")
	}
	slots := make([]string, 0, min(replicas, maxParallel))
	for round := 0; len(slots) < cap(slots); round++ {
		prev := len(slots)
		for _, name := range names {
			if capacity[name] > round {
				slots = append(slots, name)
			}
			if len(slots) == cap(slots) {
				break
			}
		}
		if prev == len(slots) {
			break
		}
	}
	results := make([]Result, replicas)
	for i := range results {
		id, err := newID()
		if err != nil {
			return nil, err
		}
		results[i] = Result{ID: id, ExitCode: -1, Error: "not dispatched"}
	}
	queue := make(chan int, replicas)
	for i := len(slots); i < replicas; i++ {
		queue <- i
	}
	close(queue)
	var wg sync.WaitGroup
	for first, host := range slots {
		wg.Add(1)
		go func() {
			defer wg.Done()
			// Reserve a first task for every slot so even zero-latency
			// dispatchers exercise all selected workers.
			for i, ok := first, true; ok && ctx.Err() == nil; i, ok = <-queue {
				id := results[i].ID
				r, err := run(ctx, host, Request{ID: id, Template: template})
				if err != nil || r.ID != id {
					results[i] = Result{ID: id, Node: host, ExitCode: -1, Error: "dispatch failed or response invalid; outcome unknown"}
					// Do not assign subsequent work to a failed connection.
					return
				}
				r.Node = host
				if len(r.Output) > maxOutput {
					r.Output = r.Output[:maxOutput]
					r.Truncated = true
				}
				r.Output = strings.ToValidUTF8(r.Output, "?")
				if r.Error != "" {
					r.Error = "worker rejected or stopped the job"
					r.ExitCode = -1
				}
				results[i] = r
			}
		}()
	}
	wg.Wait()
	return results, ctx.Err()
}

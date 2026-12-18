package shard

import (
	"errors"
	"fmt"
	"math"

	"boltrun.dev/mesh/internal/model"
)

// placement returns exclusive layer ends in controller-selected order.
// The candidate cost is bytes² / usable capacity, so the minimum balances
// memory pressure across heterogeneous nodes. Dynamic programming keeps the
// optimum for each layer prefix without enumerating all possible partitions.
func placement(c model.Config, peers []Peer, split, limit, memoryMiB int) ([]int, int64, error) {
	first, need, err := firstStage(c, len(peers), split, limit, memoryMiB)
	if err != nil {
		return nil, 0, err
	}
	count := len(peers) + 1
	ends := make([]int, count)
	budgets := make([]int64, count)
	budgets[0] = int64(memoryMiB-64) * MiB
	fallback := split != 0
	for i, p := range peers {
		if p.FreeMemoryMiB == 0 {
			fallback = true
			continue
		}
		if p.FreeMemoryMiB <= workerOverheadMiB || p.FreeMemoryMiB > 1<<20 {
			return nil, 0, fmt.Errorf("worker %d: invalid memory share", i+1)
		}
		budgets[i+1] = int64(p.FreeMemoryMiB-workerOverheadMiB) * MiB
	}
	if fallback {
		// Without every status grant, keep the original near-even plan.
		// A worker that withheld status still enforces its own limits.
		ends[0] = first
		for i := 1; i < count; i++ {
			start := ends[i-1]
			ends[i] = start + (c.Layers-start)/(count-i)
			n, err := c.MemoryBytes(start, ends[i], limit)
			if err != nil {
				return nil, 0, err
			}
			if budgets[i] != 0 && n > budgets[i] {
				return nil, 0, fmt.Errorf("worker %d: selected layers exceed available memory; allow status on all workers for automatic placement or increase the share", i)
			}
		}
		return ends, need, nil
	}
	prev := make([][]int, count)
	best := make([]float64, c.Layers+1)
	for i := 1; i < len(best); i++ {
		best[i] = math.Inf(1)
	}
	for i, budget := range budgets {
		prev[i] = make([]int, c.Layers+1)
		next := make([]float64, c.Layers+1)
		for j := range next {
			next[j] = math.Inf(1)
		}
		for start, score := range best {
			if math.IsInf(score, 1) {
				continue
			}
			for end := start + 1; end <= c.Layers-(count-i-1); end++ {
				if i == count-1 && end != c.Layers {
					continue
				}
				n, err := c.MemoryBytes(start, end, limit)
				if err != nil {
					return nil, 0, err
				}
				if n > budget {
					continue
				}
				cost := score + float64(n)*float64(n)/float64(budget)
				if cost < next[end] {
					next[end] = cost
					prev[i][end] = start
				}
			}
		}
		best = next
	}
	if math.IsInf(best[c.Layers], 1) {
		return nil, 0, errors.New("no contiguous layer split fits the selected devices; increase the memory shares or reduce the prompt and token limit")
	}
	end := c.Layers
	for i := count - 1; i >= 0; i-- {
		ends[i] = end
		end = prev[i][end]
	}
	need, err = c.MemoryBytes(0, ends[0], limit)
	return ends, need, err
}

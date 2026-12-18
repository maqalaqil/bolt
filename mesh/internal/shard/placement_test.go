package shard

import (
	"slices"
	"testing"

	"boltrun.dev/mesh/internal/model"
)

func TestPlacementAcrossUnequalBudgets(t *testing.T) {
	// Only calculate sizes. A real checkpoint with these dimensions
	// would require more than four GiB on disk.
	c := model.Config{Dim: 4096, Hidden: 11008, Layers: 12, Heads: 32, KVHeads: 8, Vocab: 32000, SeqLen: 2048}
	const limit = 1024
	share := func(start, end, extra int) int {
		n, err := c.MemoryBytes(start, end, limit)
		if err != nil {
			t.Fatal(err)
		}
		return int((n+MiB-1)/MiB) + extra
	}
	// Neither a near-even split nor a greedy controller-first fit would
	// work for all of these 3-machine configurations.
	for _, ends := range [][]int{{1, 8, 12}, {8, 9, 12}, {2, 3, 12}} {
		local := share(0, ends[0], 64)
		workers := []Peer{{FreeMemoryMiB: share(ends[0], ends[1], 8)}, {FreeMemoryMiB: share(ends[1], 12, 8)}}
		got, need, err := placement(c, workers, 0, limit, local)
		if err != nil || !slices.Equal(got, ends) || need > int64(local-64)*MiB {
			t.Fatalf("want %v, got %v: %v", ends, got, err)
		}
		workers[1].FreeMemoryMiB--
		if _, _, err = placement(c, workers, 0, limit, local); err == nil {
			t.Fatal("overcommitted final stage")
		}
	}
}
func TestPlacementRespectsManualAndUnknownShares(t *testing.T) {
	c, err := model.Inspect(files.Weights)
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		workers []Peer
		at      int
		want    []int
	}{
		{[]Peer{{FreeMemoryMiB: 128}, {}}, 0, []int{1, 3, 5}},
		{[]Peer{{FreeMemoryMiB: 128}}, 4, []int{4, 5}},
	} {
		got, _, err := placement(c, tc.workers, tc.at, 32, 128)
		if err != nil || !slices.Equal(got, tc.want) {
			t.Fatalf("want %v, got %v: %v", tc.want, got, err)
		}
	}
}

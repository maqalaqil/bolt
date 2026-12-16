package model

import (
	"context"
	"errors"
	"math"
	"os"
	"path/filepath"
	"sync"
	"testing"
)

func TestGPUDispatch(t *testing.T) {
	ctx := context.Background()
	calls := 0
	run := func(dst, mat, x []float32) error {
		calls++
		if len(mat) > maxGPUFloats || len(mat) != len(dst)*len(x) {
			t.Fatal("oversized dispatch")
		}
		for i := range dst {
			dst[i] = mat[i*len(x)]
		}
		return nil
	}
	dev := &accelerator{slot: make(chan struct{}, 1), run: run}
	const rows = 513
	x := make([]float32, 2048)
	mat := make([]float32, len(x)*rows)
	mat[len(mat)-len(x)] = 12
	dst := make([]float32, rows)
	if err := dev.project(ctx, dst, mat, x); err != nil || dst[rows-1] != 12 || calls != 2 {
		t.Fatal(err, calls)
	}
	if err := dev.project(ctx, dst, mat[:1], x); err == nil {
		t.Fatal("bad shape accepted")
	}
	stopped, cancel := context.WithCancel(ctx)
	cancel()
	if err := dev.project(stopped, dst, mat, x); !errors.Is(err, context.Canceled) || calls != 2 {
		t.Fatal("cancellation ignored")
	}
	mat[0] = float32(math.Inf(1))
	if err := dev.project(ctx, dst, mat, x); err == nil {
		t.Fatal("invalid device output accepted")
	}
	fail := errors.New("device lost")
	dev.run = func([]float32, []float32, []float32) error { return fail }
	before := activeGPU.Swap(dev)
	defer activeGPU.Store(before)
	if err := project(ctx, dst, mat, x); !errors.Is(err, fail) {
		t.Fatal("silent fallback", err)
	}
}

func TestGPUHardware(t *testing.T) {
	if os.Getenv("BOLT_MESH_TEST_GPU") != "1" {
		t.Skip("set BOLT_MESH_TEST_GPU=1 on a GPU host")
	}
	before := activeGPU.Load()
	defer activeGPU.Store(before)
	name, err := GPUAvailable()
	if err != nil {
		t.Fatal(err)
	}
	if GPUName() != "" {
		t.Fatal("probe enabled GPU")
	}
	if err = EnableGPU(); err != nil || name == "" || GPUName() != name {
		t.Fatal(name, err)
	}
	t.Log(name)
	ctx := context.Background()
	var wg sync.WaitGroup
	for g := range 4 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			const width, rows = 173, 131
			x := make([]float32, width)
			w := make([]float32, width*rows)
			for i := range x {
				x[i] = float32(i%7 + g)
			}
			for i := range w {
				w[i] = float32(i%5 - 2)
			}
			dst := make([]float32, rows)
			if err := project(ctx, dst, w, x); err != nil {
				t.Error(err)
				return
			}
			for i, val := range dst {
				if val != dot(x, w[i*width:]) {
					t.Errorf("wrong GPU projection at row %d", i)
					return
				}
			}
		}()
	}
	wg.Wait()
	dir := filepath.Join("..", "builtin")
	path := filepath.Join(dir, "stories260K.bin")
	c, err := Inspect(path)
	if err != nil {
		t.Fatal(err)
	}
	tok, err := LoadTokenizer(filepath.Join(dir, "tok512.bin"), c.Vocab)
	if err != nil {
		t.Fatal(err)
	}
	stage, err := Load(ctx, path, 0, 0, 64, 2<<20)
	if err != nil {
		t.Fatal(err)
	}
	out, err := Generate(ctx, stage, tok, "Once upon a time", 8)
	if err != nil || out != ", there was a little girl" {
		t.Fatal(out, err)
	}
	t.Log(out)
}

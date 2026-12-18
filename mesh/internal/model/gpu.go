package model

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
)

// This process owns one queue. Callers can only ask for fixed matrix projections,
// never submit device code, choose driver paths, or reference device memory.
type accelerator struct {
	name   string
	run    func(dst, matrix, x []float32) error
	packed func(dst []float32, matrix []byte, x []float32, kind uint32) error
	slot   chan struct{}
}

const maxGPUFloats = 1 << 20 // 4 MiB of matrix data in one dispatch

var (
	activeGPU atomic.Pointer[accelerator]
	detectGPU = sync.OnceValues(openGPU)
)

// Only advertise a device after real command submission and readback. Use
// signed scales and a nonzero code to catch incompatible packed arithmetic.
func testedGPU(d *accelerator) (*accelerator, error) {
	d.slot = make(chan struct{}, 1)
	ctx := context.Background()
	dst := make([]float32, 2)
	if err := d.project(ctx, dst, []float32{2, 3, 4, 5, 6, 7}, []float32{1, 2, 3}); err != nil || dst[0] != 20 || dst[1] != 38 {
		return nil, errors.New("GPU projection self-test failed")
	}
	if d.packed != nil {
		block, x := make([]byte, 210), make([]float32, 256)
		block[0], block[192], block[209], x[0] = 1, 254, 0x30, 4 // (1-32) * -2 * 0.125 * 4
		if err := d.projectPacked(ctx, dst[:1], block, x, ggQ6K); err != nil || dst[0] != 31 {
			return nil, errors.New("packed GPU projection self-test failed")
		}
	}
	return d, nil
}

// GPUAvailable probes a driver and runs a known-answer check. It does not
// activate GPU inference. A process restart allows retry after a driver change.
func GPUAvailable() (string, error) {
	d, err := detectGPU()
	if err != nil {
		return "", err
	}
	return d.name, nil
}

// EnableGPU is an explicit, process-wide opt-in, set at worker or CLI startup.
func EnableGPU() error {
	d, err := detectGPU()
	if err != nil {
		return err
	}
	activeGPU.Store(d)
	return nil
}

// GPUName is empty until EnableGPU succeeds.
func GPUName() string {
	if d := activeGPU.Load(); d != nil {
		return d.name
	}
	return ""
}

func (d *accelerator) project(ctx context.Context, dst, matrix, x []float32) error {
	if len(x) < 1 || len(x) > 32768 || len(dst) < 1 || len(dst) > maxVocab || len(matrix) != len(dst)*len(x) {
		return errors.New("invalid GPU projection shape")
	}
	return d.dispatch(ctx, dst, maxGPUFloats/len(x), func(first, end int) error {
		return d.run(dst[first:end], matrix[first*len(x):end*len(x)], x)
	})
}

func (d *accelerator) projectPacked(ctx context.Context, dst []float32, matrix []byte, x []float32, kind uint32) error {
	// New GGML formats must also implement a device decoder before dispatch.
	switch kind {
	case ggF32, ggF16, ggBF16, ggQ4_0, ggQ4_1, ggQ5_0, ggQ5_1, ggQ8_0, ggQ4K, ggQ5K, ggQ6K:
	default:
		return errors.New("unsupported packed GPU encoding")
	}
	block, size := ggmlBlock(kind)
	if d.packed == nil || block == 0 || len(x) < 1 || len(x) > 32768 || len(x)%block != 0 || len(dst) < 1 || len(dst) > maxVocab {
		return errors.New("invalid packed GPU projection shape or encoding")
	}
	stride := len(x) / block * size
	if len(matrix)%stride != 0 || len(matrix)/stride != len(dst) {
		return errors.New("invalid packed GPU matrix size")
	}
	return d.dispatch(ctx, dst, 4*maxGPUFloats/stride, func(first, end int) error {
		return d.packed(dst[first:end], matrix[first*stride:end*stride], x, kind)
	})
}

func (d *accelerator) dispatch(ctx context.Context, dst []float32, rows int, run func(first, end int) error) error {
	// The same bounded allocation policy applies to output logits and FFN gates.
	// No host pointer may remain owned by a driver after run returns.
	for first := 0; first < len(dst); first += rows {
		end := min(first+rows, len(dst))
		select {
		case <-ctx.Done():
			return ctx.Err()
		case d.slot <- struct{}{}:
		}
		err := ctx.Err()
		if err == nil {
			err = run(first, end)
		}
		<-d.slot
		if err != nil {
			return fmt.Errorf("GPU projection: %w", err)
		}
		if err = ctx.Err(); err != nil {
			return err
		}
		for _, v := range dst[first:end] {
			if !finite(v) {
				return errors.New("nonfinite GPU projection")
			}
		}
	}
	return nil
}

package model

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
)

// This process owns one queue. Callers can only ask for fixed FP32 projections,
// never submit device code, choose driver paths, or reference device memory.
type accelerator struct {
	name string
	run  func(dst, matrix, x []float32) error
	slot chan struct{}
}

const maxGPUFloats = 1 << 20 // 4 MiB of matrix data in one dispatch

var (
	activeGPU atomic.Pointer[accelerator]
	detectGPU = sync.OnceValues(func() (*accelerator, error) {
		d, err := openGPU()
		if err != nil {
			return nil, err
		}
		d.slot = make(chan struct{}, 1)
		// Only advertise a device that can execute our kernel, including readback.
		dst := make([]float32, 2)
		if err = d.project(context.Background(), dst, []float32{2, 3, 4, 5, 6, 7}, []float32{1, 2, 3}); err != nil || dst[0] != 20 || dst[1] != 38 {
			return nil, errors.New("GPU projection self-test failed")
		}
		return d, nil
	})
)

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
	// The same bounded allocation policy applies to output logits and FFN gates.
	// No host pointer may remain owned by a driver after run returns.
	rows := maxGPUFloats / len(x)
	for first := 0; first < len(dst); first += rows {
		end := min(first+rows, len(dst))
		select {
		case <-ctx.Done():
			return ctx.Err()
		case d.slot <- struct{}{}:
		}
		err := ctx.Err()
		if err == nil {
			err = d.run(dst[first:end], matrix[first*len(x):end*len(x)], x)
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

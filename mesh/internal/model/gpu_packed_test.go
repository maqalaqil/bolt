package model

import (
	"context"
	"encoding/binary"
	"errors"
	"math"
	"math/rand"
	"os"
	"testing"
)

func TestGPUPackedDispatch(t *testing.T) {
	ctx := context.Background()
	calls := 0
	d := &accelerator{slot: make(chan struct{}, 1), packed: func(dst []float32, matrix []byte, x []float32, kind uint32) error {
		if len(matrix) > 4*maxGPUFloats || len(matrix) != len(dst)*len(x)/256*144 || kind != ggQ4K {
			t.Fatal("unexpected dispatch")
		}
		calls++
		dst[0] = float32(matrix[0])
		return nil
	}}
	x := make([]float32, 2048)
	stride := len(x) / 256 * 144
	rows := 4*maxGPUFloats/stride + 1
	m := make([]byte, stride*rows)
	m[len(m)-stride] = 42
	dst := make([]float32, rows)
	if err := d.projectPacked(ctx, dst, m, x, ggQ4K); err != nil || dst[rows-1] != 42 || calls != 2 {
		t.Fatal(err, calls)
	}
	for _, tc := range []struct {
		w    []byte
		x    []float32
		kind uint32
	}{{m[1:], x, ggQ4K}, {m, x[1:], ggQ4K}, {m, x, 999}, {nil, nil, ggQ4K}} {
		if d.projectPacked(ctx, dst, tc.w, tc.x, tc.kind) == nil {
			t.Fatal("invalid packed projection accepted")
		}
	}
	ctx, cancel := context.WithCancel(ctx)
	cancel()
	if !errors.Is(d.projectPacked(ctx, dst, m, x, ggQ4K), context.Canceled) || calls != 2 {
		t.Fatal("dispatch after cancellation")
	}
}

func TestGPUPackedHardware(t *testing.T) {
	if os.Getenv("BOLT_MESH_TEST_GPU") != "1" {
		t.Skip("set BOLT_MESH_TEST_GPU=1 on a GPU host")
	}
	d, err := detectGPU()
	if err != nil {
		t.Fatal(err)
	}
	if d.packed == nil {
		t.Skip("backend uses host unpacking")
	}
	rng := rand.New(rand.NewSource(91))
	const width, rows = 1024, 49
	x := make([]float32, width)
	for i := range x {
		x[i] = float32(i%5 - 2)
	}
	for _, kind := range []uint32{ggF32, ggF16, ggBF16, ggQ4_0, ggQ4_1, ggQ5_0, ggQ5_1, ggQ8_0, ggQ4K, ggQ5K, ggQ6K} {
		n, b := ggmlBlock(kind)
		m := make([]byte, rows*width/n*b)
		_, _ = rng.Read(m)
		for i := 0; i < len(m); i += b {
			switch kind {
			case ggF32:
				binary.LittleEndian.PutUint32(m[i:], math.Float32bits(float32(i%13-6)))
			case ggF16, ggBF16:
				binary.LittleEndian.PutUint16(m[i:], uint16(0x3800+rng.Intn(32)))
			case ggQ6K:
				binary.LittleEndian.PutUint16(m[i+208:], 0x3000)
			default:
				binary.LittleEndian.PutUint16(m[i:], 0x3000)
				if kind == ggQ4_1 || kind == ggQ5_1 || kind == ggQ4K || kind == ggQ5K {
					binary.LittleEndian.PutUint16(m[i+2:], 0xb800)
				}
			}
		}
		out := make([]float32, rows)
		if err := d.projectPacked(context.Background(), out, m, x, kind); err != nil {
			t.Fatal(err)
		}
		w := make([]float32, width*rows)
		unpack(kind, m, w)
		for i, v := range out {
			want := dot(x, w[i*width:(i+1)*width])
			if math.Abs(float64(want-v)) > 1e-4 {
				t.Errorf("kind %d row %d got %g want %g", kind, i, v, want)
				break
			}
		}
	}
}

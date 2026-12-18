package model

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"math"
	"os"
	"runtime"
	"sync"
)

// GGML element encodings. K-quant superblocks each describe 256 weights.
// Reference formats: https://github.com/ggml-org/llama.cpp/tree/master/ggml/src
const (
	ggF32  = 0
	ggF16  = 1
	ggQ4_0 = 2
	ggQ4_1 = 3
	ggQ5_0 = 6
	ggQ5_1 = 7
	ggQ8_0 = 8
	ggQ4K  = 12
	ggQ5K  = 13
	ggQ6K  = 14
	ggBF16 = 30
)

func ggmlBlock(kind uint32) (count, bytes int) {
	switch kind {
	case ggF32:
		return 1, 4
	case ggF16, ggBF16:
		return 1, 2
	case ggQ4_0:
		return 32, 18
	case ggQ4_1:
		return 32, 20
	case ggQ5_0:
		return 32, 22
	case ggQ5_1:
		return 32, 24
	case ggQ8_0:
		return 32, 34
	case ggQ4K:
		return 256, 144
	case ggQ5K:
		return 256, 176
	case ggQ6K:
		return 256, 210
	default:
		return 0, 0
	}
}

// Decode binary16 exactly, including signed zeros and subnormals. Scales
// are reused often enough to amortize a single 256 KiB read-only table.
var halfValues = func() (v [1 << 16]float32) {
	for i := range v {
		exp, frac := (i>>10)&31, i&1023
		switch exp {
		case 0:
			v[i] = float32(frac) * (1.0 / (1 << 24))
		case 31:
			v[i] = math.Float32frombits(0x7f800000 | uint32(frac)<<13)
		default:
			v[i] = math.Float32frombits(uint32((exp+112)<<23 | frac<<13))
		}
		if i&0x8000 != 0 {
			v[i] = -v[i]
		}
	}
	return
}()

func f16(b []byte) float32 { return halfValues[binary.LittleEndian.Uint16(b)] }

// matrix keeps packed GGUF weights in their original representation. Legacy
// FP32 checkpoints continue to use their existing contiguous float slices.
type matrix struct {
	weights []float32
	kind    uint32
	data    []byte
}

func (m *matrix) validate(ctx context.Context) error {
	_, step := ggmlBlock(m.kind)
	for i := 0; i < len(m.data); i += step {
		if i&0xffff == 0 && ctx.Err() != nil {
			return ctx.Err()
		}
		b := m.data[i:]
		var ok bool
		switch m.kind {
		case ggF32:
			ok = finite(math.Float32frombits(binary.LittleEndian.Uint32(b)))
		case ggBF16:
			ok = binary.LittleEndian.Uint16(b)&0x7f80 != 0x7f80
		case ggQ4_1, ggQ5_1, ggQ4K, ggQ5K:
			ok = finite(f16(b)) && finite(f16(b[2:]))
		case ggQ6K:
			ok = finite(f16(b[208:]))
		default:
			ok = finite(f16(b))
		}
		if !ok {
			return errors.New("nonfinite GGUF weight or block scale")
		}
	}
	return nil
}

// The low six bits of the first eight bytes hold scale/min pairs 0..3.
// Their upper two bits complete the nibbles of pairs 4..7.
func kScale(b []byte, group int) (float32, float32) {
	if group < 4 {
		return float32(b[group] & 63), float32(b[4+group] & 63)
	}
	pair := b[4+group]
	return float32(pair&15 | (b[group-4]>>6)<<4), float32(pair>>4 | (b[group]>>6)<<4)
}

// unpack decodes a whole number of blocks, always starting on a row
// boundary. The directory and shape checks guarantee complete rows.
func unpack(kind uint32, src []byte, dst []float32) {
	switch kind {
	case ggF32:
		for i := range dst {
			dst[i] = math.Float32frombits(binary.LittleEndian.Uint32(src[4*i:]))
		}
	case ggF16:
		for i := range dst {
			dst[i] = f16(src[2*i:])
		}
	case ggBF16:
		for i := range dst {
			dst[i] = math.Float32frombits(uint32(binary.LittleEndian.Uint16(src[2*i:])) << 16)
		}
	case ggQ8_0:
		for len(src) > 0 {
			d := f16(src)
			for i, v := range src[2:34] {
				dst[i] = d * float32(int8(v))
			}
			src, dst = src[34:], dst[32:]
		}
	case ggQ4_0, ggQ4_1, ggQ5_0, ggQ5_1:
		five := kind == ggQ5_0 || kind == ggQ5_1
		affine := kind == ggQ4_1 || kind == ggQ5_1
		for len(src) > 0 {
			d := f16(src)
			src = src[2:]
			centered := 8
			if five {
				centered = 16
			}
			var shift float32
			if affine {
				shift = f16(src)
				src = src[2:]
				centered = 0
			}
			var high uint32
			if five {
				high = binary.LittleEndian.Uint32(src)
				src = src[4:]
			}
			for i, v := range src[:16] {
				lo, hi := int(v&15), int(v>>4)
				if five {
					lo += int((high>>i)&1) * 16
					hi += int((high>>(16+i))&1) * 16
				}
				dst[i] = d*float32(lo-centered) + shift
				dst[16+i] = d*float32(hi-centered) + shift
			}
			src, dst = src[16:], dst[32:]
		}
	case ggQ4K, ggQ5K:
		for len(src) > 0 {
			scale, minimum := f16(src), f16(src[2:])
			codes := src[4:16]
			src = src[16:]
			var high []byte
			if kind == ggQ5K {
				high = src[:32]
				src = src[32:]
			}
			for g := 0; g < 8; g++ {
				a, b := kScale(codes, g)
				a *= scale
				b *= minimum
				shift := uint(4 * (g % 2))
				for j, v := range src[32*(g/2) : 32*(g/2+1)] {
					q := (v >> shift) & 15
					if high != nil {
						q |= ((high[j] >> g) & 1) << 4
					}
					dst[g*32+j] = a*float32(q) - b
				}
			}
			src, dst = src[128:], dst[256:]
		}
	case ggQ6K:
		for len(src) > 0 {
			d := f16(src[208:])
			for g := 0; g < 8; g++ {
				a := d * float32(int8(src[192+2*g]))
				b := d * float32(int8(src[193+2*g]))
				low := src[64*(g/4)+32*(g%2):]
				high := src[128+32*(g/4):]
				loShift, hiShift := uint(4*((g/2)%2)), uint(2*(g%4))
				for j := 0; j < 32; j++ {
					q := (low[j]>>loShift)&15 | ((high[j]>>hiShift)&3)<<4
					if j == 16 {
						a = b
					}
					dst[g*32+j] = a * float32(int(q)-32)
				}
			}
			src, dst = src[210:], dst[256:]
		}
	}
}

func (m *matrix) rows(dst []float32, first, width int) {
	count, size := ggmlBlock(m.kind)
	offset := first * (width / count) * size
	unpack(m.kind, m.data[offset:offset+len(dst)/count*size], dst)
}

func (s *Stage) matvec(ctx context.Context, dst []float32, m *matrix, x []float32) error {
	if m.data == nil {
		return project(ctx, dst, m.weights, x)
	}
	if d := activeGPU.Load(); d != nil && d.packed != nil {
		return d.projectPacked(ctx, dst, m.data, x, m.kind)
	}
	// Scratch is reused by every projection in this stage. Worker CPU slots
	// set GOMAXPROCS. Split large CPU projections into disjoint row ranges
	// without allocating another unpacked tile or racing output reductions.
	threads := 1
	if activeGPU.Load() == nil {
		threads = min(8, runtime.GOMAXPROCS(0), max(1, len(dst)*len(x)/(128<<10)))
	}
	run := func(k int) error {
		tile := s.tile[k*len(s.tile)/threads : (k+1)*len(s.tile)/threads]
		rows := len(tile) / len(x)
		end := (k + 1) * len(dst) / threads
		for i := k * len(dst) / threads; i < end; i += rows {
			if err := ctx.Err(); err != nil {
				return err
			}
			n := min(rows, end-i)
			values := tile[:n*len(x)]
			m.rows(values, i, len(x))
			if err := project(ctx, dst[i:i+n], values, x); err != nil {
				return err
			}
		}
		return nil
	}
	if threads == 1 {
		return run(0)
	}
	var wg sync.WaitGroup
	var errs [8]error
	for k := 1; k < threads; k++ {
		wg.Add(1)
		go func() { defer wg.Done(); errs[k] = run(k) }()
	}
	errs[0] = run(0)
	wg.Wait()
	return errors.Join(errs[:threads]...)
}

func (g *ggufFile) loadWeights(ctx context.Context, f *os.File, s *Stage) error {
	var err error
	load := func(name string) matrix {
		t, exists := g.tensors[name]
		if err != nil || !exists {
			return matrix{}
		}
		if err = ctx.Err(); err != nil {
			return matrix{}
		}
		m := matrix{kind: t.kind, data: make([]byte, t.size)}
		for i := 0; i < len(m.data); {
			if err = ctx.Err(); err != nil {
				return matrix{}
			}
			n := min(len(m.data)-i, 1<<20)
			if _, err = f.ReadAt(m.data[i:i+n], t.at+int64(i)); err != nil {
				return matrix{}
			}
			i += n
		}
		err = m.validate(ctx)
		return m
	}
	vector := func(name string) []float32 {
		m := load(name)
		if err != nil || m.data == nil {
			return nil
		}
		dst := make([]float32, len(m.data)/4)
		unpack(m.kind, m.data, dst)
		return dst
	}
	c := s.config
	s.tile = make([]float32, maxGPUFloats)
	if s.start == 0 || (s.end == c.Layers && c.gguf.output == 0) {
		s.input = load("token_embd.weight")
	}
	if s.end == c.Layers {
		s.classifier = s.input
		if c.gguf.output != 0 {
			s.classifier = load("output.weight")
		}
		s.finalNorm = vector("output_norm.weight")
	}
	s.freqFactors = vector("rope_freqs.weight")
	for _, v := range s.freqFactors {
		if v <= 0 {
			return errors.New("invalid GGUF rotary frequency factor")
		}
	}
	for i := range s.layers {
		l := &s.layers[i]
		p := fmt.Sprintf("blk.%d.", s.start+i)
		l.attNorm = vector(p + "attn_norm.weight")
		l.ffnNorm = vector(p + "ffn_norm.weight")
		l.q, l.k, l.v = load(p+"attn_q.weight"), load(p+"attn_k.weight"), load(p+"attn_v.weight")
		l.qBias, l.kBias, l.vBias = vector(p+"attn_q.bias"), vector(p+"attn_k.bias"), vector(p+"attn_v.bias")
		l.o = load(p + "attn_output.weight")
		l.gate, l.down, l.up = load(p+"ffn_gate.weight"), load(p+"ffn_down.weight"), load(p+"ffn_up.weight")
		if err != nil {
			return err
		}
	}
	return err
}

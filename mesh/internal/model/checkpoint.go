// Package model runs a bounded Llama transformer with optional GPU projections. It accepts GGUF v3
// and little-endian, tied-classifier, legacy FP32 llama2.c checkpoints.
package model

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"math"
	"os"
)

const (
	MaxContext               = 2048
	MaxNewTokens             = 512
	MaxPromptBytes           = 8192
	MaxCheckpointBytes int64 = 64 << 30
	maxLegacyBytes     int64 = 16 << 30
	headerBytes              = 7 * 4
	chunkBytes               = 32 << 10
	maxVocab                 = 262144
)

type Config struct {
	gguf    ggufLayout
	Dim     int `json:"dim"`
	Hidden  int `json:"hidden"`
	Layers  int `json:"layers"`
	Heads   int `json:"heads"`
	KVHeads int `json:"kv_heads"`
	Vocab   int `json:"vocab"`
	SeqLen  int `json:"seq_len"`
}

// Strict bounds on all factors also keep every product below int64 overflow.
func (c Config) valid() bool {
	return c.Dim >= 2 && c.Dim <= 8192 && c.Hidden > 0 && c.Hidden <= 32768 &&
		c.Layers > 0 && c.Layers <= 128 && c.Heads > 0 && c.Heads <= 256 &&
		c.KVHeads > 0 && c.KVHeads <= c.Heads && c.Heads%c.KVHeads == 0 &&
		c.Dim%(2*c.Heads) == 0 && c.Vocab >= 3 && c.Vocab <= maxVocab &&
		c.SeqLen >= 2 && c.SeqLen <= 131072
}

func (c Config) kvWidth() int { return c.Dim / c.Heads * c.KVHeads }

// The nine groups are stored matrix-major, then by layer. Each count
// describes just one layer in that group.
func (c Config) groups() [9]int {
	d, h, k := c.Dim, c.Hidden, c.kvWidth()
	return [9]int{d, d * d, k * d, k * d, d * d, d, h * d, d * h, h * d}
}
func (c Config) perLayer() int64 {
	var n int64
	for _, m := range c.groups() {
		n += int64(m)
	}
	return n
}
func (c Config) fileBytes() int64 {
	// The checkpoint includes two legacy rotary tables. Step calculates
	// the angles directly instead of trusting those unused tables.
	n := int64(c.Vocab)*int64(c.Dim) + int64(c.Layers)*c.perLayer() + int64(c.Dim) + int64(c.SeqLen)*int64(c.Dim/c.Heads)
	return headerBytes + 4*n
}

// MemoryBytes is an admission estimate for a single stage, including its
// working vectors and KV history. Tokenization and transport are separate.
func (c Config) MemoryBytes(start, end, contextTokens int) (int64, error) {
	if end == 0 {
		end = c.Layers
	}
	if !c.valid() || (!c.IsGGUF() && c.fileBytes() > maxLegacyBytes) || start < 0 || start >= end || end > c.Layers || contextTokens < 1 || contextTokens > min(MaxContext, c.SeqLen) {
		return 0, errors.New("invalid model dimensions, layer range or context length")
	}
	if c.IsGGUF() {
		// Count actual packed bytes per layer. The two ends only duplicate
		// embeddings if the model shares the classifier and the stages differ.
		n := int64(4*maxGPUFloats + (256 << 10))
		n += 4 * int64(10*c.Dim+2*c.Hidden+contextTokens+c.Vocab)
		n += 8 * int64(end-start) * int64(contextTokens) * int64(c.kvWidth())
		for _, weightBytes := range c.gguf.layers[start:end] {
			n += weightBytes
		}
		if start == 0 || end == c.Layers && c.gguf.output == 0 {
			n += c.gguf.embedding
		}
		if end == c.Layers {
			n += c.gguf.output
		}
		return n, nil
	}
	n := int64(end-start) * (c.perLayer() + 2*int64(contextTokens)*int64(c.kvWidth()))
	if start == 0 || end == c.Layers {
		n += int64(c.Dim) * int64(c.Vocab)
	}
	// Final norm, residuals, normalized states, query, FFN, scores,
	// rotary factors, output copy, and logits.
	n += int64(8*c.Dim + 2*c.Hidden + contextTokens + c.Vocab)
	return 4*n + (128 << 10), nil
}

func openRegular(path string, limit int64) (*os.File, int64, error) {
	info, err := os.Lstat(path)
	if err != nil {
		return nil, 0, err
	}
	if !info.Mode().IsRegular() || info.Size() <= 0 || info.Size() > limit {
		return nil, 0, errors.New("model input must be a size-bounded regular file")
	}
	f, err := os.Open(path)
	if err != nil {
		return nil, 0, err
	}
	actual, err := f.Stat()
	if err != nil || !os.SameFile(info, actual) || actual.Size() != info.Size() {
		f.Close()
		return nil, 0, errors.New("model input changed while opening")
	}
	return f, info.Size(), nil
}

func readConfig(f io.Reader, size int64) (Config, error) {
	var h [7]int32
	if err := binary.Read(f, binary.LittleEndian, &h); err != nil {
		return Config{}, fmt.Errorf("model header: %w", err)
	}
	c := Config{Dim: int(h[0]), Hidden: int(h[1]), Layers: int(h[2]), Heads: int(h[3]), KVHeads: int(h[4]), Vocab: int(h[5]), SeqLen: int(h[6])}
	if !c.valid() || size > maxLegacyBytes || c.fileBytes() != size {
		return Config{}, errors.New("invalid or unsupported legacy FP32 model header or size")
	}
	return c, nil
}

// Inspect checks structure and exact file length without allocating weights.
func Inspect(path string) (Config, error) {
	f, size, err := openRegular(path, MaxCheckpointBytes)
	if err != nil {
		return Config{}, err
	}
	defer f.Close()
	if isGGUF(f) {
		g, err := readGGUF(f, size, false)
		if err != nil {
			return Config{}, err
		}
		return g.config, nil
	}
	return readConfig(f, size)
}

func finite(x float32) bool { return math.Float32bits(x)&0x7f800000 != 0x7f800000 }

type layer struct {
	attNorm, ffnNorm, qBias, kBias, vBias []float32
	q, k, v, o, gate, down, up            matrix
	keys, values                          []float32
}

// Stage owns a single sequence's layer weights, KV history and scratch
// vectors. Use it sequentially and discard it when the request ends.
type Stage struct {
	config                                                              Config
	start, end, limit, position                                         int
	embedding, finalNorm, tile, freqFactors                             []float32
	input, classifier                                                   matrix
	layers                                                              []layer
	x, norm, query, mixed, delta, left, right, scores, rotation, logits []float32
}

func (s *Stage) Config() Config { return s.config }

// Load reads just the selected half-open layer range. Zero end means
// through the last layer. First and last stages need the tied embedding.
func Load(ctx context.Context, path string, start, end, contextTokens int, budgetBytes int64) (*Stage, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	f, size, err := openRegular(path, MaxCheckpointBytes)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	var g *ggufFile
	var c Config
	if isGGUF(f) {
		g, err = readGGUF(f, size, false)
		if err == nil {
			c = g.config
		}
	} else {
		c, err = readConfig(f, size)
	}
	if err != nil {
		return nil, err
	}
	if end == 0 {
		end = c.Layers
	}
	need, err := c.MemoryBytes(start, end, contextTokens)
	if err != nil {
		return nil, err
	}
	if budgetBytes < need {
		return nil, fmt.Errorf("stage requires %d bytes, budget %d", need, budgetBytes)
	}
	s := &Stage{config: c, start: start, end: end, limit: contextTokens, layers: make([]layer, end-start)}
	if g != nil {
		err = g.loadWeights(ctx, f, s)
	} else {
		err = s.loadLegacy(ctx, f)
	}
	if err != nil {
		return nil, err
	}
	if end == c.Layers {
		s.logits = make([]float32, c.Vocab)
	}
	for j := range s.layers {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		s.layers[j].keys = make([]float32, c.kvWidth()*contextTokens)
		s.layers[j].values = make([]float32, c.kvWidth()*contextTokens)
	}
	s.x = make([]float32, c.Dim)
	s.norm = make([]float32, c.Dim)
	s.query = make([]float32, c.Dim)
	s.mixed = make([]float32, c.Dim)
	s.delta = make([]float32, c.Dim)
	s.left = make([]float32, c.Hidden)
	s.right = make([]float32, c.Hidden)
	s.scores = make([]float32, contextTokens)
	s.rotation = make([]float32, c.Dim/c.Heads)
	return s, nil
}

func (s *Stage) loadLegacy(ctx context.Context, f *os.File) error {
	var err error
	start, end, c := s.start, s.end, s.config
	buf := make([]byte, chunkBytes)
	read := func(at int64, n int) ([]float32, error) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		out := make([]float32, n)
		for i := 0; i < n; {
			if err := ctx.Err(); err != nil {
				return nil, err
			}
			m := min(len(buf)/4, n-i)
			if _, err := f.ReadAt(buf[:4*m], at+4*int64(i)); err != nil {
				return nil, err
			}
			for j := 0; j < m; j++ {
				val := math.Float32frombits(binary.LittleEndian.Uint32(buf[4*j:]))
				if !finite(val) {
					return nil, errors.New("model contains a nonfinite weight")
				}
				out[i+j] = val
			}
			i += m
		}
		return out, nil
	}
	offset := int64(headerBytes)
	if start == 0 || end == c.Layers {
		s.embedding, err = read(offset, c.Vocab*c.Dim)
		if err != nil {
			return err
		}
	}
	offset += 4 * int64(c.Dim) * int64(c.Vocab)
	for group, n := range c.groups() {
		for j := range s.layers {
			l := &s.layers[j]
			dst := [...]*[]float32{&l.attNorm, &l.q.weights, &l.k.weights, &l.v.weights, &l.o.weights, &l.ffnNorm, &l.gate.weights, &l.down.weights, &l.up.weights}
			*dst[group], err = read(offset+4*int64(j+start)*int64(n), n)
			if err != nil {
				return err
			}
		}
		offset += 4 * int64(n) * int64(c.Layers)
	}
	if end == c.Layers {
		s.finalNorm, err = read(offset, c.Dim)
		if err != nil {
			return err
		}
		s.classifier.weights = s.embedding
	}
	return nil
}

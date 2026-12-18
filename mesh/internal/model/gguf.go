// GGUF v3 layout: https://github.com/ggml-org/ggml/blob/master/docs/gguf.md
// Only dense, text-only decoder graphs understood by this implementation are
// admitted. Metadata, tensor names and dimensions are inputs, never code.
package model

import (
	"bufio"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"math"
	"os"
	"sort"
	"strings"
	"unicode/utf8"
)

const (
	maxHeader      = 32 << 20
	maxTensorCount = 2048
	maxMetadata    = 4096
)

// GGUFTokenizer holds inert vocabulary metadata. Missing IDs are MaxUint32.
type GGUFTokenizer struct {
	Arch, Model, Pre, ChatTemplate string
	Tokens, Merges                 []string
	Scores                         []float32
	Types                          []int32
	BOS, EOS, Unknown              uint32
	AddBOS, AddEOS, AddSpacePrefix bool
}

// ggufLayout stays comparable so admission and loading independently obtain
// and compare the same layer sizes. It never holds a file handle or weights.
type ggufLayout struct {
	layers               [128]int64
	embedding, output    int64
	epsilon, base, scale float32
	neox                 bool
}

func (c Config) IsGGUF() bool { return c.gguf.embedding != 0 }

type tensorInfo struct {
	cols, rows int
	kind       uint32
	at, size   int64
}

type ggufFile struct {
	config    Config
	tensors   map[string]tensorInfo
	tokenizer GGUFTokenizer
}

// Header methods latch the first error. They never read more than maxHeader
// bytes even when presented with a multi-gigabyte sparse file.
type ggufReader struct {
	r   *bufio.Reader
	pos int64
	err error
	tmp [8]byte
}

func (r *ggufReader) read(p []byte) {
	if r.err != nil {
		return
	}
	var n int
	n, r.err = io.ReadFull(r.r, p)
	r.pos += int64(n)
}
func (r *ggufReader) skip(n int) {
	if r.err != nil {
		return
	}
	var count int
	count, r.err = r.r.Discard(n)
	r.pos += int64(count)
}
func (r *ggufReader) u32() uint32 {
	r.read(r.tmp[:4])
	return binary.LittleEndian.Uint32(r.tmp[:4])
}
func (r *ggufReader) u64() uint64 {
	r.read(r.tmp[:])
	return binary.LittleEndian.Uint64(r.tmp[:])
}
func (r *ggufReader) count(limit int) int {
	n := r.u64()
	if r.err != nil {
		return 0
	}
	if n > uint64(limit) {
		r.err = errors.New("GGUF count exceeds limit")
		return 0
	}
	return int(n)
}
func (r *ggufReader) str(limit int) string {
	n := r.count(limit)
	if b, err := r.r.Peek(n); r.err == nil && err == nil {
		s := string(b)
		r.skip(n)
		return s
	}
	b := make([]byte, n)
	r.read(b)
	return string(b)
}

const (
	ggUint32  = 4
	ggInt32   = 5
	ggFloat32 = 6
	ggBool    = 7
	ggString  = 8
	ggArray   = 9
)

func (r *ggufReader) array(key string, t *GGUFTokenizer) int {
	kind, n := r.u32(), r.count(2*maxVocab)
	if r.err != nil {
		return 0
	}
	if (key == "tokenizer.ggml.tokens" || key == "tokenizer.ggml.merges") && kind != ggString ||
		key == "tokenizer.ggml.scores" && kind != ggFloat32 ||
		key == "tokenizer.ggml.token_type" && kind != ggInt32 {
		r.err = errors.New("invalid GGUF tokenizer array type")
		return 0
	}
	if t != nil {
		switch key {
		case "tokenizer.ggml.tokens", "tokenizer.ggml.merges":
			v := make([]string, n)
			for i := range v {
				v[i] = r.str(1 << 16)
				if r.err != nil {
					return 0
				}
			}
			if key == "tokenizer.ggml.tokens" {
				t.Tokens = v
			} else {
				t.Merges = v
			}
			return n
		case "tokenizer.ggml.scores":
			t.Scores = make([]float32, n)
			for i := range t.Scores {
				t.Scores[i] = math.Float32frombits(r.u32())
				if !finite(t.Scores[i]) {
					r.err = errors.New("invalid GGUF tokenizer score")
				}
				if r.err != nil {
					return 0
				}
			}
			return n
		case "tokenizer.ggml.token_type":
			t.Types = make([]int32, n)
			for i := range t.Types {
				t.Types[i] = int32(r.u32())
				if r.err != nil {
					return 0
				}
			}
			return n
		}
	}
	if kind == ggString {
		for i := 0; i < n && r.err == nil; i++ {
			r.skip(r.count(1 << 20))
		}
	} else {
		// Nested arrays are not part of the supported model subset.
		sizes := [...]int{1, 1, 2, 2, 4, 4, 4, 1, 0, 0, 8, 8, 8}
		if kind >= uint32(len(sizes)) || sizes[kind] == 0 {
			r.err = errors.New("unsupported GGUF array type")
			return 0
		}
		r.skip(n * sizes[kind])
	}
	return n
}

type ggufMetadata map[string]any
type arrayCount int

func (r *ggufReader) metadata(n int, t *GGUFTokenizer) ggufMetadata {
	m := make(ggufMetadata, n)
	for i := 0; i < n && r.err == nil; i++ {
		key := r.str(256)
		if _, exists := m[key]; exists || key == "" || !utf8.ValidString(key) || strings.ContainsRune(key, 0) {
			r.err = errors.New("invalid or repeated GGUF key")
			break
		}
		switch r.u32() {
		case 0, 1, ggBool:
			r.read(r.tmp[:1])
			if r.tmp[0] > 1 && strings.HasPrefix(key, "tokenizer.") {
				r.err = errors.New("invalid tokenizer flag")
			}
			m[key] = r.tmp[0] != 0
		case 2, 3:
			r.read(r.tmp[:2])
			m[key] = uint32(binary.LittleEndian.Uint16(r.tmp[:2]))
		case ggUint32, ggInt32:
			m[key] = r.u32()
		case ggFloat32:
			m[key] = math.Float32frombits(r.u32())
		case ggString:
			m[key] = r.str(1 << 20)
		case ggArray:
			m[key] = arrayCount(r.array(key, t))
		case 10, 11, 12:
			r.skip(8)
			m[key] = nil
		default:
			r.err = errors.New("unknown GGUF metadata type")
		}
	}
	return m
}

func (m ggufMetadata) uint(key string, fallback uint32) uint32 {
	if _, ok := m[key]; !ok {
		return fallback
	}
	value, _ := m[key].(uint32)
	return value
}
func (m ggufMetadata) number(key string, fallback float32) float32 {
	if _, ok := m[key]; !ok {
		return fallback
	}
	value, _ := m[key].(float32)
	return value
}
func (m ggufMetadata) flag(key string, fallback bool) bool {
	if _, ok := m[key]; !ok {
		return fallback
	}
	value, _ := m[key].(bool)
	return value
}
func (m ggufMetadata) str(key string) string { v, _ := m[key].(string); return v }

func (m ggufMetadata) dimensions() (Config, error) {
	a := m.str("general.architecture")
	if a != "llama" && a != "qwen2" {
		return Config{}, errors.New("GGUF requires a dense llama or qwen2 model")
	}
	if m.uint("split.count", 1) != 1 || (m.str("general.type") != "" && m.str("general.type") != "model") {
		return Config{}, errors.New("GGUF requires one complete model file")
	}
	p := a + "."
	nt, _ := m["tokenizer.ggml.tokens"].(arrayCount)
	c := Config{Dim: int(m.uint(p+"embedding_length", 0)), Hidden: int(m.uint(p+"feed_forward_length", 0)), Layers: int(m.uint(p+"block_count", 0)), Heads: int(m.uint(p+"attention.head_count", 0)), Vocab: int(nt), SeqLen: int(m.uint(p+"context_length", 0))}
	c.KVHeads = int(m.uint(p+"attention.head_count_kv", uint32(c.Heads)))
	if !c.valid() {
		return Config{}, errors.New("invalid GGUF model dimensions")
	}
	width := uint32(c.Dim / c.Heads)
	if m.uint(p+"rope.dimension_count", width) != width || m.uint(p+"attention.key_length", width) != width || m.uint(p+"attention.value_length", width) != width || m.uint(p+"expert_count", 0) != 0 || m.uint(p+"vocab_size", uint32(nt)) != uint32(nt) || m.flag(p+"attention.use_kq_norm", false) {
		return Config{}, errors.New("unsupported GGUF attention or feed-forward layout")
	}
	if w := m.uint(p+"attention.sliding_window", 0); w != 0 && int(w) < min(MaxContext, c.SeqLen) {
		return Config{}, errors.New("unsupported short sliding attention window")
	}
	l := &c.gguf
	l.neox = a == "qwen2"
	l.base = m.number(p+"rope.freq_base", 10000)
	l.epsilon = m.number(p+"attention.layer_norm_rms_epsilon", 0)
	l.scale = 1
	switch m.str(p + "rope.scaling.type") {
	case "", "none":
	case "linear":
		l.scale = m.number(p+"rope.scaling.factor", 0)
	default:
		return Config{}, errors.New("unsupported GGUF rotary scaling")
	}
	if !(l.base >= 1 && l.base <= 1e10 && l.epsilon > 0 && l.epsilon <= 1 && l.scale >= 1 && l.scale <= 1e6) {
		return Config{}, errors.New("invalid GGUF normalization or rotary metadata")
	}
	return c, nil
}

func (m ggufMetadata) finishTokenizer(t *GGUFTokenizer, c Config) error {
	const p = "tokenizer.ggml."
	t.Arch, t.Model, t.Pre, t.ChatTemplate = m.str("general.architecture"), m.str(p+"model"), m.str(p+"pre"), m.str("tokenizer.chat_template")
	t.BOS, t.EOS, t.Unknown = m.uint(p+"bos_token_id", math.MaxUint32), m.uint(p+"eos_token_id", math.MaxUint32), m.uint(p+"unknown_token_id", math.MaxUint32)
	t.AddBOS = m.flag(p+"add_bos_token", t.Model == "llama")
	t.AddEOS = m.flag(p+"add_eos_token", false)
	t.AddSpacePrefix = m.flag(p+"add_space_prefix", t.Model == "llama")
	if len(t.Tokens) != c.Vocab || (t.Scores != nil && len(t.Scores) != c.Vocab) || (t.Types != nil && len(t.Types) != c.Vocab) {
		return errors.New("inconsistent GGUF tokenizer dimensions")
	}
	for _, id := range []uint32{t.BOS, t.EOS, t.Unknown} {
		if id != math.MaxUint32 && id >= uint32(c.Vocab) {
			return errors.New("GGUF special token out of bounds")
		}
	}
	return nil
}

func isGGUF(f *os.File) bool {
	var magic [4]byte
	_, err := f.ReadAt(magic[:], 0)
	return err == nil && string(magic[:]) == "GGUF"
}

// ReadGGUFTokenizer validates the entire tensor directory without materializing
// any weights and returns the vocabulary embedded in the same checkpoint.
func ReadGGUFTokenizer(path string) (GGUFTokenizer, error) {
	f, size, err := openRegular(path, MaxCheckpointBytes)
	if err != nil {
		return GGUFTokenizer{}, err
	}
	defer f.Close()
	g, err := readGGUF(f, size, true)
	if err != nil {
		return GGUFTokenizer{}, err
	}
	return g.tokenizer, nil
}

func readGGUF(f *os.File, size int64, tokenizer bool) (*ggufFile, error) {
	r := ggufReader{r: bufio.NewReaderSize(io.NewSectionReader(f, 0, min(size, maxHeader)), 64<<10)}
	if r.u32() != 0x46554747 || r.u32() != 3 {
		return nil, errors.New("expected a little-endian GGUF v3 model")
	}
	n, k := r.count(maxTensorCount), r.count(maxMetadata)
	if n == 0 || k == 0 {
		return nil, errors.New("invalid GGUF header counts")
	}
	g := &ggufFile{tensors: make(map[string]tensorInfo, n)}
	var tok *GGUFTokenizer
	if tokenizer {
		tok = &g.tokenizer
	}
	m := r.metadata(k, tok)
	if r.err != nil {
		return nil, fmt.Errorf("GGUF metadata: %w", r.err)
	}
	c, err := m.dimensions()
	if err != nil {
		return nil, err
	}
	if tok != nil {
		if err := m.finishTokenizer(tok, c); err != nil {
			return nil, err
		}
	}
	align := int64(m.uint("general.alignment", 32))
	if align < 8 || align > 4096 || align&(align-1) != 0 {
		return nil, errors.New("invalid GGUF tensor alignment")
	}
	names := make([]string, 0, n)
	for i := 0; i < n; i++ {
		name := r.str(128)
		if _, exists := g.tensors[name]; exists || name == "" {
			return nil, errors.New("invalid or repeated GGUF tensor")
		}
		dims := r.u32()
		if dims < 1 || dims > 2 {
			return nil, errors.New("unsupported GGUF tensor rank")
		}
		cols, rows := r.count(32768), 0
		if dims == 2 {
			rows = r.count(maxVocab)
		}
		kind, offset := r.u32(), int64(r.u64())
		if r.err != nil {
			return nil, r.err
		}
		block, bytes := ggmlBlock(kind)
		if cols == 0 || dims == 2 && rows == 0 || block == 0 || cols%block != 0 || offset < 0 || offset > size || offset%align != 0 {
			return nil, fmt.Errorf("invalid tensor %q or unsupported GGML type %d", name, kind)
		}
		length := int64(cols/block) * int64(max(rows, 1)) * int64(bytes)
		g.tensors[name] = tensorInfo{cols, rows, kind, offset, length}
		names = append(names, name)
	}
	// Offsets are relative to the padded end of the directory. Sorting makes
	// overlaps detectable even if a producer emits tensor info out of order.
	data := (r.pos + align - 1) & -align
	sort.Slice(names, func(i, j int) bool { return g.tensors[names[i]].at < g.tensors[names[j]].at })
	end := data
	for _, name := range names {
		d := g.tensors[name]
		d.at += data
		if d.at < end || d.size > size-d.at {
			return nil, errors.New("overlapping or truncated GGUF tensor")
		}
		end = d.at + d.size
		g.tensors[name] = d
	}
	if size-end >= align {
		return nil, errors.New("unexpected trailing GGUF data")
	}
	g.config = c
	if err := g.checkTensors(); err != nil {
		return nil, err
	}
	return g, nil
}

func (g *ggufFile) checkTensors() error {
	c := &g.config
	d, h, k := c.Dim, c.Hidden, c.kvWidth()
	var err error
	seen := 0
	check := func(name string, cols, rows int, optional bool) int64 {
		if err != nil {
			return 0
		}
		t, ok := g.tensors[name]
		if !ok && optional {
			return 0
		}
		if !ok || t.cols != cols || t.rows != rows || (rows == 0 && t.kind != ggF32) {
			err = fmt.Errorf("missing or incompatible GGUF tensor %s", name)
			return 0
		}
		seen++
		return t.size
	}
	c.gguf.embedding = check("token_embd.weight", d, c.Vocab, false)
	c.gguf.output = check("output.weight", d, c.Vocab, true)
	check("output_norm.weight", d, 0, false)
	check("rope_freqs.weight", d/c.Heads/2, 0, true)
	for i := 0; i < c.Layers; i++ {
		p := fmt.Sprintf("blk.%d.", i)
		var n int64
		for _, t := range []struct {
			name       string
			cols, rows int
		}{
			{"attn_norm", d, 0}, {"attn_q", d, d}, {"attn_k", d, k}, {"attn_v", d, k}, {"attn_output", d, d},
			{"ffn_norm", d, 0}, {"ffn_gate", d, h}, {"ffn_down", h, d}, {"ffn_up", d, h},
		} {
			n += check(p+t.name+".weight", t.cols, t.rows, false)
		}
		for _, t := range []struct {
			name string
			cols int
		}{{"attn_q", d}, {"attn_k", k}, {"attn_v", k}} {
			n += check(p+t.name+".bias", t.cols, 0, !c.gguf.neox)
		}
		c.gguf.layers[i] = n
	}
	if err != nil {
		return err
	}
	if seen != len(g.tensors) {
		return errors.New("unsupported extra GGUF tensors")
	}
	return nil
}

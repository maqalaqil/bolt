package model

import (
	"bytes"
	"context"
	"encoding/binary"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

// Repackage the bundled weights without modifying their values. This checks
// the compatibility of the two loaders without downloading a model in CI.
func storiesGGUF(t *testing.T) ([]byte, map[string]int) {
	t.Helper()
	path := filepath.Join("..", "builtin", "stories260K.bin")
	c, err := Inspect(path)
	if err != nil {
		t.Fatal(err)
	}
	legacy, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	tok, err := LoadTokenizer(filepath.Join("..", "builtin", "tok512.bin"), c.Vocab)
	if err != nil {
		t.Fatal(err)
	}
	var b bytes.Buffer
	put := func(v any) {
		if err := binary.Write(&b, binary.LittleEndian, v); err != nil {
			t.Fatal(err)
		}
	}
	str := func(s string) { put(uint64(len(s))); b.WriteString(s) }
	fields := map[string]int{}
	b.WriteString("GGUF")
	put(uint32(3))
	put(uint64(2 + 9*c.Layers))
	put(uint64(14))
	str("general.architecture")
	put(uint32(ggString))
	str("llama")
	for _, kv := range []struct {
		k string
		v int
	}{
		{"llama.embedding_length", c.Dim}, {"llama.feed_forward_length", c.Hidden},
		{"llama.block_count", c.Layers}, {"llama.context_length", c.SeqLen},
		{"llama.attention.head_count", c.Heads}, {"llama.attention.head_count_kv", c.KVHeads},
		{"tokenizer.ggml.bos_token_id", BOS}, {"tokenizer.ggml.eos_token_id", EOS},
	} {
		str(kv.k)
		put(uint32(ggUint32))
		fields[kv.k] = b.Len()
		put(uint32(kv.v))
	}
	str("llama.attention.layer_norm_rms_epsilon")
	put(uint32(ggFloat32))
	put(float32(1e-5))
	str("tokenizer.ggml.model")
	put(uint32(ggString))
	str("llama")
	array := func(key string, kind uint32) {
		str("tokenizer.ggml." + key)
		put(uint32(ggArray))
		put(kind)
		put(uint64(c.Vocab))
	}
	array("tokens", ggString)
	for _, word := range tok.words {
		str(strings.ReplaceAll(word, " ", "▁"))
	}
	array("scores", ggFloat32)
	put(tok.scores)
	array("token_type", ggInt32)
	for i := range tok.words {
		kind := int32(1)
		if _, ok := tok.raw[i]; ok {
			kind = 6
		}
		put(kind)
	}
	offset := 0
	tensor := func(name string, cols, rows int) {
		str(name)
		if rows == 0 {
			put(uint32(1))
		} else {
			put(uint32(2))
		}
		put(uint64(cols))
		if rows != 0 {
			put(uint64(rows))
		}
		fields[name] = b.Len()
		put(uint32(ggF32))
		put(uint64(offset))
		offset += 4 * cols * max(1, rows)
	}
	d, h, k := c.Dim, c.Hidden, c.kvWidth()
	tensor("token_embd.weight", d, c.Vocab)
	for _, v := range []struct {
		name       string
		cols, rows int
	}{
		{"attn_norm", d, 0}, {"attn_q", d, d}, {"attn_k", d, k}, {"attn_v", d, k}, {"attn_output", d, d},
		{"ffn_norm", d, 0}, {"ffn_gate", d, h}, {"ffn_down", h, d}, {"ffn_up", d, h},
	} {
		for i := 0; i < c.Layers; i++ {
			tensor(fmt.Sprintf("blk.%d.%s.weight", i, v.name), v.cols, v.rows)
		}
	}
	tensor("output_norm.weight", d, 0)
	for b.Len()%32 != 0 {
		b.WriteByte(0)
	}
	fields["data"] = b.Len()
	b.Write(legacy[headerBytes : headerBytes+offset])
	return b.Bytes(), fields
}

func TestGGUFThreeStages(t *testing.T) {
	data, _ := storiesGGUF(t)
	path := filepath.Join(t.TempDir(), "stories.gguf")
	if err := os.WriteFile(path, data, 0600); err != nil {
		t.Fatal(err)
	}
	c, err := Inspect(path)
	if err != nil || !c.IsGGUF() {
		t.Fatal("inspect", err)
	}
	tok, err := LoadTokenizer(path, c.Vocab)
	if err != nil {
		t.Fatal(err)
	}
	prompt, err := tok.Encode("Once upon a time")
	if err != nil || !slices.Equal(prompt, []int{1, 403, 407, 261, 378}) {
		t.Fatal(prompt, err)
	}
	ctx := context.Background()
	load := func(start, end int) *Stage {
		budget, err := c.MemoryBytes(start, end, 64)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := Load(ctx, path, start, end, 64, budget-1); err == nil {
			t.Fatal("insufficient budget accepted")
		}
		s, err := Load(ctx, path, start, end, 64, budget)
		if err != nil {
			t.Fatal(err)
		}
		return s
	}
	first, middle, last := load(0, 1), load(1, 3), load(3, 5)
	if len(middle.input.data) != 0 || len(middle.classifier.data) != 0 || len(middle.layers) != 2 {
		t.Fatal("unexpected middle-stage weights")
	}
	full, err := Load(ctx, filepath.Join("..", "builtin", "stories260K.bin"), 0, 0, 64, 2<<20)
	if err != nil {
		t.Fatal(err)
	}
	token := 0
	for pos := 0; pos < len(prompt)+31; pos++ {
		if pos < len(prompt) {
			token = prompt[pos]
		}
		_, want, err := full.Step(ctx, pos, token, nil)
		if err != nil {
			t.Fatal(err)
		}
		x, _, err := first.Prefill(ctx, pos, token, nil)
		if err != nil {
			t.Fatal(err)
		}
		x, _, err = middle.Prefill(ctx, pos, 0, x)
		if err != nil {
			t.Fatal(err)
		}
		step := last.Step
		if pos < len(prompt)-1 {
			step = last.Prefill
			want = -1
		}
		_, token, err = step(ctx, pos, 0, x)
		if err != nil || token != want {
			t.Fatalf("position %d got %d want %d, %v", pos, token, want, err)
		}
	}
}

func TestGGUFRejectCorruptInput(t *testing.T) {
	data, fields := storiesGGUF(t)
	path := filepath.Join(t.TempDir(), "bad.gguf")
	write := func(b []byte) {
		if err := os.WriteFile(path, b, 0600); err != nil {
			t.Fatal(err)
		}
	}
	for _, tc := range []struct {
		name   string
		offset int
		value  uint32
	}{
		{"version", 4, 2}, {"tensors", 8, math.MaxUint32}, {"metadata", 16, math.MaxUint32},
		{"metadata length", 28, math.MaxUint32}, {"zero heads", fields["llama.attention.head_count"], 0},
		{"shape", fields["token_embd.weight"] - 8, 3}, {"unknown type", fields["token_embd.weight"], 99},
		{"overlap", fields["blk.0.attn_norm.weight"] + 4, 0}, {"unaligned", fields["token_embd.weight"] + 4, 1},
	} {
		b := bytes.Clone(data)
		binary.LittleEndian.PutUint32(b[tc.offset:], tc.value)
		write(b)
		if _, err := Inspect(path); err == nil {
			t.Errorf("%s accepted", tc.name)
		}
	}
	for _, length := range []int{25, fields["data"] - 150, len(data) - 1} {
		write(data[:length])
		if _, err := Inspect(path); err == nil {
			t.Errorf("accepted truncation at %d", length)
		}
	}
	binary.LittleEndian.PutUint32(data[fields["data"]:], 0x7fc00000)
	write(data)
	if _, err := Load(context.Background(), path, 0, 1, 16, 16<<20); err == nil {
		t.Fatal("nonfinite embedding accepted")
	}
	// The middle stage should never read the corrupted embedding.
	if _, err := Load(context.Background(), path, 1, 2, 16, 16<<20); err != nil {
		t.Fatal(err)
	}
}

func TestGGUFBlockDecoding(t *testing.T) {
	// Explicit bit patterns for low and high nibbles, signs, per-group
	// minima, upper scale bits and the high planes of 5-/6-bit quants.
	for _, tc := range []struct {
		kind  uint32
		bytes map[int]byte
		want  map[int]float32
	}{
		{ggF16, map[int]byte{0: 1}, map[int]float32{0: 1.0 / (1 << 24)}},
		{ggBF16, map[int]byte{1: 0xc0}, map[int]float32{0: -2}},
		{ggQ4_0, map[int]byte{1: 0x3c, 2: 0x3f}, map[int]float32{0: 7, 16: -5}},
		{ggQ4_1, map[int]byte{1: 0x3c, 3: 0xc0, 4: 0x3f}, map[int]float32{0: 13, 16: 1}},
		{ggQ5_0, map[int]byte{1: 0x3c, 2: 1, 6: 0x3f}, map[int]float32{0: 15, 16: -13}},
		{ggQ5_1, map[int]byte{1: 0x3c, 3: 0xc0, 6: 1, 8: 0x3f}, map[int]float32{0: 13, 16: 17}},
		{ggQ8_0, map[int]byte{1: 0x3c, 2: 0xfe, 33: 0x7f}, map[int]float32{0: -2, 31: 127}},
		{ggQ4K, map[int]byte{1: 0x3c, 3: 0x3c, 4: 0x42, 8: 0x81, 12: 0x21, 16: 3, 80: 4}, map[int]float32{0: 5, 128: 34}},
		{ggQ5K, map[int]byte{1: 0x3c, 3: 0x3c, 4: 2, 8: 1, 16: 1, 48: 3}, map[int]float32{0: 37}},
		{ggQ6K, map[int]byte{0: 3, 128: 3, 192: 0xfe, 193: 1, 209: 0x3c}, map[int]float32{0: -38, 16: -32}},
	} {
		count, size := ggmlBlock(tc.kind)
		m := matrix{kind: tc.kind, data: make([]byte, size)}
		for i, v := range tc.bytes {
			m.data[i] = v
		}
		if err := m.validate(context.Background()); err != nil {
			t.Fatal(err)
		}
		dst := make([]float32, count)
		unpack(tc.kind, m.data, dst)
		for i, w := range tc.want {
			if dst[i] != w {
				t.Errorf("type %d offset %d got %g want %g", tc.kind, i, dst[i], w)
			}
		}
		for i := range m.data {
			m.data[i] = 0xff
		}
		if m.validate(context.Background()) == nil {
			t.Errorf("type %d accepted a nonfinite block", tc.kind)
		}
	}
}

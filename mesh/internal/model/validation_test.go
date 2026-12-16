package model

import (
	"context"
	"encoding/binary"
	"errors"
	"math"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func sample(t *testing.T) (string, *Tokenizer) {
	t.Helper()
	file := filepath.Join("..", "builtin", "stories260K.bin")
	tok, err := LoadTokenizer(filepath.Join("..", "builtin", "tok512.bin"), 512)
	if err != nil {
		t.Fatal(err)
	}
	return file, tok
}

func TestAdmissionAndCancellation(t *testing.T) {
	path, tok := sample(t)
	ctx := context.Background()
	c, err := Inspect(path)
	if err != nil {
		t.Fatal(err)
	}
	for _, test := range [][3]int{{-1, 1, 10}, {2, 2, 10}, {0, 6, 1}, {0, 5, 513}, {0, 5, 0}, {1, -1, 1}} {
		if _, err = c.MemoryBytes(test[0], test[1], test[2]); err == nil {
			t.Fatalf("accepted %v", test)
		}
	}
	full, err := c.MemoryBytes(0, 0, 16)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = Load(ctx, path, 0, 0, 16, full-1); err == nil {
		t.Fatal("underbudget")
	}
	shard, err := c.MemoryBytes(1, 2, 16)
	if err != nil || shard >= full {
		t.Fatal("invalid partial allocation")
	}
	part, err := Load(ctx, path, 1, 2, 16, shard)
	if err != nil {
		t.Fatal(err)
	}
	if len(part.embedding) != 0 || len(part.finalNorm) != 0 || len(part.layers) != 1 {
		t.Fatal("unneeded stage weights")
	}
	for _, bad := range [][]float32{nil, make([]float32, c.Dim+1), append([]float32{float32(math.NaN())}, make([]float32, c.Dim-1)...)} {
		if _, _, err = part.Step(ctx, 0, 0, bad); err == nil {
			t.Fatal("accepted invalid state")
		}
	}
	s, err := Load(ctx, path, 0, 0, 16, full)
	if err != nil {
		t.Fatal(err)
	}
	for _, pair := range [][2]int{{0, -1}, {0, c.Vocab}, {1, BOS}, {-1, BOS}} {
		if _, _, err = s.Step(ctx, pair[0], pair[1], nil); err == nil {
			t.Fatal("accepted invalid position or token")
		}
	}
	for _, n := range []int{-1, 0, 16, MaxNewTokens + 1} {
		if _, err = Generate(ctx, s, tok, "a", n); err == nil {
			t.Fatal("accepted completion budget", n)
		}
	}
	child, cancel := context.WithCancel(ctx)
	cancel()
	if _, err = Load(child, path, 0, 0, 16, full); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if _, err = Generate(child, s, tok, "a", 1); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if _, _, err = s.Step(child, 0, BOS, nil); !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if _, _, err = s.Step(ctx, 0, BOS, nil); err != nil {
		t.Fatal(err)
	}
	if _, _, err = s.Step(ctx, 0, BOS, nil); err == nil {
		t.Fatal("replayed token")
	}
	if _, err = Generate(ctx, s, tok, "a", 1); err == nil {
		t.Fatal("cross-request KV reuse")
	}
}

func TestMalformedFiles(t *testing.T) {
	path, tok := sample(t)
	temp := filepath.Join(t.TempDir(), "model.bin")
	write := func(b []byte) {
		t.Helper()
		if err := os.WriteFile(temp, b, 0600); err != nil {
			t.Fatal(err)
		}
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	for _, b := range [][]byte{raw[:4], raw[:len(raw)-1], append(raw, 0)} {
		write(b)
		if _, err = Inspect(temp); err == nil {
			t.Fatal("unexpected checkpoint length")
		}
	}
	for _, tc := range [][2]int{{0, 0}, {1, 1 << 30}, {2, 0}, {3, 3}, {4, 5}, {5, -512}, {6, 1 << 20}} {
		mod := append([]byte(nil), raw...)
		binary.LittleEndian.PutUint32(mod[tc[0]*4:], uint32(tc[1]))
		write(mod)
		if _, err = Inspect(temp); err == nil {
			t.Fatal("bad shape", tc)
		}
	}
	binary.LittleEndian.PutUint32(raw[headerBytes:], math.Float32bits(float32(math.Inf(1))))
	write(raw)
	if _, err = Load(context.Background(), temp, 0, 0, 8, 2<<20); err == nil {
		t.Fatal("accepted nonfinite weight")
	}
	b, err := os.ReadFile(filepath.Join("..", "builtin", "tok512.bin"))
	if err != nil {
		t.Fatal(err)
	}
	for _, data := range [][]byte{b[:len(b)-1], append(b, 1), append([]byte{255, 255, 255, 255}, b[4:]...)} {
		write(data)
		if _, err = LoadTokenizer(temp, 512); err == nil {
			t.Fatal("malformed tokenizer")
		}
	}
	if _, err = tok.Decode([]int{512}); err == nil {
		t.Fatal("invalid vocabulary id")
	}
	for _, text := range []string{strings.Repeat("a", MaxPromptBytes+1), string([]byte{255})} {
		if _, err = tok.Encode(text); err == nil {
			t.Fatal("malformed prompt")
		}
	}
}

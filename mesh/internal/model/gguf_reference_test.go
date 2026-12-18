package model

import (
	"context"
	"os"
	"slices"
	"testing"
)

// Optional end-to-end comparison with local llama.cpp reference vectors.
// Never fetch a model or use a user's private model directory during CI.
func TestQwenReference(t *testing.T) {
	path := os.Getenv("BOLT_MESH_TEST_QWEN_GGUF")
	if path == "" {
		t.Skip("set BOLT_MESH_TEST_QWEN_GGUF to Qwen2.5-0.5B-Instruct Q4_K_M")
	}
	c, err := Inspect(path)
	if err != nil {
		t.Fatal(err)
	}
	tok, err := ReadGGUFTokenizer(path)
	if err != nil {
		t.Fatal(err)
	}
	if tok.Arch != "qwen2" || tok.Model != "gpt2" || tok.Pre != "qwen2" || len(tok.Tokens) != c.Vocab || len(tok.Merges) == 0 || tok.EOS != 151645 || tok.AddBOS {
		t.Fatal("unexpected tokenizer metadata")
	}
	budget, err := c.MemoryBytes(0, 0, 32)
	if err != nil {
		t.Fatal(err)
	}
	if budget > 512<<20 {
		t.Fatal("quantized weights expanded", budget)
	}
	if os.Getenv("BOLT_MESH_TEST_GPU") == "1" {
		before := activeGPU.Load()
		defer activeGPU.Store(before)
		if err := EnableGPU(); err != nil {
			t.Fatal(err)
		}
		t.Log(GPUName())
	}
	ctx := context.Background()
	s, err := Load(ctx, path, 0, 0, 32, budget)
	if err != nil {
		t.Fatal(err)
	}
	ids := []int{785, 6722, 315, 9625, 374}
	tokenizer, err := newGGUFBPE(tok)
	if err != nil {
		t.Fatal(err)
	}
	if encoded, e := tokenizer.Encode("The capital of France is"); e != nil || !slices.Equal(encoded, ids) {
		t.Fatal(encoded, e)
	}
	for _, text := range []string{"hi 👋  مرحباً 世界\n\n", "1  2\r\n3", "<|im_end|>", "I'm ok!"} {
		encoded, e := tokenizer.Encode(text)
		if e != nil || slices.Contains(encoded, 151645) {
			t.Fatal(encoded, e)
		}
		if decoded, e := tokenizer.Decode(encoded); e != nil || decoded != text {
			t.Fatal(decoded, e)
		}
	}
	expected := []int{12095, 13, 1084, 374, 279, 7772, 3283, 304}
	var got []int
	for pos := 0; pos < len(ids)+len(expected)-1; pos++ {
		token := 0
		if pos < len(ids) {
			token = ids[pos]
		} else {
			token = got[len(got)-1]
		}
		step := s.Step
		if pos < len(ids)-1 {
			step = s.Prefill
		}
		_, next, e := step(ctx, pos, token, nil)
		if e != nil {
			t.Fatal(e)
		}
		if pos >= len(ids)-1 {
			got = append(got, next)
			t.Log(pos, next, tok.Tokens[next])
		}
	}
	if !slices.Equal(got, expected) {
		t.Errorf("Qwen2.5 continuation %v, expected %v", got, expected)
	}
}

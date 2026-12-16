package model

import (
	"context"
	"path/filepath"
	"slices"
	"testing"
)

func TestTinyStories(t *testing.T) {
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
	ctx := context.Background()
	const prompt = "Once upon a time"
	ids, err := tok.Encode(prompt)
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(ids, []int{1, 403, 407, 261, 378}) {
		t.Fatalf("unexpected BPE encoding %v", ids)
	}
	for _, raw := range []string{"Once upon a time", "hello, world!", "🦀", "space  space", "😀 a\n中", " leading whitespace"} {
		x, err := tok.Encode(raw)
		if err != nil {
			t.Fatal(err)
		}
		out, err := tok.Decode(x)
		if err != nil || out != raw {
			t.Fatalf("roundtrip %q = %q, %v", raw, out, err)
		}
	}
	full, err := Load(ctx, path, 0, 0, 64, 2<<20)
	if err != nil {
		t.Fatal(err)
	}
	out, err := Generate(ctx, full, tok, prompt, 32)
	if err != nil {
		t.Fatal(err)
	}
	if out != ", there was a little girl named Lily. She loved to play outside in the park. One day, she saw" {
		t.Fatalf("unexpected completion %q", out)
	}
	left, err := Load(ctx, path, 0, 2, 64, 1<<20)
	if err != nil {
		t.Fatal(err)
	}
	right, err := Load(ctx, path, 2, 0, 64, 1<<20)
	if err != nil {
		t.Fatal(err)
	}
	var generated []int
	for i := 0; i < len(ids)+31; i++ {
		var token int
		if i < len(ids) {
			token = ids[i]
		} else {
			token = generated[len(generated)-1]
		}
		a, n, err := left.Step(ctx, i, token, nil)
		if err != nil || n != -1 || len(a) != c.Dim {
			t.Fatal("left", i, n, err)
		}
		_, n, err = right.Step(ctx, i, 0, a)
		if err != nil {
			t.Fatal(err)
		}
		if i >= len(ids)-1 {
			if n == EOS || n == BOS {
				break
			}
			generated = append(generated, n)
		}
	}

	y, err := tok.Decode(generated)
	if err != nil || y != out {
		t.Fatalf("stages returned %q instead of %q, %v", y, out, err)
	}
}

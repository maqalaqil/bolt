package model

import (
	"context"
	"errors"
	"path/filepath"
	"strings"
	"testing"
	"unicode/utf8"
)

func TestStreamMatchesDecode(t *testing.T) {
	tok := &Tokenizer{words: []string{"ok", "", "", "\xf0\x9f", "\x99", "", "\xff", "\xfe", "\xe2", "文字", "\x82\xac"}, raw: map[int]byte{5: 0x82}}
	for _, ids := range [][]int{{3, 4, 5}, {0, 3}, {6, 7, 8, 9}, {8, 10, 0}, {6, 8, 10, 3, 4, 5}, {0, 6, 7, 3}, {9, 0, 6}} {
		var text strings.Builder
		ctx, p := WithProgress(context.Background(), func(s string) error {
			if !utf8.ValidString(s) || s == "" {
				t.Fatalf("invalid stream chunk %q", s)
			}
			text.WriteString(s)
			return nil
		})
		track := BeginGeneration(ctx, 5)
		for _, id := range ids {
			if err := track.Token(tok, id); err != nil {
				t.Fatal(err)
			}
		}
		if err := track.Finish(); err != nil {
			t.Fatal(err)
		}
		want, err := tok.Decode(ids)
		if err != nil || text.String() != want || p.PromptTokens != 5 || p.CompletionTokens != len(ids) {
			t.Fatalf("ids %v streamed %q, decoded %q, counts %+v, err %v", ids, text.String(), want, p, err)
		}
	}
}

func TestStreamAbortStopsGeneration(t *testing.T) {
	dir := filepath.Join("..", "builtin")
	tok, err := LoadTokenizer(filepath.Join(dir, "tok512.bin"), 512)
	if err != nil {
		t.Fatal(err)
	}
	stage, err := Load(context.Background(), filepath.Join(dir, "stories260K.bin"), 0, 0, 64, 2<<20)
	if err != nil {
		t.Fatal(err)
	}
	stop := errors.New("disconnected")
	ctx, p := WithProgress(context.Background(), func(string) error { return stop })
	_, err = Generate(ctx, stage, tok, "Once upon a time", 32)
	if !errors.Is(err, stop) || p.CompletionTokens != 1 || p.PromptTokens != 5 || stage.position != 5 {
		t.Fatalf("callback failure did not stop after first token: %v %+v pos %d", err, p, stage.position)
	}
}

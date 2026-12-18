package model

import (
	"context"
	"errors"
	"strings"
	"unicode/utf8"
)

type progressKey struct{}

// Progress belongs to a single generation. The controller alone decodes
// tokens, even when a worker computes the final projection.
type Progress struct {
	PromptTokens, CompletionTokens int
	send                           func(string) error
	pending                        string
	invalid                        bool
}

// WithProgress observes model token counts and optionally receives text.
// The callback runs synchronously. A write error stops the generation loop.
func WithProgress(ctx context.Context, send func(string) error) (context.Context, *Progress) {
	p := &Progress{send: send}
	return context.WithValue(ctx, progressKey{}, p), p
}

func BeginGeneration(ctx context.Context, promptTokens int) *Progress {
	p, _ := ctx.Value(progressKey{}).(*Progress)
	if p != nil {
		p.PromptTokens = promptTokens
	}
	return p
}

// Token receives only generated, non-stop IDs. One UTF-8 character can span
// several tokens. Like Tokenizer.Decode, collapse a run of malformed bytes
// into one replacement character, including across token boundaries.
func (p *Progress) Token(tok *Tokenizer, id int) error {
	if p == nil {
		return nil
	}
	p.CompletionTokens++
	if p.send == nil {
		return nil
	}
	if id < 0 || id >= len(tok.words) {
		return errors.New("token outside vocabulary")
	}
	piece := tok.words[id]
	if raw, ok := tok.raw[id]; ok {
		piece = string([]byte{raw})
	}
	var text strings.Builder
	p.pending += piece
	for utf8.FullRuneInString(p.pending) {
		r, n := utf8.DecodeRuneInString(p.pending)
		p.pending = p.pending[n:]
		invalid := n == 1 && r == utf8.RuneError
		if !invalid || !p.invalid {
			text.WriteRune(r)
		}
		p.invalid = invalid
	}
	if text.Len() > 0 {
		return p.send(text.String())
	}
	return nil
}

// Finish preserves a final truncated character exactly as Decode would.
func (p *Progress) Finish() error {
	if p != nil && p.pending != "" && !p.invalid {
		return p.send("\uFFFD")
	}
	return nil
}

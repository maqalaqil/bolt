package model

import (
	"context"
	"errors"
	"strings"
	"unicode/utf8"
)

type Message struct {
	Role    string `json:"role"`
	Content string `json:"content"`
}

func ValidateMessages(messages []Message) error {
	if len(messages) == 0 || len(messages) > 64 {
		return errors.New("expected 1 to 64 messages")
	}
	size := 0
	expected := "user"
	for i, m := range messages {
		size += len(m.Role) + len(m.Content)
		if size > MaxPromptBytes || !utf8.ValidString(m.Content) || m.Content == "" {
			return errors.New("empty, invalid or oversized chat content")
		}
		if i == 0 && m.Role == "system" {
			continue
		}
		if m.Role != expected {
			return errors.New("use an optional system message then alternating user and assistant turns")
		}
		if expected == "user" {
			expected = "assistant"
		} else {
			expected = "user"
		}
	}
	if expected != "assistant" {
		return errors.New("the final message must be from the user")
	}
	return nil
}

type chatKey struct{}

func WithChat(ctx context.Context, messages []Message) context.Context {
	if messages == nil {
		return ctx
	}
	return context.WithValue(ctx, chatKey{}, messages)
}

// EncodePrompt inserts model-specific control IDs separately. No strings in
// the user's content or in a downloaded template can insert those IDs.
func (t *Tokenizer) EncodePrompt(ctx context.Context, prompt string) ([]int, error) {
	ms, ok := ctx.Value(chatKey{}).([]Message)
	if !ok {
		return t.Encode(prompt)
	}
	if err := ValidateMessages(ms); err != nil {
		return nil, err
	}
	if t.gg != nil {
		b := *t.gg
		tok := *t
		tok.gg = &b
		var ids []int
		if b.addBOS {
			ids = append(ids, b.bos)
		}
		b.addBOS, b.addEOS, b.prefix = false, false, false
		start, chatml := b.specials["<|im_start|>"]
		end, endOK := b.specials["<|im_end|>"]
		header, llama := b.specials["<|start_header_id|>"]
		footer, footerOK := b.specials["<|end_header_id|>"]
		eot, eotOK := b.specials["<|eot_id|>"]
		if chatml && endOK || llama && footerOK && eotOK {
			add := func(text string) error {
				part, err := tok.encodeGGUF(text)
				ids = append(ids, part...)
				return err
			}
			for i := 0; i <= len(ms); i++ {
				role := "assistant"
				if i < len(ms) {
					role = ms[i].Role
				}
				if chatml && endOK {
					ids = append(ids, start)
					text := role + "\n"
					if i < len(ms) {
						text += ms[i].Content
					}
					if err := add(text); err != nil {
						return nil, err
					}
					if i < len(ms) {
						ids = append(ids, end)
						if err := add("\n"); err != nil {
							return nil, err
						}
					}
				} else {
					ids = append(ids, header)
					if err := add(role); err != nil {
						return nil, err
					}
					ids = append(ids, footer)
					text := "\n\n"
					if i < len(ms) {
						text += strings.TrimSpace(ms[i].Content)
					}
					if err := add(text); err != nil {
						return nil, err
					}
					if i < len(ms) {
						ids = append(ids, eot)
					}
				}
			}
			return ids, nil
		}
	}
	if len(ms) == 1 {
		return t.Encode(ms[0].Content)
	}
	var text strings.Builder
	for _, m := range ms {
		text.WriteString(m.Role + ": " + m.Content + "\n")
	}
	text.WriteString("assistant: ")
	return t.Encode(text.String())
}

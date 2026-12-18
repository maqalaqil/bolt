package model

import (
	"bufio"
	"container/heap"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"strings"
	"unicode/utf8"
)

const (
	BOS               = 1
	EOS               = 2
	MaxTokenizerBytes = 8 << 20
	maxPieceBytes     = 512
)

// Tokenizer is immutable after construction. Scores select the next adjacent
// pair to merge, with the leftmost candidate winning equal scores.
type Tokenizer struct {
	gg       *ggufBPE
	words    []string
	scores   []float32
	lookup   map[string]int
	raw      map[int]byte
	fallback [256]int
	maxLen   int
}

func LoadTokenizer(path string, vocab int) (*Tokenizer, error) {
	if vocab < 3 || vocab > maxVocab {
		return nil, errors.New("invalid vocabulary size")
	}
	f, size, err := openRegular(path, MaxCheckpointBytes)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	var magic [4]byte
	if _, err := f.ReadAt(magic[:], 0); err != nil {
		return nil, err
	}
	if string(magic[:]) == "GGUF" {
		return loadGGUFBPE(path, vocab)
	}
	if size > MaxTokenizerBytes || size < 4+9*int64(vocab) {
		return nil, errors.New("truncated tokenizer")
	}
	in := bufio.NewReader(f)
	var width int32
	if err := binary.Read(in, binary.LittleEndian, &width); err != nil || width < 1 || width > maxPieceBytes {
		return nil, errors.New("invalid tokenizer width")
	}
	t := &Tokenizer{words: make([]string, vocab), scores: make([]float32, vocab), lookup: make(map[string]int, vocab), raw: make(map[int]byte), maxLen: int(width)}
	buf := make([]byte, width)
	for i := 0; i < vocab; i++ {
		var length int32
		if err := binary.Read(in, binary.LittleEndian, &t.scores[i]); err != nil || !finite(t.scores[i]) {
			return nil, errors.New("invalid tokenizer score")
		}
		if err := binary.Read(in, binary.LittleEndian, &length); err != nil || length < 1 || length > width {
			return nil, errors.New("invalid tokenizer piece length")
		}
		if _, err := io.ReadFull(in, buf[:length]); err != nil {
			return nil, err
		}
		word := string(buf[:length])
		if _, found := t.lookup[word]; found || !utf8.ValidString(word) {
			return nil, errors.New("invalid or duplicate tokenizer piece")
		}
		t.words[i] = word
		t.lookup[word] = i
	}
	if _, err := in.ReadByte(); err != io.EOF {
		return nil, errors.New("unexpected tokenizer data")
	}
	if t.lookup[" "] <= EOS {
		return nil, errors.New("tokenizer lacks a space piece")
	}
	for b := range t.fallback {
		if id, ok := t.lookup[fmt.Sprintf("<0x%02X>", b)]; ok && id > EOS {
			t.fallback[b] = id
			t.raw[id] = byte(b)
		}
	}
	return t, nil
}

type merge struct {
	left, right, first, second, id int
	score                          float32
}

type candidates []merge

func (h candidates) Len() int { return len(h) }
func (h candidates) Less(i, j int) bool {
	if h[i].score == h[j].score {
		return h[i].left < h[j].left
	}
	return h[i].score > h[j].score
}
func (h candidates) Swap(i, j int) { h[i], h[j] = h[j], h[i] }
func (h *candidates) Push(v any)   { *h = append(*h, v.(merge)) }
func (h *candidates) Pop() any {
	i := len(*h) - 1
	m := (*h)[i]
	*h = (*h)[:i]
	return m
}

// Encode uses the checkpoint vocabulary and boundary tokens. Legacy prompts always start with BOS.
func (t *Tokenizer) Encode(prompt string) ([]int, error) {
	if len(prompt) > MaxPromptBytes || !utf8.ValidString(prompt) {
		return nil, errors.New("prompt must be valid UTF-8 within the byte limit")
	}
	if t.gg != nil {
		return t.encodeGGUF(prompt)
	}
	if prompt == "" {
		return []int{BOS}, nil
	}
	pieces := make([]int, 1, len(prompt)+1)
	pieces[0] = t.lookup[" "]
	for len(prompt) > 0 {
		_, size := utf8.DecodeRuneInString(prompt)
		unit := prompt[:size]
		prompt = prompt[size:]
		if id := t.lookup[unit]; id > EOS {
			pieces = append(pieces, id)
		} else {
			for j := 0; j < size; j++ {
				id := t.fallback[unit[j]]
				if id <= EOS {
					return nil, errors.New("no byte fallback for prompt")
				}
				pieces = append(pieces, id)
			}
		}
	}
	return append([]int{BOS}, t.mergePieces(pieces)...), nil
}

func (t *Tokenizer) mergePieces(pieces []int) []int {
	// A linked sequence and lazy invalidation avoid repeatedly scanning the
	// entire prompt after each merge, even for repetitive input.
	prev, next := make([]int, len(pieces)), make([]int, len(pieces))
	var q candidates
	schedule := func(i int) {
		if i < 0 || i >= len(pieces) {
			return
		}
		j := next[i]
		if j >= len(pieces) {
			return
		}
		a, b := pieces[i], pieces[j]
		if len(t.words[a])+len(t.words[b]) > t.maxLen {
			return
		}
		if t.gg != nil && t.gg.ranks != nil {
			if rank, ok := t.gg.ranks[[2]int{a, b}]; ok {
				if id, ok := t.lookup[t.words[a]+t.words[b]]; ok {
					heap.Push(&q, merge{i, j, a, b, id, -float32(rank)})
				}
			}
			return
		}
		if id, ok := t.lookup[t.words[a]+t.words[b]]; ok && (t.gg != nil || id > EOS) {
			heap.Push(&q, merge{i, j, a, b, id, t.scores[id]})
		}
	}
	for i := range pieces {
		prev[i], next[i] = i-1, i+1
		schedule(i)
	}
	for len(q) > 0 {
		m := heap.Pop(&q).(merge)
		i, j := m.left, m.right
		if next[i] != j || pieces[i] != m.first || pieces[j] != m.second {
			continue
		}
		next[i], pieces[i], pieces[j] = next[j], m.id, -1
		if next[i] < len(pieces) {
			prev[next[i]] = i
		}
		schedule(prev[i])
		schedule(i)
	}
	ids := make([]int, 0, len(pieces))
	for i := 0; i < len(pieces); i = next[i] {
		ids = append(ids, pieces[i])
	}
	return ids
}

// Decode preserves leading spaces in completions. If BOS is supplied, the
// tokenizer's synthetic first space is removed from that first piece.
func (t *Tokenizer) Decode(ids []int) (string, error) {
	if len(ids) > MaxPromptBytes+2 {
		return "", errors.New("too many tokens to decode")
	}
	var out strings.Builder
	for i, id := range ids {
		if id < 0 || id >= len(t.words) {
			return "", errors.New("token outside vocabulary")
		}
		if t.gg != nil {
			if t.IsStop(id) {
				break
			}
			if raw, ok := t.raw[id]; ok {
				out.WriteByte(raw)
			} else {
				out.WriteString(t.words[id])
			}
			continue
		}
		if id == EOS {
			break
		}
		if id == BOS {
			continue
		}
		if raw, ok := t.raw[id]; ok {
			out.WriteByte(raw)
		} else {
			p := t.words[id]
			if i > 0 && ids[i-1] == BOS {
				p = strings.TrimPrefix(p, " ")
			}
			out.WriteString(p)
		}
	}
	return strings.ToValidUTF8(out.String(), "\uFFFD"), nil
}

// IsStop uses the actual vocabulary. IDs 1 and 2 can be ordinary punctuation.
func (t *Tokenizer) IsStop(id int) bool {
	if t.gg != nil {
		return t.gg.stop[id]
	}
	return id == BOS || id == EOS
}

// Generate returns only the completion. A stage holds one sequence, so
// repeated independent requests need fresh stages.
func Generate(ctx context.Context, stage *Stage, tok *Tokenizer, prompt string, maxTokens int) (string, error) {
	if err := ctx.Err(); err != nil {
		return "", err
	}
	if stage == nil || tok == nil || stage.start != 0 || stage.end != stage.config.Layers || stage.position != 0 || stage.config.Vocab != len(tok.words) {
		return "", errors.New("generation requires a fresh full model and matching tokenizer")
	}
	if maxTokens < 1 || maxTokens > MaxNewTokens {
		return "", errors.New("invalid completion token limit")
	}
	ids, err := tok.EncodePrompt(ctx, prompt)
	if err != nil {
		return "", err
	}
	if len(ids)+maxTokens > stage.limit {
		return "", errors.New("prompt and completion exceed stage context")
	}
	progress := BeginGeneration(ctx, len(ids))
	var next int
	for pos, id := range ids {
		if pos+1 < len(ids) {
			_, _, err = stage.Prefill(ctx, pos, id, nil)
		} else {
			_, next, err = stage.Step(ctx, pos, id, nil)
		}
		if err != nil {
			return "", err
		}
	}
	generated := make([]int, 0, maxTokens)
	for !tok.IsStop(next) && len(generated) < maxTokens {
		pos := len(ids) + len(generated)
		generated = append(generated, next)
		if err := progress.Token(tok, next); err != nil {
			return "", err
		}
		if len(generated) == maxTokens {
			break
		}
		_, next, err = stage.Step(ctx, pos, next, nil)
		if err != nil {
			return "", err
		}
	}
	if err := progress.Finish(); err != nil {
		return "", err
	}
	return tok.Decode(generated)
}

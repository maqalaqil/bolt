package model

import (
	"errors"
	"fmt"
	"regexp"
	"strings"
	"unicode"
	"unicode/utf8"
)

// GGUF metadata is inert. In particular, never execute a model's template.
type ggufBPE struct {
	bos, eos               int
	addBOS, addEOS, prefix bool
	stop                   map[int]bool
	ranks                  map[[2]int]int
	segments               *regexp.Regexp
	specials               map[string]int
}

// Split before merging, preserving every input byte, including whitespace.
// Qwen separates digits individually, Llama 3 groups up to three digits.
func segmentPattern(digits string) *regexp.Regexp {
	return regexp.MustCompile(`^(?:(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\pL\pN]?\pL+|` + digits + `| ?[^\s\pZ\pL\pN]+[\r\n]*|[\s\pZ]*[\r\n]+|[\s\pZ]+)`)
}

var qwenSegments = segmentPattern(`\pN`)
var llamaSegments = segmentPattern(`\pN{1,3}`)

// GPT-2 BPE stores a reversible Unicode alphabet for arbitrary bytes.
func byteAlphabet() map[rune]byte {
	m := make(map[rune]byte, 256)
	n := rune(256)
	for b := 0; b < 256; b++ {
		ch := rune(b)
		if b < 33 || b > 126 && b < 161 || b == 173 {
			ch = n
			n++
		}
		m[ch] = byte(b)
	}
	return m
}

func loadGGUFBPE(path string, vocab int) (*Tokenizer, error) {
	g, err := ReadGGUFTokenizer(path)
	if err != nil {
		return nil, err
	}
	if len(g.Tokens) != vocab {
		return nil, errors.New("GGUF vocabulary and embeddings disagree")
	}
	return newGGUFBPE(g)
}
func newGGUFBPE(g GGUFTokenizer) (*Tokenizer, error) {
	n := len(g.Tokens)
	if n < 3 || n > maxVocab || len(g.Types) != 0 && len(g.Types) != n || len(g.Scores) != 0 && len(g.Scores) != n {
		return nil, errors.New("invalid GGUF tokenizer arrays")
	}
	b := &ggufBPE{bos: int(g.BOS), eos: int(g.EOS), addBOS: g.AddBOS, addEOS: g.AddEOS, prefix: g.AddSpacePrefix, stop: map[int]bool{}, specials: map[string]int{}}
	if b.eos >= n || b.addBOS && b.bos >= n {
		return nil, errors.New("missing GGUF boundary tokens")
	}
	b.stop[b.eos] = true
	if b.bos < n {
		b.stop[b.bos] = true
	}
	t := &Tokenizer{gg: b, words: make([]string, n), scores: g.Scores, raw: map[int]byte{}, lookup: make(map[string]int, n), maxLen: maxPieceBytes}
	for i := range t.fallback {
		t.fallback[i] = -1
	}
	alphabet := byteAlphabet()
	switch g.Model {
	case "llama":
		if len(g.Scores) != n {
			return nil, errors.New("missing SentencePiece merge scores")
		}
	case "gpt2":
		switch g.Pre {
		case "qwen2", "deepseek-r1-qwen":
			b.segments = qwenSegments
		case "llama-bpe", "llama3", "llama-v3":
			b.segments = llamaSegments
		default:
			return nil, fmt.Errorf("unsupported GGUF pre-tokenizer %q", g.Pre)
		}
		if len(g.Merges) == 0 || len(g.Merges) > 2*maxVocab {
			return nil, errors.New("invalid GGUF merge table")
		}
		b.ranks = make(map[[2]int]int, len(g.Merges))
	default:
		return nil, errors.New("expected a Qwen2, Llama BPE or Llama SentencePiece tokenizer")
	}
	ids := make(map[string]int, n)
	for i, word := range g.Tokens {
		kind := int32(1)
		if len(g.Types) != 0 {
			kind = g.Types[i]
		}
		if kind == 3 || kind == 5 || kind == 2 || kind == 4 || b.stop[i] {
			if kind != 5 {
				b.specials[word] = i
			}
			if word == "<|eot_id|>" || word == "<|im_end|>" || word == "<|endoftext|>" || word == "<|end_of_text|>" {
				b.stop[i] = true
			}
			continue
		}
		if len(word) == 0 || len(word) > maxPieceBytes || !utf8.ValidString(word) {
			return nil, errors.New("invalid GGUF token")
		}
		ids[word] = i
		if b.ranks != nil {
			var decoded strings.Builder
			for _, r := range word {
				v, ok := alphabet[r]
				if !ok {
					return nil, fmt.Errorf("invalid GPT byte token %d", i)
				}
				decoded.WriteByte(v)
			}
			word = decoded.String()
			if len(word) == 1 {
				t.fallback[word[0]] = i
			}
		} else {
			if !finite(g.Scores[i]) {
				return nil, errors.New("invalid token score")
			}
			if kind == 6 {
				var v uint8
				if _, err := fmt.Sscanf(word, "<0x%02X>", &v); err != nil || word != fmt.Sprintf("<0x%02X>", v) {
					return nil, errors.New("invalid byte token")
				}
				t.raw[i] = v
				t.fallback[v] = i
				continue
			}
			word = strings.ReplaceAll(word, "▁", " ")
		}
		if _, dup := t.lookup[word]; dup {
			return nil, fmt.Errorf("duplicate GGUF piece %d", i)
		}
		t.words[i] = word
		t.lookup[word] = i
	}
	for rank, m := range g.Merges {
		a, c, ok := strings.Cut(m, " ")
		l, lok := ids[a]
		r, rok := ids[c]
		if !ok || !lok || !rok {
			return nil, fmt.Errorf("invalid GGUF merge %d", rank)
		}
		b.ranks[[2]int{l, r}] = rank
	}
	if b.prefix && b.ranks == nil {
		if _, ok := t.lookup[" "]; !ok {
			return nil, errors.New("no space token")
		}
	}
	if b.ranks != nil {
		for _, id := range t.fallback {
			if id < 0 {
				return nil, errors.New("incomplete GPT byte alphabet")
			}
		}
	}
	return t, nil
}

func (t *Tokenizer) encodeGGUF(prompt string) ([]int, error) {
	b := t.gg
	ids := make([]int, 0, len(prompt)+2)
	if b.addBOS {
		ids = append(ids, b.bos)
	}
	if b.prefix && prompt != "" {
		prompt = " " + prompt
	}
	if b.ranks == nil {
		pieces := make([]int, 0, len(prompt))
		for _, ch := range prompt {
			word := string(ch)
			if id, ok := t.lookup[word]; ok {
				pieces = append(pieces, id)
				continue
			}
			for i := 0; i < len(word); i++ {
				id := t.fallback[word[i]]
				if id < 0 {
					return nil, errors.New("missing byte fallback")
				}
				pieces = append(pieces, id)
			}
		}
		ids = append(ids, t.mergePieces(pieces)...)
	} else {
		for len(prompt) > 0 {
			seg := b.segments.FindString(prompt)
			if len(seg) == 0 {
				return nil, errors.New("unsupported character in prompt")
			}
			if len(seg) < len(prompt) && strings.TrimSpace(seg) == "" && !strings.ContainsAny(seg, "\r\n") {
				// RE2 has no negative lookahead. Retain one trailing space
				// for the next word where the GPT split rule requires it.
				last, size := utf8.DecodeLastRuneInString(seg)
				if len(seg) > size && unicode.IsSpace(last) {
					seg = seg[:len(seg)-size]
				}
			}
			pieces := make([]int, len(seg))
			for i := 0; i < len(seg); i++ {
				pieces[i] = t.fallback[seg[i]]
			}
			ids = append(ids, t.mergePieces(pieces)...)
			prompt = prompt[len(seg):]
		}
	}
	if b.addEOS {
		ids = append(ids, b.eos)
	}
	if len(ids) == 0 {
		return nil, errors.New("model requires a nonempty prompt")
	}
	return ids, nil
}

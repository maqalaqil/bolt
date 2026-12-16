package shard

import (
	"bytes"
	"context"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"math"
	"net/http"
	"net/url"
	"strings"
	"time"

	"boltrun.dev/mesh/internal/model"
)

type link struct {
	client *http.Client
	base   string
}

func (p link) call(ctx context.Context, op string, body []byte, size int) ([]byte, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, p.base+prefix+op, bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", mime)
	resp, err := p.client.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	expected := http.StatusOK
	if op == "close" {
		expected = http.StatusNoContent
	}
	if resp.StatusCode != expected {
		return nil, fmt.Errorf("shard %s refused (HTTP %d)", op, resp.StatusCode)
	}
	data, err := io.ReadAll(io.LimitReader(resp.Body, int64(size+1)))
	if err != nil || len(data) != size || size > 0 && resp.Header.Get("Content-Type") != mime {
		return nil, errors.New("malformed shard response")
	}
	return data, nil
}

// plan keeps each stage nonempty and fits the first stage within its own
// budget. Automatic placement tries the midpoint first, then fewer layers.
func plan(c model.Config, split, limit, memoryMiB int) (int, int64, error) {
	if split < 0 || split >= c.Layers || c.Layers < 2 || memoryMiB <= 64 || memoryMiB > 1<<20 {
		return 0, 0, errors.New("invalid split or controller budget")
	}
	start := split
	if start == 0 {
		start = c.Layers / 2
	}
	for k := start; k >= 1; k-- {
		bytes, err := c.MemoryBytes(0, k, limit)
		if err != nil {
			return 0, 0, err
		}
		if bytes <= int64(memoryMiB-64)*MiB {
			return k, bytes, nil
		}
		if split > 0 {
			break
		}
	}
	return 0, 0, errors.New("first stage exceeds controller budget")
}

// Generate uses a caller-approved, pinned TLS client. Both endpoints must
// resolve the exact same locally verified model digest. Only boundary vectors
// and greedy token IDs travel across the link after stage negotiation.
func Generate(ctx context.Context, client *http.Client, baseURL string, files Files, id string, split int, prompt string, maxTokens, memoryMiB int) (string, error) {
	if err := ctx.Err(); err != nil {
		return "", err
	}
	u, err := url.Parse(baseURL)
	if client == nil || err != nil || u.Scheme != "https" || u.Hostname() == "" || u.User != nil || u.Opaque != "" || baseURL != "https://"+u.Host {
		return "", errors.New("expected an authenticated HTTPS worker")
	}
	if len(id) != keyLen*2 || strings.ToLower(id) != id || maxTokens < 1 || maxTokens > model.MaxNewTokens || len(prompt) > model.MaxPromptBytes || memoryMiB <= 64 {
		return "", errors.New("invalid model, prompt, token limit or memory budget")
	}
	digest, err := hex.DecodeString(id)
	if err != nil {
		return "", errors.New("invalid model ID")
	}
	c, err := model.Inspect(files.Weights)
	if err != nil {
		return "", err
	}
	tok, err := model.LoadTokenizer(files.Tokenizer, c.Vocab)
	if err != nil {
		return "", err
	}
	ids, err := tok.Encode(prompt)
	if err != nil {
		return "", err
	}
	limit := len(ids) + maxTokens
	k, need, err := plan(c, split, limit, memoryMiB)
	if err != nil {
		return "", err
	}
	stage, err := model.Load(ctx, files.Weights, 0, k, limit, need)
	if err != nil {
		return "", err
	}
	if stage.Config() != c {
		return "", errors.New("model changed during load")
	}
	// Never forward a ticket or activation frame to a redirect target. Bound
	// even a peer that accepts a request and then never returns a complete body.
	guarded := *client
	guarded.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	p := link{client: &guarded, base: baseURL}
	ctx, cancel := context.WithTimeout(ctx, 2*time.Minute)
	defer cancel()
	var open [header]byte
	copy(open[:], digest)
	order.PutUint16(open[keyLen:], uint16(k))
	order.PutUint16(open[keyLen+2:], uint16(limit))
	key, err := p.call(ctx, "open", open[:], keyLen)
	if err != nil {
		return "", err
	}
	defer func() {
		// The user's context may already be cancelled. Expiry is the fallback
		// when the worker disappears before the explicit close reaches it.
		cleanup, cancel := context.WithTimeout(context.WithoutCancel(ctx), time.Second)
		defer cancel()
		_, _ = p.call(cleanup, "close", key, 0)
	}()
	frame := make([]byte, header+maxRows*c.Dim*4)
	copy(frame, key)
	pos := 0
	// Prompt tokens are all known. Batch them into one exchange per chunk.
	// Generation still requires one round trip for each dependent token.
	run := func(tokens []int) (int, error) {
		order.PutUint16(frame[keyLen:], uint16(pos))
		order.PutUint16(frame[keyLen+2:], uint16(len(tokens)))
		offset := header
		for _, token := range tokens {
			vec, _, e := stage.Step(ctx, pos, token, nil)
			if e != nil {
				return -1, e
			}
			for _, v := range vec {
				order.PutUint32(frame[offset:], math.Float32bits(v))
				offset += 4
			}
			pos++
		}
		data, e := p.call(ctx, "step", frame[:offset], 6)
		if e != nil {
			return -1, e
		}
		next := order.Uint32(data[2:])
		if int(order.Uint16(data)) != pos || next >= uint32(c.Vocab) {
			return -1, errors.New("unexpected shard position or token")
		}
		return int(next), nil
	}
	var next int
	for len(ids) > 0 {
		n := min(maxRows, len(ids))
		next, err = run(ids[:n])
		if err != nil {
			return "", err
		}
		ids = ids[n:]
	}
	completion := make([]int, 0, maxTokens)
	for next != model.BOS && next != model.EOS && len(completion) < maxTokens {
		completion = append(completion, next)
		if len(completion) == maxTokens {
			break
		}
		next, err = run([]int{next})
		if err != nil {
			return "", err
		}
	}
	return tok.Decode(completion)
}

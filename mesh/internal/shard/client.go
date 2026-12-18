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
	"sync"
	"time"

	"boltrun.dev/mesh/internal/model"
)

// MaxWorkers excludes the controller, which always owns the first stage.
const MaxWorkers = 7

// Peer is an explicit controller selection with a mutually pinned TLS client.
// A worker never supplies the next hop in a pipeline.
type Peer struct {
	Client        *http.Client
	BaseURL       string
	RequireGPU    bool
	FreeMemoryMiB int // Zero when the worker withholds status.
}

type link struct {
	client     *http.Client
	base       string
	key        []byte
	requireGPU bool
}

func (p link) call(ctx context.Context, op string, body []byte, size int) ([]byte, error) {
	// A transport can finish reading a request asynchronously after an early
	// reply. Reusing the caller's buffer could expose the next worker's ticket.
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, p.base+prefix+op, bytes.NewReader(bytes.Clone(body)))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", mime)
	req.Header.Set("Accept-Encoding", "identity")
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
	if err != nil || len(data) != size || resp.Header.Get("Content-Encoding") != "" || size > 0 && resp.Header.Get("Content-Type") != mime {
		return nil, errors.New("malformed shard response")
	}
	return data, nil
}

// plan keeps each stage nonempty and fits the first stage within its own
// budget. Automatic placement tries an even share first, then fewer layers.
func plan(c model.Config, split, limit, memoryMiB int) (int, int64, error) {
	return firstStage(c, 1, split, limit, memoryMiB)
}

func firstStage(c model.Config, workers, split, limit, memoryMiB int) (int, int64, error) {
	if workers < 1 || workers > MaxWorkers || c.Layers <= workers {
		return 0, 0, errors.New("select up to seven workers with at least one model layer per device")
	}
	if split < 0 || split >= c.Layers || (workers > 1 && split != 0) {
		return 0, 0, errors.New("manual placement requires one worker and a nonempty range on both devices")
	}
	if memoryMiB <= 64 || memoryMiB > 1<<20 {
		return 0, 0, errors.New("invalid controller memory budget")
	}
	start := split
	if start == 0 {
		start = c.Layers / (workers + 1)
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

func destinations(peers []Peer) ([]link, error) {
	if len(peers) < 1 || len(peers) > MaxWorkers {
		return nil, errors.New("select one to seven distinct shard workers")
	}
	links := make([]link, len(peers))
	seen := map[string]bool{}
	for i, p := range peers {
		u, err := url.Parse(p.BaseURL)
		if p.Client == nil || p.Client.Transport == nil || err != nil || u.Scheme != "https" || u.Hostname() == "" || u.User != nil || u.Opaque != "" || p.BaseURL != "https://"+u.Host || seen[strings.ToLower(u.Host)] {
			return nil, errors.New("expected distinct authenticated HTTPS workers")
		}
		seen[strings.ToLower(u.Host)] = true
		// Keep the caller's pinned transport, never a cookie jar, redirect or
		// ambient default transport that could forward data outside this route.
		guarded := &http.Client{Transport: p.Client.Transport, Timeout: p.Client.Timeout,
			CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
		links[i] = link{client: guarded, base: p.BaseURL, requireGPU: p.RequireGPU}
	}
	return links, nil
}

// closeStages attempts every known ticket even if the user has cancelled
// the request. An unresponsive peer cannot delay cleanup of another worker.
func closeStages(ctx context.Context, links []link) {
	cleanup, cancel := context.WithTimeout(context.WithoutCancel(ctx), time.Second)
	defer cancel()
	var wg sync.WaitGroup
	for _, p := range links {
		if len(p.key) != keyLen {
			continue
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _ = p.call(cleanup, "close", p.key, 0)
		}()
	}
	wg.Wait()
}

// openStages assigns contiguous half-open ranges in selection order. Each
// worker admits its own stage before any activation leaves the controller.
func openStages(ctx context.Context, links []link, digest []byte, ends []int, limit int) error {
	// Load disjoint stages concurrently so a fast worker doesn't lose its
	// lease waiting for a succession of slower disks. Join every open before
	// cleanup so acquired tickets from later peers cannot be missed.
	var wg sync.WaitGroup
	errs := make([]error, len(links))
	for i := range links {
		wg.Add(1)
		go func() {
			defer wg.Done()
			start, end := ends[i], ends[i+1]
			op := "open"
			request := make([]byte, header, header+2)
			copy(request, digest)
			order.PutUint16(request[keyLen:], uint16(start))
			order.PutUint16(request[keyLen+2:], uint16(limit))
			if i+1 < len(links) {
				op = "open-range"
				request = order.AppendUint16(request, uint16(end))
			}
			if links[i].requireGPU {
				op += "-gpu"
			}
			key, err := links[i].call(ctx, op, request, keyLen)
			errs[i] = err
			links[i].key = key
		}()
	}
	wg.Wait()
	for i, err := range errs {
		if err != nil {
			return fmt.Errorf("worker %d: %w", i+1, err)
		}
	}
	return nil
}

// relay swaps only the ticket on each hop. The intermediate reply has no
// space for a routing field or a ticket. Check layout and finite values
// before relaying any bytes from one peer to the next.
func relay(ctx context.Context, links []link, frame []byte, nextPos, vocab int) (int, error) {
	for i, p := range links {
		copy(frame[:keyLen], p.key)
		final := i == len(links)-1
		size := len(frame) - keyLen
		if final {
			size = 6
		}
		data, err := p.call(ctx, "step", frame, size)
		if err != nil {
			return -1, fmt.Errorf("worker %d: %w", i+1, err)
		}
		if int(order.Uint16(data)) != nextPos {
			return -1, errors.New("unexpected shard position")
		}
		if final {
			token := order.Uint32(data[2:])
			if token >= uint32(vocab) {
				return -1, errors.New("unexpected shard token")
			}
			return int(token), nil
		}
		if order.Uint16(data[2:]) != order.Uint16(frame[keyLen+2:]) {
			return -1, errors.New("unexpected activation count")
		}
		vectors := data[4:]
		for j := 0; j < len(vectors); j += 4 {
			if order.Uint32(vectors[j:])&0x7f800000 == 0x7f800000 {
				return -1, errors.New("nonfinite worker activation")
			}
		}
		copy(frame[header:], vectors)
	}
	return -1, errors.New("missing final stage")
}

// Generate preserves the single-worker protocol for existing controllers.
func Generate(ctx context.Context, client *http.Client, baseURL string, files Files, id string, split int, prompt string, maxTokens, memoryMiB int) (string, error) {
	return GenerateMulti(ctx, []Peer{{Client: client, BaseURL: baseURL}}, files, id, split, prompt, maxTokens, memoryMiB)
}

// GenerateMulti runs the first layers locally and relays each batch across
// the explicitly selected workers. Every host verifies the same model ID.
func GenerateMulti(ctx context.Context, peers []Peer, files Files, id string, split int, prompt string, maxTokens, memoryMiB int) (string, error) {
	if err := ctx.Err(); err != nil {
		return "", err
	}
	links, err := destinations(peers)
	if err != nil {
		return "", err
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
	ids, err := tok.EncodePrompt(ctx, prompt)
	if err != nil {
		return "", err
	}
	limit := len(ids) + maxTokens
	ends, need, err := placement(c, peers, split, limit, memoryMiB)
	if err != nil {
		return "", err
	}
	stage, err := model.Load(ctx, files.Weights, 0, ends[0], limit, need)
	if err != nil {
		return "", err
	}
	if stage.Config() != c {
		return "", errors.New("model changed during load")
	}
	ctx, cancel := context.WithTimeout(ctx, RunTimeout)
	defer cancel()
	defer closeStages(ctx, links)
	if err := openStages(ctx, links, digest, ends, limit); err != nil {
		return "", err
	}
	frame := make([]byte, header+maxRows*c.Dim*4)
	pos := 0
	// Prompt tokens are all known. Batch them into one exchange per chunk.
	// Each dependent token requires a round trip to every selected worker.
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
		return relay(ctx, links, frame[:offset], pos, c.Vocab)
	}
	progress := model.BeginGeneration(ctx, len(ids))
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
	for !tok.IsStop(next) && len(completion) < maxTokens {
		completion = append(completion, next)
		if err := progress.Token(tok, next); err != nil {
			return "", err
		}
		if len(completion) == maxTokens {
			break
		}
		next, err = run([]int{next})
		if err != nil {
			return "", err
		}
	}
	if err := progress.Finish(); err != nil {
		return "", err
	}
	return tok.Decode(completion)
}

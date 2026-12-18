package ui

import (
	"context"
	"encoding/hex"
	"errors"
	"net/http"
	"strings"

	"boltrun.dev/mesh/internal/cluster"
	"boltrun.dev/mesh/internal/model"
)

type request struct {
	Model               string          `json:"model"`
	Prompt              *string         `json:"prompt"`
	Messages            []model.Message `json:"messages"`
	MaxTokens           *int            `json:"max_tokens"`
	MaxCompletionTokens *int            `json:"max_completion_tokens"`
	Stream              bool            `json:"stream"`
	StreamOptions       *struct {
		IncludeUsage bool `json:"include_usage"`
	} `json:"stream_options"`
	Temperature float64 `json:"temperature"`
	N           *int    `json:"n"`
}

// Only copy inference inputs. Routing, GPU policy, grants, cache paths and
// memory limits belong to the process that started this loopback listener.
func (q request) inference(chat bool) (cluster.Request, error) {
	r := cluster.Request{Model: cluster.ModelID(q.Model), MaxTokens: 32}
	if len(r.Model) != 64 || strings.ToLower(r.Model) != r.Model {
		return r, errors.New("use stories or an exact lowercase model ID")
	}
	if _, err := hex.DecodeString(r.Model); err != nil {
		return r, errors.New("invalid model ID")
	}
	if q.Temperature != 0 || q.N != nil && *q.N != 1 {
		return r, errors.New("only greedy generation with temperature 0 and n=1 is supported")
	}
	if q.StreamOptions != nil && !q.Stream {
		return r, errors.New("stream_options requires stream=true")
	}
	if q.MaxCompletionTokens != nil {
		if !chat || q.MaxTokens != nil {
			return r, errors.New("max_completion_tokens is a chat alternative to max_tokens")
		}
		q.MaxTokens = q.MaxCompletionTokens
	}
	if q.MaxTokens != nil {
		r.MaxTokens = *q.MaxTokens
	}
	if r.MaxTokens < 1 || r.MaxTokens > model.MaxNewTokens {
		return r, errors.New("invalid completion token limit")
	}
	if chat {
		if q.Prompt != nil || len(q.Messages) == 0 {
			return r, errors.New("chat requires messages and no prompt")
		}
		if err := model.ValidateMessages(q.Messages); err != nil {
			return r, err
		}
		r.Messages = q.Messages
	} else {
		if q.Prompt == nil || q.Messages != nil || len(*q.Prompt) > model.MaxPromptBytes {
			return r, errors.New("use a single text prompt within the byte limit")
		}
		r.Prompt = *q.Prompt
	}
	return r, nil
}

func (a *service) completions(w http.ResponseWriter, r *http.Request) {
	path := r.URL.Path
	if r.Method == http.MethodGet && (path == "/v1/models" || strings.HasPrefix(path, "/v1/models/")) {
		a.catalog(r.Context(), w, path)
		return
	}
	chat := path == "/v1/chat/completions"
	if r.Method != http.MethodPost || !chat && path != "/v1/completions" {
		fail(w, http.StatusNotFound, "unsupported endpoint")
		return
	}
	var q request
	if err := cluster.Decode(r.Body, &q); err != nil {
		var sizeErr *http.MaxBytesError
		if errors.As(err, &sizeErr) {
			fail(w, http.StatusRequestEntityTooLarge, "request body exceeds 64 KiB")
		} else {
			fail(w, http.StatusBadRequest, "invalid JSON or unsupported field")
		}
		return
	}
	in, err := q.inference(chat)
	if err != nil {
		fail(w, http.StatusBadRequest, err.Error())
		return
	}
	out := newCompletion(w, q.Model, chat)
	var send func(string) error
	if q.Stream {
		send = out.send
	}
	ctx, progress := model.WithProgress(r.Context(), send)
	reply, err := a.router.Generate(ctx, in)
	if err != nil {
		status, message := http.StatusUnprocessableEntity, "check model, worker capacity and prompt length"
		if errors.Is(err, context.DeadlineExceeded) || errors.Is(ctx.Err(), context.DeadlineExceeded) {
			status, message = http.StatusGatewayTimeout, "inference timed out"
		}
		if out.started {
			_ = out.event(map[string]any{"error": map[string]string{"message": message}})
		} else {
			fail(w, status, message)
		}
		return
	}
	reason := "stop"
	var usage map[string]int
	if progress.PromptTokens > 0 {
		if progress.CompletionTokens == in.MaxTokens {
			reason = "length"
		}
		usage = map[string]int{"prompt_tokens": progress.PromptTokens, "completion_tokens": progress.CompletionTokens, "total_tokens": progress.PromptTokens + progress.CompletionTokens}
	}
	if q.Stream {
		// Whole-worker RPCs finish before delivering text, allowing the
		// router to retry on another explicitly selected peer.
		if !out.started && out.send(reply.Text) != nil {
			return
		}
		if q.StreamOptions == nil || !q.StreamOptions.IncludeUsage {
			usage = nil
		}
		_ = out.finish(reason, usage)
		return
	}
	choice := map[string]any{"finish_reason": reason}
	if chat {
		choice["message"] = map[string]string{"role": "assistant", "content": reply.Text}
	} else {
		choice["text"] = reply.Text
	}
	response := out.envelope(false, choice)
	if usage != nil {
		response["usage"] = usage
	}
	cluster.JSON(w, response)
}

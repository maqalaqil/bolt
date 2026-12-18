package ui

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"time"
)

// A completion keeps one ID and timestamp for the lifetime of the stream.
// No output is committed before the first token, so setup errors retain
// their normal HTTP status. Every frame is escaped as JSON before writing.
type completion struct {
	w       http.ResponseWriter
	id      string
	created int64
	model   string
	chat    bool
	started bool
}

func newCompletion(w http.ResponseWriter, name string, chat bool) *completion {
	return &completion{w: w, id: "mesh-" + randomKey()[:20], created: time.Now().Unix(), model: name, chat: chat}
}

func (c *completion) envelope(stream bool, choice map[string]any) map[string]any {
	kind := "text_completion"
	if c.chat {
		kind = "chat.completion"
		if stream {
			kind += ".chunk"
		}
	}
	choices := []any{}
	if choice != nil {
		choice["index"] = 0
		choices = append(choices, choice)
	}
	return map[string]any{"id": c.id, "model": c.model, "object": kind, "created": c.created, "choices": choices}
}

func (c *completion) event(data any) error {
	frame, err := json.Marshal(data)
	if err != nil {
		return err
	}
	if _, err := fmt.Fprintf(c.w, "data: %s\n\n", frame); err != nil {
		return err
	}
	return http.NewResponseController(c.w).Flush()
}

func (c *completion) start() error {
	if c.started {
		return nil
	}
	c.started = true
	c.w.Header().Set("Content-Type", "text/event-stream")
	if c.chat {
		return c.event(c.envelope(true, map[string]any{"delta": map[string]string{"role": "assistant"}, "finish_reason": nil}))
	}
	return nil
}

func (c *completion) send(text string) error {
	if text == "" {
		return nil
	}
	if err := c.start(); err != nil {
		return err
	}
	choice := map[string]any{"finish_reason": nil}
	if c.chat {
		choice["delta"] = map[string]string{"content": text}
	} else {
		choice["text"] = text
	}
	return c.event(c.envelope(true, choice))
}

func (c *completion) finish(reason string, usage map[string]int) error {
	if err := c.start(); err != nil {
		return err
	}
	choice := map[string]any{"finish_reason": reason}
	if c.chat {
		choice["delta"] = map[string]string{}
	} else {
		choice["text"] = ""
	}
	if err := c.event(c.envelope(true, choice)); err != nil {
		return err
	}
	if usage != nil {
		end := c.envelope(true, nil)
		end["usage"] = usage
		if err := c.event(end); err != nil {
			return err
		}
	}
	_, err := io.WriteString(c.w, "data: [DONE]\n\n")
	return err
}

package model

import (
	"context"
	"errors"
	"math"
)

// Dot products accumulate in FP32 as in standard small Llama checkpoints.
func dot(a, b []float32) float32 {
	var sum float32
	for i, v := range a {
		sum += v * b[i]
	}
	return sum
}
func project(ctx context.Context, dst, matrix, x []float32) error {
	if d := activeGPU.Load(); d != nil {
		return d.project(ctx, dst, matrix, x)
	}
	for i := range dst {
		if i%32 == 0 {
			if err := ctx.Err(); err != nil {
				return err
			}
		}
		dst[i] = dot(x, matrix[i*len(x):])
		if !finite(dst[i]) {
			return errors.New("nonfinite projection")
		}
	}
	return nil
}
func (s *Stage) rms(dst, x, weights []float32) error {
	mean := dot(x, x) / float32(len(x))
	if !finite(mean) {
		return errors.New("invalid activation magnitude")
	}
	epsilon := 1e-5
	if s.config.IsGGUF() {
		epsilon = float64(s.config.gguf.epsilon)
	}
	scale := float32(1 / math.Sqrt(float64(mean)+epsilon))
	for i, v := range x {
		dst[i] = v * scale * weights[i]
	}
	return nil
}

// The same position-dependent rotation applies to all heads in all layers.
func (s *Stage) rotate(x []float32) {
	rotation := s.rotation
	if s.config.gguf.neox {
		// Qwen2 pairs the two halves of a head. GGUF Llama checkpoints
		// interleave each pair in their exported Q and K rows instead.
		half := len(rotation) / 2
		for i := 0; i < len(x); i += len(rotation) {
			for j := 0; j < half; j++ {
				c, sn := rotation[2*j], rotation[2*j+1]
				a, b := i+j, i+j+half
				x[a], x[b] = x[a]*c-x[b]*sn, x[a]*sn+x[b]*c
			}
		}
		return
	}
	for i := 0; i < len(x); i += 2 {
		j := i % len(rotation)
		c, s := rotation[j], rotation[j+1]
		x[i], x[i+1] = x[i]*c-x[i+1]*s, x[i]*s+x[i+1]*c
	}
}

func (s *Stage) attend(ctx context.Context, l *layer, pos int) error {
	c := s.config
	headWidth, stride := c.Dim/c.Heads, c.kvWidth()
	base := pos * stride
	key, value := l.keys[base:base+stride], l.values[base:base+stride]
	if err := s.rms(s.norm, s.x, l.attNorm); err != nil {
		return err
	}
	if err := s.matvec(ctx, s.query, &l.q, s.norm); err != nil {
		return err
	}
	if err := s.matvec(ctx, key, &l.k, s.norm); err != nil {
		return err
	}
	if err := s.matvec(ctx, value, &l.v, s.norm); err != nil {
		return err
	}
	for i, b := range l.qBias {
		s.query[i] += b
	}
	for i, b := range l.kBias {
		key[i] += b
	}
	for i, b := range l.vBias {
		value[i] += b
	}
	s.rotate(s.query)
	s.rotate(key)
	scale := float32(1 / math.Sqrt(float64(headWidth)))
	for head := 0; head < c.Heads; head++ {
		if err := ctx.Err(); err != nil {
			return err
		}
		begin := head * headWidth
		query := s.query[begin : begin+headWidth]
		kvCol := head / (c.Heads / c.KVHeads) * headWidth
		scores := s.scores[:pos+1]
		peak := float32(-math.MaxFloat32)
		for i := range scores {
			v := dot(query, l.keys[i*stride+kvCol:]) * scale
			if !finite(v) {
				return errors.New("nonfinite attention score")
			}
			scores[i] = v
			peak = max(peak, v)
		}
		var sum float32
		for i, v := range scores {
			scores[i] = float32(math.Exp(float64(v - peak)))
			sum += scores[i]
		}
		out := s.mixed[begin : begin+headWidth]
		clear(out)
		for i, weight := range scores {
			vals := l.values[i*stride+kvCol:]
			w := weight / sum
			for j := range out {
				out[j] += w * vals[j]
			}
		}
	}
	if err := s.matvec(ctx, s.delta, &l.o, s.mixed); err != nil {
		return err
	}
	for i := range s.x {
		s.x[i] += s.delta[i]
	}
	return nil
}

func (s *Stage) feedForward(ctx context.Context, l *layer) error {
	if err := s.rms(s.norm, s.x, l.ffnNorm); err != nil {
		return err
	}
	if err := s.matvec(ctx, s.left, &l.gate, s.norm); err != nil {
		return err
	}
	if err := s.matvec(ctx, s.right, &l.up, s.norm); err != nil {
		return err
	}
	for i, v := range s.left {
		s.left[i] = float32(float64(v)/(1+math.Exp(-float64(v)))) * s.right[i]
	}
	if err := s.matvec(ctx, s.delta, &l.down, s.left); err != nil {
		return err
	}
	for i := range s.x {
		s.x[i] += s.delta[i]
		if !finite(s.x[i]) {
			return errors.New("nonfinite residual")
		}
	}
	return nil
}

// Step consumes exactly one position. The first stage takes a vocabulary ID
// and no activation. Later stages take token=0 and a full-width activation.
// A nonfinal stage returns its boundary activation and -1. The last returns
// nil and a greedy token. Failed steps do not advance the position.
func (s *Stage) Step(ctx context.Context, pos, token int, input []float32) (output []float32, next int, err error) {
	return s.step(ctx, pos, token, input, true)
}

// Prefill advances the KV history for an already known prompt row. A
// nonfinal stage still emits the activation needed by the next worker.
// A final stage skips its vocabulary projection and returns next = -1.
func (s *Stage) Prefill(ctx context.Context, pos, token int, input []float32) ([]float32, int, error) {
	return s.step(ctx, pos, token, input, false)
}

func (s *Stage) step(ctx context.Context, pos, token int, input []float32, predict bool) ([]float32, int, error) {
	if err := ctx.Err(); err != nil {
		return nil, -1, err
	}
	if pos != s.position || pos >= s.limit {
		return nil, -1, errors.New("unexpected or exhausted sequence position")
	}
	c := s.config
	if s.start == 0 {
		if token < 0 || token >= c.Vocab || len(input) != 0 {
			return nil, -1, errors.New("invalid first-stage input")
		}
		if c.IsGGUF() {
			s.input.rows(s.x, token, c.Dim)
		} else {
			copy(s.x, s.embedding[token*c.Dim:(token+1)*c.Dim])
		}
	} else {
		if token != 0 || len(input) != c.Dim {
			return nil, -1, errors.New("invalid intermediate activation shape")
		}
		for _, v := range input {
			if !finite(v) {
				return nil, -1, errors.New("nonfinite intermediate activation")
			}
		}
		copy(s.x, input)
	}
	base, scale := 10000.0, 1.0
	if c.IsGGUF() {
		base, scale = float64(c.gguf.base), float64(c.gguf.scale)
	}
	for j := 0; j < len(s.rotation); j += 2 {
		angle := float64(pos) * math.Pow(base, -float64(j)/float64(len(s.rotation))) / scale
		if s.freqFactors != nil {
			angle /= float64(s.freqFactors[j/2])
		}
		sn, cs := math.Sincos(angle)
		s.rotation[j], s.rotation[j+1] = float32(cs), float32(sn)
	}
	for i := range s.layers {
		if err := s.attend(ctx, &s.layers[i], pos); err != nil {
			return nil, -1, err
		}
		if err := s.feedForward(ctx, &s.layers[i]); err != nil {
			return nil, -1, err
		}
	}
	if s.end != c.Layers {
		s.position++
		return append([]float32(nil), s.x...), -1, nil
	}
	if !predict {
		s.position++
		return nil, -1, nil
	}
	if err := s.rms(s.norm, s.x, s.finalNorm); err != nil {
		return nil, -1, err
	}
	if err := s.matvec(ctx, s.logits, &s.classifier, s.norm); err != nil {
		return nil, -1, err
	}
	best := 0
	for i, logit := range s.logits {
		if logit > s.logits[best] {
			best = i
		}
	}
	s.position++
	return nil, best, nil
}

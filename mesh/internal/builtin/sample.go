// Package builtin contains a tiny, redistributable model for offline inference.
package builtin

import (
	"embed"
	"io"
)

//go:embed stories260K.bin tok512.bin
var assets embed.FS

const Weights = "b0a507e7ad0f626624f17112325e66691f9076d622e1d3274d103d00299f2696"
const Vocab = "037cb335abb25d1fa9e8ecae30ed2a3a8ace9302862ebcdc05d51a6bbb10c312"

func Read(name string) (io.ReadCloser, error) { return assets.Open(name) }

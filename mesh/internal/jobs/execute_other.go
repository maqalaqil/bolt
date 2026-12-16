//go:build !linux

package jobs

import (
	"context"
	"os"
)

func owned(os.FileInfo) bool     { return false }
func validatePaths(config) error { return ErrUnavailable }
func launch(context.Context, config, template, string) (Result, error) {
	return Result{}, ErrUnavailable
}

//go:build (!cgo && !windows) || (!darwin && !linux && !windows) || (windows && !(amd64 || arm64)) || (linux && !(amd64 || arm64))

package model

import "errors"

func openGPU() (*accelerator, error) {
	return nil, errors.New("GPU acceleration unavailable in this build")
}

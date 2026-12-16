//go:build darwin && cgo

package model

/*
#cgo LDFLAGS: -framework Metal -framework Foundation
int mesh_metal_init(char *name, int capacity);
int mesh_metal_run(float *dst, const float *matrix, const float *x, unsigned int rows, unsigned int cols);
*/
import "C"

import (
	"errors"
	"unsafe"
)

func openGPU() (*accelerator, error) {
	var name [256]C.char
	if C.mesh_metal_init(&name[0], C.int(len(name))) == 0 {
		return nil, errors.New("no usable Metal GPU or Metal compiler")
	}
	return &accelerator{name: "Metal · " + C.GoString(&name[0]), run: metalProject}, nil
}

func metalProject(dst, matrix, x []float32) error {
	if C.mesh_metal_run((*C.float)(unsafe.Pointer(&dst[0])), (*C.float)(unsafe.Pointer(&matrix[0])), (*C.float)(unsafe.Pointer(&x[0])), C.uint(len(dst)), C.uint(len(x))) == 0 {
		return errors.New("Metal command failed")
	}
	return nil
}

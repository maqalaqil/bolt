//go:build linux && cgo && (amd64 || arm64)

package model

/*
#cgo LDFLAGS: -ldl
#include <stdlib.h>
int mesh_cl_init(const char *source, char *name, size_t capacity);
int mesh_cl_run(float *dst, const float *matrix, const float *x, unsigned int rows, unsigned int cols);
*/
import "C"

import "unsafe"

func openGPU() (*accelerator, error) {
	var name [256]C.char
	source := C.CString(clSource)
	defer C.free(unsafe.Pointer(source))
	if C.mesh_cl_init(source, &name[0], C.size_t(len(name))) == 0 {
		return nil, errNoCL
	}
	return &accelerator{name: clName(C.GoString(&name[0])), run: clProject}, nil
}

func clProject(dst, matrix, x []float32) error {
	if C.mesh_cl_run((*C.float)(unsafe.Pointer(&dst[0])), (*C.float)(unsafe.Pointer(&matrix[0])), (*C.float)(unsafe.Pointer(&x[0])), C.uint(len(dst)), C.uint(len(x))) == 0 {
		return errCLRun
	}
	return nil
}

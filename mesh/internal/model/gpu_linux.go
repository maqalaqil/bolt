//go:build linux && cgo && (amd64 || arm64)

package model

/*
#cgo LDFLAGS: -ldl
#include <stdlib.h>
int mesh_cuda_init(const char *source, char *name, int capacity, unsigned int maxBytes, unsigned int maxRows);
int mesh_cuda_run(float *dst, const float *matrix, const float *x, unsigned int rows, unsigned int cols);
int mesh_cl_init(const char *source, char *name, size_t capacity);
int mesh_cl_run(float *dst, const void *matrix, const float *x, unsigned int rows, unsigned int cols, unsigned int bytes, unsigned int kind);
*/
import "C"

import "unsafe"

func openCLGPU() (*accelerator, error) {
	var name [256]C.char
	source := C.CString(clSource)
	defer C.free(unsafe.Pointer(source))
	if C.mesh_cl_init(source, &name[0], C.size_t(len(name))) == 0 {
		return nil, errNoCL
	}
	return &accelerator{name: clName(C.GoString(&name[0])), run: clProject, packed: clPacked}, nil
}

func clProject(dst, matrix, x []float32) error {
	return clPacked(dst, unsafe.Slice((*byte)(unsafe.Pointer(&matrix[0])), len(matrix)*4), x, ggF32)
}

func clPacked(dst []float32, matrix []byte, x []float32, kind uint32) error {
	if C.mesh_cl_run((*C.float)(unsafe.Pointer(&dst[0])), unsafe.Pointer(&matrix[0]), (*C.float)(unsafe.Pointer(&x[0])), C.uint(len(dst)), C.uint(len(x)), C.uint(len(matrix)), C.uint(kind)) == 0 {
		return errCLRun
	}
	return nil
}

func openCUDA() *accelerator {
	var name [256]C.char
	source := C.CString(cudaSource)
	defer C.free(unsafe.Pointer(source))
	if C.mesh_cuda_init(source, &name[0], C.int(len(name)), maxGPUFloats*4, maxVocab) == 0 {
		return nil
	}
	return &accelerator{name: driverName("CUDA", C.GoString(&name[0])), run: cudaProject}
}

func cudaProject(dst, matrix, x []float32) error {
	if C.mesh_cuda_run((*C.float)(unsafe.Pointer(&dst[0])), (*C.float)(unsafe.Pointer(&matrix[0])), (*C.float)(unsafe.Pointer(&x[0])), C.uint(len(dst)), C.uint(len(x))) == 0 {
		return errCUDA
	}
	return nil
}

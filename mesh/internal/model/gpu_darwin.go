//go:build darwin && cgo

package model

/*
#cgo LDFLAGS: -framework Metal -framework Foundation
#include <stdlib.h>
int mesh_metal_init(const char *shader, char *name, int capacity, unsigned int maxBytes, unsigned int maxRows);
int mesh_metal_run(float *dst, const void *matrix, const float *x, unsigned int rows, unsigned int cols, unsigned int bytes, unsigned int kind);
*/
import "C"

import (
	"errors"
	"unsafe"
)

const metalSource = `
#include <metal_stdlib>
using namespace metal;
#define GLOBAL device
#define AS_FLOAT(x) as_type<float>(x)
` + packedShader + `
kernel void project(device const uchar *w [[buffer(0)]],
                    device const float *x [[buffer(1)]], device float *y [[buffer(2)]],
                    constant uint &width [[buffer(3)]], constant uint &kind [[buffer(4)]],
                    uint lane [[thread_index_in_threadgroup]], uint row [[threadgroup_position_in_grid]]) {
    threadgroup float sum[64];
    float value = 0.0f;
    for (uint col=lane; col<width; col+=64) value += weight(w,row*width+col,kind)*x[col];
    sum[lane]=value;
    for(uint count=32; count; count>>=1) {
        threadgroup_barrier(mem_flags::mem_threadgroup);
        if(lane<count) sum[lane]+=sum[lane+count];
    }
    if(!lane) y[row]=sum[0];
}
`

func openGPU() (*accelerator, error) {
	var name [256]C.char
	source := C.CString(metalSource)
	defer C.free(unsafe.Pointer(source))
	if C.mesh_metal_init(source, &name[0], C.int(len(name)), maxGPUFloats*4, maxVocab) == 0 {
		return nil, errors.New("no usable Metal GPU or Metal compiler")
	}
	return testedGPU(&accelerator{name: "Metal · " + C.GoString(&name[0]), run: metalProject, packed: metalPacked})
}

func metalProject(dst, matrix, x []float32) error {
	return metalPacked(dst, unsafe.Slice((*byte)(unsafe.Pointer(&matrix[0])), len(matrix)*4), x, ggF32)
}

func metalPacked(dst []float32, matrix []byte, x []float32, kind uint32) error {
	if C.mesh_metal_run((*C.float)(unsafe.Pointer(&dst[0])), unsafe.Pointer(&matrix[0]), (*C.float)(unsafe.Pointer(&x[0])), C.uint(len(dst)), C.uint(len(x)), C.uint(len(matrix)), C.uint(kind)) == 0 {
		return errors.New("Metal command failed")
	}
	return nil
}

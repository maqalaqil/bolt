//go:build (windows || (linux && cgo)) && (amd64 || arm64)

package model

import (
	"errors"
	"strings"
	"unicode"
)

// Fixed source, geometry and memory arguments. Mesh never loads a kernel from
// a checkpoint, the network, the current directory, or a client-supplied path.
const clSource = `
#pragma OPENCL FP_CONTRACT OFF
#define GLOBAL __global
#define AS_FLOAT(x) as_float(x)
` + packedShader + `
__kernel void project(__global const uchar *w, __global const float *x,
                      __global float *y, uint width, uint kind) {
    uint lane = get_local_id(0);
    uint row = get_group_id(0);
    __local float sum[64];
    float value = 0.0f;
    for (uint col=lane; col<width; col+=64) value += weight(w,row*width+col,kind)*x[col];
    sum[lane] = value;
    for (uint count=32; count; count>>=1) {
        barrier(CLK_LOCAL_MEM_FENCE);
        if (lane<count) sum[lane] += sum[lane+count];
    }
    if (!lane) y[row] = sum[0];
}`

var (
	errNoCL  = errors.New("no usable OpenCL GPU or vendor driver")
	errCLRun = errors.New("OpenCL GPU command failed")
)

func clName(name string) string { return driverName("OpenCL", name) }

func driverName(driver, name string) string {
	name = strings.Map(func(c rune) rune {
		if !unicode.IsPrint(c) {
			return -1
		}
		return c
	}, name)
	if name == "" {
		return driver + " GPU"
	}
	return driver + " · " + name
}

//go:build (windows || (linux && cgo)) && (amd64 || arm64)

package model

import "errors"

// A single warp owns each output row. The host bounds each upload to 4 MiB,
// including any GGUF weights decoded into FP32 tiles by Stage.matvec.
// The system driver JITs only this embedded PTX, never a user-supplied module.
const cudaSource = `
.version 6.4
.target sm_75
.address_size 64

.visible .entry project(
    .param .u64 W, .param .u64 X, .param .u64 Y, .param .u32 width)
{
    .reg .pred %p;
    .reg .b32 %r<8>;
    .reg .b64 %d<7>;
    .reg .f32 %f<4>;
    ld.param.u64 %d0, [W];
    ld.param.u64 %d1, [X];
    ld.param.u64 %d2, [Y];
    ld.param.u32 %r0, [width];
    mov.u32 %r1, %ctaid.x;
    mov.u32 %r2, %tid.x;
    mov.u32 %r3, %r2;
    mov.f32 %f0, 0f00000000;
loop:
    setp.ge.u32 %p, %r3, %r0;
    @%p bra reduce;
    mad.lo.u32 %r4, %r1, %r0, %r3;
    mul.wide.u32 %d3, %r4, 4;
    mul.wide.u32 %d4, %r3, 4;
    add.u64 %d5, %d0, %d3;
    add.u64 %d6, %d1, %d4;
    ld.global.f32 %f1, [%d5];
    ld.global.f32 %f2, [%d6];
    mul.rn.f32 %f3, %f1, %f2;
    add.rn.f32 %f0, %f0, %f3;
    add.u32 %r3, %r3, 32;
    bra loop;
reduce:
    mov.u32 %r5, 16;
shuffle:
    mov.b32 %r6, %f0;
    shfl.sync.down.b32 %r7, %r6, %r5, 31, 0xffffffff;
    mov.b32 %f1, %r7;
    add.rn.f32 %f0, %f0, %f1;
    shr.u32 %r5, %r5, 1;
    setp.ne.u32 %p, %r5, 0;
    @%p bra shuffle;
    setp.ne.u32 %p, %r2, 0;
    @%p bra done;
    mul.wide.u32 %d3, %r1, 4;
    add.u64 %d5, %d2, %d3;
    st.global.f32 [%d5], %f0;
done:
    ret;
}
`

var errCUDA = errors.New("CUDA GPU command failed")

func openGPU() (*accelerator, error) {
	// Prefer direct packed projections when available. The driver API also
	// covers NVIDIA systems without an OpenCL ICD, including WSL2.
	d, err := openCLGPU()
	if err == nil {
		if d, err = testedGPU(d); err == nil {
			return d, nil
		}
	}
	if cuda := openCUDA(); cuda != nil {
		return testedGPU(cuda)
	}
	return nil, errors.Join(err, errors.New("no usable CUDA GPU or system driver"))
}

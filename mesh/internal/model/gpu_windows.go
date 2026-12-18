//go:build windows && (amd64 || arm64)

package model

import (
	"bytes"
	"syscall"
	"unsafe"
)

// Only the Windows system loader may resolve OpenCL and its dependencies.
// A driver is optional. CPU inference never loads or probes OpenCL.
type openCL struct {
	context, queue, kernel                      uintptr
	buffer, arg, enqueue, read, finish, release *syscall.Proc
}

func gpuSystemDLL(name string) *syscall.DLL {
	const system32 = 0x00000800 // LOAD_LIBRARY_SEARCH_SYSTEM32
	load := syscall.NewLazyDLL("kernel32.dll").NewProc("LoadLibraryExW")
	filename, _ := syscall.UTF16PtrFromString(name)
	handle, _, _ := load.Call(uintptr(unsafe.Pointer(filename)), 0, system32)
	if handle == 0 {
		return nil
	}
	return &syscall.DLL{Name: name, Handle: syscall.Handle(handle)}
}

func openCLGPU() (*accelerator, error) {
	lib := gpuSystemDLL("OpenCL.dll")
	if lib == nil {
		return nil, errNoCL
	}
	funcs := map[string]*syscall.Proc{}
	for _, name := range []string{"GetPlatformIDs", "GetDeviceIDs", "GetDeviceInfo", "CreateContext", "CreateCommandQueue", "CreateProgramWithSource", "BuildProgram", "CreateKernel", "CreateBuffer", "SetKernelArg", "EnqueueNDRangeKernel", "EnqueueReadBuffer", "Finish", "ReleaseMemObject", "ReleaseProgram"} {
		fn, err := lib.FindProc("cl" + name)
		if err != nil {
			return nil, errNoCL
		}
		funcs[name] = fn
	}
	cl := &openCL{buffer: funcs["CreateBuffer"], arg: funcs["SetKernelArg"], enqueue: funcs["EnqueueNDRangeKernel"], read: funcs["EnqueueReadBuffer"], finish: funcs["Finish"], release: funcs["ReleaseMemObject"]}
	var platforms [16]uintptr
	var count uint32
	status, _, _ := funcs["GetPlatformIDs"].Call(uintptr(len(platforms)), uintptr(unsafe.Pointer(&platforms[0])), uintptr(unsafe.Pointer(&count)))
	if int32(status) != 0 {
		return nil, errNoCL
	}
	var device uintptr
	for _, platform := range platforms[:min(count, uint32(len(platforms)))] {
		status, _, _ = funcs["GetDeviceIDs"].Call(platform, 4, 1, uintptr(unsafe.Pointer(&device)), 0) // CL_DEVICE_TYPE_GPU
		if int32(status) == 0 && device != 0 {
			break
		}
		device = 0
	}
	if device == 0 {
		return nil, errNoCL
	}
	var name [256]byte
	status, _, _ = funcs["GetDeviceInfo"].Call(device, 0x102b, uintptr(len(name)), uintptr(unsafe.Pointer(&name[0])), 0) // CL_DEVICE_NAME
	if int32(status) != 0 {
		return nil, errNoCL
	}
	cl.context, _, _ = funcs["CreateContext"].Call(0, 1, uintptr(unsafe.Pointer(&device)), 0, 0, 0)
	if cl.context == 0 {
		return nil, errNoCL
	}
	cl.queue, _, _ = funcs["CreateCommandQueue"].Call(cl.context, device, 0, 0)
	if cl.queue == 0 {
		return nil, errNoCL
	}
	source, _ := syscall.BytePtrFromString(clSource)
	program, _, _ := funcs["CreateProgramWithSource"].Call(cl.context, 1, uintptr(unsafe.Pointer(&source)), 0, 0)
	if program == 0 {
		return nil, errNoCL
	}
	defer funcs["ReleaseProgram"].Call(program)
	status, _, _ = funcs["BuildProgram"].Call(program, 1, uintptr(unsafe.Pointer(&device)), 0, 0, 0)
	if int32(status) != 0 {
		return nil, errNoCL
	}
	entry, _ := syscall.BytePtrFromString("project")
	cl.kernel, _, _ = funcs["CreateKernel"].Call(program, uintptr(unsafe.Pointer(entry)), 0)
	if cl.kernel == 0 {
		return nil, errNoCL
	}
	return &accelerator{name: clName(string(bytes.TrimRight(name[:], "\x00"))), run: cl.project, packed: cl.packed}, nil
}

func (cl *openCL) project(dst, matrix, x []float32) error {
	return cl.packed(dst, unsafe.Slice((*byte)(unsafe.Pointer(&matrix[0])), len(matrix)*4), x, ggF32)
}

func (cl *openCL) packed(dst []float32, matrix []byte, x []float32, kind uint32) error {
	const copyRead = (1 << 5) | (1 << 2) // CL_MEM_COPY_HOST_PTR | CL_MEM_READ_ONLY
	const writeOnly = 1 << 1
	var buf [3]uintptr
	defer func() {
		for _, b := range buf {
			if b != 0 {
				cl.release.Call(b)
			}
		}
	}()
	// The vendor copies the input synchronously. Readback below is blocking.
	buf[0], _, _ = cl.buffer.Call(cl.context, copyRead, uintptr(len(matrix)), uintptr(unsafe.Pointer(&matrix[0])), 0)
	buf[1], _, _ = cl.buffer.Call(cl.context, copyRead, uintptr(len(x)*4), uintptr(unsafe.Pointer(&x[0])), 0)
	buf[2], _, _ = cl.buffer.Call(cl.context, writeOnly, uintptr(len(dst)*4), 0, 0)
	for i, v := range buf {
		if v == 0 {
			return errCLRun
		}
		status, _, _ := cl.arg.Call(cl.kernel, uintptr(i), unsafe.Sizeof(v), uintptr(unsafe.Pointer(&buf[i])))
		if int32(status) != 0 {
			return errCLRun
		}
	}
	width := uint32(len(x))
	status, _, _ := cl.arg.Call(cl.kernel, 3, 4, uintptr(unsafe.Pointer(&width)))
	if int32(status) != 0 {
		return errCLRun
	}
	status, _, _ = cl.arg.Call(cl.kernel, 4, 4, uintptr(unsafe.Pointer(&kind)))
	if int32(status) != 0 {
		return errCLRun
	}
	local, global := uintptr(64), uintptr(64*len(dst))
	status, _, _ = cl.enqueue.Call(cl.queue, cl.kernel, 1, 0, uintptr(unsafe.Pointer(&global)), uintptr(unsafe.Pointer(&local)), 0, 0, 0)
	if int32(status) != 0 {
		return errCLRun
	}
	status, _, _ = cl.read.Call(cl.queue, buf[2], 1, 0, uintptr(len(dst)*4), uintptr(unsafe.Pointer(&dst[0])), 0, 0, 0)
	if int32(status) != 0 {
		cl.finish.Call(cl.queue)
		return errCLRun
	}
	return nil
}

//go:build windows && (amd64 || arm64)

package model

import (
	"bytes"
	"runtime"
	"syscall"
	"unsafe"
)

// The CUDA current context is thread-local. Pin each complete operation,
// restoring any previous context before handing the thread back to Go.
type cudaGPU struct {
	context, kernel                     uintptr
	mem                                 [3]uintptr
	push, pop, upload, download, launch *syscall.Proc
}

func openCUDA() (d *accelerator) {
	lib := gpuSystemDLL("nvcuda.dll")
	if lib == nil {
		return nil
	}
	defer func() {
		if d == nil {
			lib.Release()
		}
	}()
	fn := map[string]*syscall.Proc{}
	for _, name := range []string{"Init", "DeviceGet", "DeviceGetName", "DevicePrimaryCtxRetain", "DevicePrimaryCtxRelease_v2", "CtxPushCurrent_v2", "CtxPopCurrent_v2", "ModuleLoadData", "ModuleUnload", "ModuleGetFunction", "MemAlloc_v2", "MemFree_v2", "MemcpyHtoD_v2", "MemcpyDtoH_v2", "LaunchKernel"} {
		p, err := lib.FindProc("cu" + name)
		if err != nil {
			return nil
		}
		fn[name] = p
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	c := &cudaGPU{push: fn["CtxPushCurrent_v2"], pop: fn["CtxPopCurrent_v2"], upload: fn["MemcpyHtoD_v2"], download: fn["MemcpyDtoH_v2"], launch: fn["LaunchKernel"]}
	var device uint32
	var name [256]byte
	if rc, _, _ := fn["Init"].Call(0); int32(rc) != 0 {
		return nil
	}
	if rc, _, _ := fn["DeviceGet"].Call(uintptr(unsafe.Pointer(&device)), 0); int32(rc) != 0 {
		return nil
	}
	if rc, _, _ := fn["DeviceGetName"].Call(uintptr(unsafe.Pointer(&name[0])), uintptr(len(name)), uintptr(device)); int32(rc) != 0 {
		return nil
	}
	if rc, _, _ := fn["DevicePrimaryCtxRetain"].Call(uintptr(unsafe.Pointer(&c.context)), uintptr(device)); int32(rc) != 0 {
		return nil
	}
	defer func() {
		if d == nil {
			fn["DevicePrimaryCtxRelease_v2"].Call(uintptr(device))
		}
	}()
	if rc, _, _ := c.push.Call(c.context); int32(rc) != 0 {
		return nil
	}
	var module, previous uintptr
	defer func() {
		if d == nil {
			for _, m := range c.mem {
				if m != 0 {
					fn["MemFree_v2"].Call(m)
				}
			}
			if module != 0 {
				fn["ModuleUnload"].Call(module)
			}
		}
		if rc, _, _ := c.pop.Call(uintptr(unsafe.Pointer(&previous))); int32(rc) != 0 {
			d = nil
		}
	}()
	source, _ := syscall.BytePtrFromString(cudaSource)
	if rc, _, _ := fn["ModuleLoadData"].Call(uintptr(unsafe.Pointer(&module)), uintptr(unsafe.Pointer(source))); int32(rc) != 0 {
		return nil
	}
	entry, _ := syscall.BytePtrFromString("project")
	if rc, _, _ := fn["ModuleGetFunction"].Call(uintptr(unsafe.Pointer(&c.kernel)), module, uintptr(unsafe.Pointer(entry))); int32(rc) != 0 {
		return nil
	}
	for i, size := range []uintptr{4 * maxGPUFloats, 4 * 32768, 4 * maxVocab} {
		if rc, _, _ := fn["MemAlloc_v2"].Call(uintptr(unsafe.Pointer(&c.mem[i])), size); int32(rc) != 0 {
			return nil
		}
	}
	return &accelerator{name: driverName("CUDA", string(bytes.TrimRight(name[:], "\x00"))), run: c.project}
}

func (c *cudaGPU) project(dst, matrix, x []float32) (err error) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	if rc, _, _ := c.push.Call(c.context); int32(rc) != 0 {
		return errCUDA
	}
	defer func() {
		var previous uintptr
		if rc, _, _ := c.pop.Call(uintptr(unsafe.Pointer(&previous))); int32(rc) != 0 {
			err = errCUDA
		}
	}()
	if rc, _, _ := c.upload.Call(c.mem[0], uintptr(unsafe.Pointer(&matrix[0])), uintptr(len(matrix)*4)); int32(rc) != 0 {
		return errCUDA
	}
	if rc, _, _ := c.upload.Call(c.mem[1], uintptr(unsafe.Pointer(&x[0])), uintptr(len(x)*4)); int32(rc) != 0 {
		return errCUDA
	}
	width := uint32(len(x))
	args := [4]unsafe.Pointer{unsafe.Pointer(&c.mem[0]), unsafe.Pointer(&c.mem[1]), unsafe.Pointer(&c.mem[2]), unsafe.Pointer(&width)}
	if rc, _, _ := c.launch.Call(c.kernel, uintptr(len(dst)), 1, 1, 32, 1, 1, 0, 0, uintptr(unsafe.Pointer(&args[0])), 0); int32(rc) != 0 {
		return errCUDA
	}
	if rc, _, _ := c.download.Call(uintptr(unsafe.Pointer(&dst[0])), c.mem[2], uintptr(len(dst)*4)); int32(rc) != 0 {
		return errCUDA
	}
	return nil
}

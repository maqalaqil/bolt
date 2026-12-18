//go:build linux && cgo && (amd64 || arm64)

// Resolve the OpenCL 1.2 ABI from a system ICD loader so a CPU-only host
// can use the same executable without SDK headers or OpenCL installed.
#include <dlfcn.h>
#include <stddef.h>
#include <stdint.h>

typedef void *handle;
typedef int32_t status;
typedef uint32_t u32;
typedef uint64_t flags;
static status (*platforms)(u32, handle *, u32 *);
static status (*devices)(handle, flags, u32, handle *, u32 *);
static status (*deviceInfo)(handle, u32, size_t, void *, size_t *);
static handle (*newContext)(const intptr_t *, u32, const handle *, void (*)(const char *, const void *, size_t, void *), void *, status *);
static handle (*newQueue)(handle, handle, flags, status *);
static handle (*newProgram)(handle, u32, const char **, const size_t *, status *);
static status (*build)(handle, u32, const handle *, const char *, void (*)(handle, void *), void *);
static handle (*newKernel)(handle, const char *, status *);
static handle (*newBuffer)(handle, flags, size_t, void *, status *);
static status (*setArg)(handle, u32, size_t, const void *);
static status (*enqueue)(handle, handle, u32, const size_t *, const size_t *, const size_t *, u32, const handle *, handle *);
static status (*readBuffer)(handle, handle, u32, size_t, size_t, void *, u32, const handle *, handle *);
static status (*finish)(handle);
static status (*releaseBuffer)(handle);
static status (*releaseProgram)(handle);
static handle context, queue, kernel;

int mesh_cl_init(const char *source, char *name, size_t capacity) {
    const char *paths[] = {
#if defined(__aarch64__)
        "/usr/lib/aarch64-linux-gnu/libOpenCL.so.1",
#else
        "/usr/lib/x86_64-linux-gnu/libOpenCL.so.1",
#endif
        "/usr/lib64/libOpenCL.so.1", "/usr/lib/libOpenCL.so.1", NULL
    };
    void *lib = NULL;
    for (int i=0; paths[i] && !lib; i++) lib = dlopen(paths[i],RTLD_NOW|RTLD_LOCAL);
    if (!lib) return 0;
#define LOAD(api,symbol) if (!(api = dlsym(lib,#symbol))) return 0
    LOAD(platforms,clGetPlatformIDs);
    LOAD(devices,clGetDeviceIDs);
    LOAD(deviceInfo,clGetDeviceInfo);
    LOAD(newContext,clCreateContext);
    LOAD(newQueue,clCreateCommandQueue);
    LOAD(newProgram,clCreateProgramWithSource);
    LOAD(build,clBuildProgram);
    LOAD(newKernel,clCreateKernel);
    LOAD(newBuffer,clCreateBuffer);
    LOAD(setArg,clSetKernelArg);
    LOAD(enqueue,clEnqueueNDRangeKernel);
    LOAD(readBuffer,clEnqueueReadBuffer);
    LOAD(finish,clFinish);
    LOAD(releaseBuffer,clReleaseMemObject);
    LOAD(releaseProgram,clReleaseProgram);
#undef LOAD
    handle list[16], device = NULL;
    u32 count = 0;
    if (platforms(16,list,&count)) return 0;
    for (u32 i=0; i<count && i<16; i++) {
        if (!devices(list[i],4,1,&device,NULL) && device) break; // GPU only
        device = NULL;
    }
    if (!device || deviceInfo(device,0x102B,capacity,name,NULL)) return 0;
    name[capacity-1] = 0;
    context = newContext(NULL,1,&device,NULL,NULL,NULL);
    if (!context) return 0;
    queue = newQueue(context,device,0,NULL);
    if (!queue) return 0;
    handle program = newProgram(context,1,&source,NULL,NULL);
    if (!program) return 0;
    if (!build(program,1,&device,NULL,NULL,NULL)) kernel = newKernel(program,"project",NULL);
    releaseProgram(program);
    return kernel != NULL;
}

int mesh_cl_run(float *dst, const void *matrix, const float *x, u32 rows, u32 cols, u32 bytes, u32 kind) {
    // COPY_HOST_PTR consumes the Go data before returning. A blocking readback
    // completes the in-order queue before these buffers can be recycled.
    handle buf[3] = { NULL, NULL, NULL };
    size_t local = 64, global = local * rows;
    int ok = 0;
    const flags copyRead = (1<<5) | (1<<2), writeOnly = (1<<1);
    buf[0] = newBuffer(context,copyRead,bytes,(void *)matrix,NULL);
    buf[1] = newBuffer(context,copyRead,cols*4,(void *)x,NULL);
    buf[2] = newBuffer(context,writeOnly,rows*4,NULL,NULL);
    for (u32 i=0; i<3; i++)
        if (!buf[i] || setArg(kernel,i,sizeof(handle),&buf[i])) goto done;
    if (setArg(kernel,3,sizeof(cols),&cols) || setArg(kernel,4,sizeof(kind),&kind)) goto done;
    if (enqueue(queue,kernel,1,NULL,&global,&local,0,NULL,NULL)) goto done;
    if (readBuffer(queue,buf[2],1,0,rows*4,dst,0,NULL,NULL)) {
        finish(queue);
        goto done;
    }
    ok = 1;
done:
    for (u32 i=0; i<3; i++) if (buf[i]) releaseBuffer(buf[i]);
    return ok;
}

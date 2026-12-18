//go:build linux && cgo && (amd64 || arm64)

// CUDA driver API on 64-bit Linux. No SDK or runtime library is linked.
// Calls stay on one thread from push to pop, including initialization.
#include <dlfcn.h>
#include <stdint.h>
#include <stddef.h>

typedef void *handle;
typedef uint64_t deviceptr;
typedef unsigned int u32;
static int (*init)(u32);
static int (*getDevice)(int *,int);
static int (*getName)(char *,int,int);
static int (*retain)(handle *,int);
static int (*release)(int);
static int (*push)(handle);
static int (*pop)(handle *);
static int (*load)(handle *,const void *);
static int (*unload)(handle);
static int (*getKernel)(handle *,handle,const char *);
static int (*allocMem)(deviceptr *,size_t);
static int (*freeMem)(deviceptr);
static int (*upload)(deviceptr,const void *,size_t);
static int (*download)(void *,deviceptr,size_t);
static int (*launch)(handle,u32,u32,u32,u32,u32,u32,u32,handle,void **,void **);

static handle context, kernel;
static deviceptr weights, input, output;

int mesh_cuda_init(const char *source, char *name, int capacity, u32 maxBytes, u32 maxRows) {
    const char *paths[] = {
#if defined(__aarch64__)
        "/usr/lib/aarch64-linux-gnu/libcuda.so.1",
        "/usr/lib/aarch64-linux-gnu/tegra/libcuda.so.1",
#else
        "/usr/lib/x86_64-linux-gnu/libcuda.so.1",
#endif
        "/usr/lib64/libcuda.so.1", "/usr/lib/libcuda.so.1",
        "/usr/lib/wsl/lib/libcuda.so.1", NULL
    };
    void *lib = NULL;
    for (int i=0; paths[i] && !lib; i++) lib = dlopen(paths[i],RTLD_NOW|RTLD_LOCAL);
    if (!lib) return 0;
#define LOAD(api,symbol) if (!(api = dlsym(lib,#symbol))) goto failed
    LOAD(init,cuInit);
    LOAD(getDevice,cuDeviceGet);
    LOAD(getName,cuDeviceGetName);
    LOAD(retain,cuDevicePrimaryCtxRetain);
    LOAD(release,cuDevicePrimaryCtxRelease_v2);
    LOAD(push,cuCtxPushCurrent_v2);
    LOAD(pop,cuCtxPopCurrent_v2);
    LOAD(load,cuModuleLoadData);
    LOAD(unload,cuModuleUnload);
    LOAD(getKernel,cuModuleGetFunction);
    LOAD(allocMem,cuMemAlloc_v2);
    LOAD(freeMem,cuMemFree_v2);
    LOAD(upload,cuMemcpyHtoD_v2);
    LOAD(download,cuMemcpyDtoH_v2);
    LOAD(launch,cuLaunchKernel);
#undef LOAD
    int device;
    handle module = NULL, previous;
    if (init(0) || getDevice(&device,0) || getName(name,capacity,device) || retain(&context,device)) goto failed;
    name[capacity-1] = 0;
    if (!push(context)) {
        if (!load(&module,source) && !getKernel(&kernel,module,"project") &&
            !allocMem(&weights,maxBytes) && !allocMem(&input,32768*4) && !allocMem(&output,maxRows*4)) {
            return pop(&previous)==0;
        }
        if (output) freeMem(output);
        if (input) freeMem(input);
        if (weights) freeMem(weights);
        if (module) unload(module);
        pop(&previous);
    }
    release(device);
failed:
    dlclose(lib);
    return 0;
}

int mesh_cuda_run(float *dst, const float *matrix, const float *x, u32 rows, u32 cols) {
    if (push(context)) return 0;
    handle previous;
    void *args[] = {&weights, &input, &output, &cols};
    int ok = !upload(weights,matrix,(size_t)rows*cols*4) &&
             !upload(input,x,cols*4) &&
             !launch(kernel,rows,1,1,32,1,1,0,NULL,args,NULL) &&
             !download(dst,output,rows*4);
    return !pop(&previous) && ok;
}

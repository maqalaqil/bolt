//go:build darwin && cgo

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

// Metal commands are synchronous at the Go boundary. No asynchronous work
// references Go-owned memory. The per-dispatch pool releases scratch buffers.
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLComputePipelineState> pipeline;

static NSString *const source =
  @"#include <metal_stdlib>\n"
  "using namespace metal;\n"
  "kernel void project(device const float *w [[buffer(0)]],"
  " device const float *x [[buffer(1)]], device float *y [[buffer(2)]],"
  " constant uint &width [[buffer(3)]], uint lane [[thread_index_in_threadgroup]],"
  " uint row [[threadgroup_position_in_grid]]) {"
  " threadgroup float sum[64]; float value = 0.0f;"
  " for (uint col=lane; col<width; col+=64) value += w[row*width+col]*x[col];"
  " sum[lane]=value;"
  " for(uint count=32; count; count>>=1) {"
  "  threadgroup_barrier(mem_flags::mem_threadgroup);"
  "  if(lane<count) sum[lane]+=sum[lane+count];"
  " }"
  " if(!lane) y[row]=sum[0];"
  "}";

int mesh_metal_init(char *name, int capacity) {
 @autoreleasepool {
  device = MTLCreateSystemDefaultDevice();
  if (!device || ![device.name getCString:name maxLength:capacity encoding:NSUTF8StringEncoding]) return 0;
  MTLCompileOptions *options = [[MTLCompileOptions alloc] init];
  #if __MAC_OS_X_VERSION_MAX_ALLOWED >= 150000
  if (@available(macOS 15.0, *)) { options.mathMode = MTLMathModeSafe; }
  else
  #endif
  #pragma clang diagnostic push
  #pragma clang diagnostic ignored "-Wdeprecated-declarations"
  { options.fastMathEnabled = NO; }
  #pragma clang diagnostic pop
  id<MTLLibrary> lib = [device newLibraryWithSource:source options:options error:NULL];
  id<MTLFunction> fn = [lib newFunctionWithName:@"project"];
  if (fn) pipeline = [device newComputePipelineStateWithFunction:fn error:NULL];
  queue = [device newCommandQueue];
  [fn release]; [lib release]; [options release];
  return queue && pipeline && pipeline.maxTotalThreadsPerThreadgroup >= 64;
 }
}

int mesh_metal_run(float *dst, const float *matrix, const float *x, unsigned int rows, unsigned int cols) {
 @autoreleasepool {
  id<MTLBuffer> weights = [[device newBufferWithBytes:matrix length:(NSUInteger)rows*cols*4 options:MTLResourceStorageModeShared] autorelease];
  id<MTLBuffer> input = [[device newBufferWithBytes:x length:cols*4 options:MTLResourceStorageModeShared] autorelease];
  id<MTLBuffer> output = [[device newBufferWithLength:rows*4 options:MTLResourceStorageModeShared] autorelease];
  if (!weights || !input || !output) return 0;
  id<MTLCommandBuffer> cmd = [queue commandBuffer];
  id<MTLComputeCommandEncoder> encoder = [cmd computeCommandEncoder];
  if (!encoder) return 0;
  [encoder setComputePipelineState:pipeline];
  [encoder setBuffer:weights offset:0 atIndex:0];
  [encoder setBuffer:input offset:0 atIndex:1];
  [encoder setBuffer:output offset:0 atIndex:2];
  [encoder setBytes:&cols length:sizeof(cols) atIndex:3];
  [encoder dispatchThreadgroups:MTLSizeMake(rows,1,1) threadsPerThreadgroup:MTLSizeMake(64,1,1)];
  [encoder endEncoding];
  [cmd commit];
  [cmd waitUntilCompleted];
  if (cmd.status != MTLCommandBufferStatusCompleted) return 0;
  memcpy(dst,output.contents,rows*4);
  return 1;
 }
}

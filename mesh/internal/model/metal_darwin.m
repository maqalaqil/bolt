//go:build darwin && cgo

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

// Metal commands are synchronous at the Go boundary. No asynchronous work
// references Go-owned memory. The Go queue serializes reuse of fixed staging buffers.
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLComputePipelineState> pipeline;

static id<MTLBuffer> weights, input, output;

int mesh_metal_init(const char *shader, char *name, int capacity, unsigned int maxBytes, unsigned int maxRows) {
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
  id<MTLLibrary> lib = [device newLibraryWithSource:[NSString stringWithUTF8String:shader] options:options error:NULL];
  id<MTLFunction> fn = [lib newFunctionWithName:@"project"];
  if (fn) pipeline = [device newComputePipelineStateWithFunction:fn error:NULL];
  queue = [device newCommandQueue];
  [fn release]; [lib release]; [options release];
  if (!queue || !pipeline || pipeline.maxTotalThreadsPerThreadgroup < 64) return 0;
  weights = [device newBufferWithLength:maxBytes options:MTLResourceStorageModeShared];
  input = [device newBufferWithLength:32768*4 options:MTLResourceStorageModeShared];
  output = [device newBufferWithLength:maxRows*4 options:MTLResourceStorageModeShared];
  return weights && input && output;
 }
}

int mesh_metal_run(float *dst, const void *matrix, const float *x, unsigned int rows, unsigned int cols, unsigned int bytes, unsigned int kind) {
 @autoreleasepool {
  if (bytes > weights.length || cols > input.length/4 || rows > output.length/4) return 0;
  memcpy(weights.contents,matrix,bytes);
  memcpy(input.contents,x,cols*4);
  id<MTLCommandBuffer> cmd = [queue commandBuffer];
  id<MTLComputeCommandEncoder> encoder = [cmd computeCommandEncoder];
  if (!encoder) return 0;
  [encoder setComputePipelineState:pipeline];
  [encoder setBuffer:weights offset:0 atIndex:0];
  [encoder setBuffer:input offset:0 atIndex:1];
  [encoder setBuffer:output offset:0 atIndex:2];
  [encoder setBytes:&cols length:sizeof(cols) atIndex:3];
  [encoder setBytes:&kind length:sizeof(kind) atIndex:4];
  [encoder dispatchThreadgroups:MTLSizeMake(rows,1,1) threadsPerThreadgroup:MTLSizeMake(64,1,1)];
  [encoder endEncoding];
  [cmd commit];
  [cmd waitUntilCompleted];
  if (cmd.status != MTLCommandBufferStatusCompleted) return 0;
  memcpy(dst,output.contents,rows*4);
  return 1;
 }
}

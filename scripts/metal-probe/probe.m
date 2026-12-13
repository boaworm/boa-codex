// probe.m — does this process get the GPU? The check for Codex's `sandbox_gpu = ["metal"]`.
//
// Build:  clang -fobjc-arc -framework Metal -framework Foundation probe.m -o probe
// Run:    use check.sh next to this file: it builds the probe and runs it plain, then under
//         the sandbox with and without `--sandbox-gpu metal`.
//
// It does the four things a GPU command needs, in the order Metal asks for them, and names the
// step that stopped it, so a half-open policy is not mistaken for a working one:
//
//   step 1  MTLCreateSystemDefaultDevice        the GPU driver user client    (iokit-open)
//   step 2  newLibraryWithSource:               the Metal shader compiler     (mach-lookup)
//   step 3  newComputePipelineStateWithFunction the kernel, on the device     (iokit-open)
//   step 4  newBuffer + command queue + dispatch GPU memory and a queue       (iokit-open)
//
// The exit code is 0 only when the kernel ran and the buffer holds the numbers it should. Any
// other code names the step, which is also what to look for in the sandbox denial log.
//
// Nothing here is written by the policy: no file outside the binary is read, no display, no
// window server, no camera. The kernel source is a string literal for the same reason.

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

enum {
    ProbeOK = 0,
    ProbeNoDevice = 2,
    ProbeCompileFailed = 3,
    ProbePipelineFailed = 4,
    ProbeBufferFailed = 5,
    ProbeRunFailed = 6,
    ProbeWrongResult = 7,
};

/// Print the step that stopped the probe and where the answer to it lives.
static void Fail(int step, NSString *reason) {
    NSString *line = [NSString stringWithFormat:@"step %d/4 FAIL  %@", step, reason];
    fprintf(stderr, "%s\n", line.UTF8String);
    fprintf(stderr,
            "hint: under a sandbox this is a missing rule. The denial line names the IOKit class\n"
            "      or Mach service to add; check.sh shows how to read it. Without a sandbox\n"
            "      this is not a policy question: the step just does not work on this Mac.\n");
}

/// An NSError, or what Metal left in its place.
static NSString *Reason(NSError *error, NSString *fallback) {
    return error != nil ? [error localizedDescription] : fallback;
}

int main(void) {
    @autoreleasepool {
        // step 1 — the device. This is the one that fails today: the base Seatbelt policy
        // allows one IOKit class, RootDomainUserClient, and Metal opens the GPU's own.
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (device == nil) {
            Fail(1, @"MTLCreateSystemDefaultDevice returned nil: no GPU user client, or no GPU");
            return ProbeNoDevice;
        }
        printf("step 1/4 ok    device: %s\n", [[device name] UTF8String]);

        // step 2 — a kernel from source, so no file has to be readable inside the sandbox.
        NSString *source = @"kernel void probe(device float *values [[buffer(0)]],"
                           @" uint index [[thread_position_in_grid]]) {"
                           @" values[index] = values[index] * 2.0 + 1.0;"
                           @" }";
        NSError *error = nil;
        id<MTLLibrary> library = [device newLibraryWithSource:source options:nil error:&error];
        if (library == nil) {
            Fail(2, Reason(error, @"newLibraryWithSource: returned nil"));
            return ProbeCompileFailed;
        }
        printf("step 2/4 ok    compiled a compute kernel from MSL source\n");

        // step 3 — the pipeline state for that kernel.
        id<MTLFunction> function = [library newFunctionWithName:@"probe"];
        if (function == nil) {
            Fail(3, @"the library holds no function named \"probe\"");
            return ProbePipelineFailed;
        }
        error = nil;
        id<MTLComputePipelineState> pipeline =
            [device newComputePipelineStateWithFunction:function error:&error];
        if (pipeline == nil) {
            Fail(3, Reason(error, @"newComputePipelineStateWithFunction: returned nil"));
            return ProbePipelineFailed;
        }
        printf("step 3/4 ok    compute pipeline state created\n");

        // step 4 — GPU memory, a command queue, and the numbers back.
        enum { Count = 4 };
        id<MTLCommandQueue> queue = [device newCommandQueue];
        id<MTLBuffer> buffer = [device newBufferWithLength:Count * sizeof(float)
                                                  options:MTLResourceStorageModeShared];
        if (queue == nil || buffer == nil) {
            Fail(4, @"newCommandQueue or newBufferWithLength: returned nil");
            return ProbeBufferFailed;
        }
        float *values = (float *)[buffer contents];
        for (int index = 0; index < Count; index++) {
            values[index] = (float)index;
        }
        id<MTLCommandBuffer> commands = [queue commandBuffer];
        id<MTLComputeCommandEncoder> encoder = [commands computeCommandEncoder];
        if (commands == nil || encoder == nil) {
            Fail(4, @"no command buffer or no compute command encoder");
            return ProbeRunFailed;
        }
        [encoder setComputePipelineState:pipeline];
        [encoder setBuffer:buffer offset:0 atIndex:0];
        [encoder dispatchThreads:MTLSizeMake(Count, 1, 1)
           threadsPerThreadgroup:MTLSizeMake(Count, 1, 1)];
        [encoder endEncoding];
        [commands commit];
        [commands waitUntilCompleted];
        if ([commands status] != MTLCommandBufferStatusCompleted) {
            NSString *detail = [NSString stringWithFormat:@"command buffer status %ld: %@",
                                (long)[commands status],
                                Reason([commands error], @"no error recorded")];
            Fail(4, detail);
            return ProbeRunFailed;
        }
        for (int index = 0; index < Count; index++) {
            float expected = (float)index * 2.0 + 1.0;
            if (values[index] != expected) {
                NSString *detail = [NSString stringWithFormat:
                                        @"value %d is %g, expected %g: the kernel did not run",
                                    index, values[index], expected];
                Fail(4, detail);
                return ProbeWrongResult;
            }
        }
        printf("step 4/4 ok    kernel ran: 0 1 2 3 became 1 3 5 7\n");
        printf("PASS  Metal works in this process.\n");
        return ProbeOK;
    }
}

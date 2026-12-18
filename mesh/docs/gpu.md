# Share GPU compute with Bolt Mesh

Use a GPU on this device or let a paired machine run a model for you. A worker can also handle one stage of a [split model](sharding.md). The owner enables acceleration on the worker. Mesh never gives peers access to the graphics driver, raw device memory, or arbitrary kernels.

## Start with one device

GPU use is off by default. Probe the device in Bolt Desktop or run the bundled Mesh helper from a terminal. The commands below use `bolt-mesh` as shorthand for the helper path.

```sh
bolt-mesh gpu
printf 'Once upon a time' | bolt-mesh generate --gpu --tokens 8
```

The probe compiles a built-in projection kernel and checks the result of a small matrix calculation. Backends with direct GGUF decoding also run a Q6_K known-answer check. It returns JSON with `available`, `name` and `error`. It starts no listener and does not enable sharing.

| Platform | Requirements |
| --- | --- |
| macOS | A Metal-capable default GPU and the system Metal compiler. |
| Linux x86-64 or ARM64 | A system OpenCL 1.2 loader with a GPU driver and compiler, or the NVIDIA system driver with CUDA support. |
| Windows x64 or ARM64 | A system GPU driver exposing OpenCL 1.2 or NVIDIA CUDA. Driver availability depends on the hardware and architecture. |

On Linux and Windows, Mesh first tries the first GPU reported by an OpenCL platform so it can decode packed GGUF weights on the device. This includes AMD systems with a working GPU OpenCL driver. A CPU-only OpenCL platform is insufficient. If initialization or the probe fails, Mesh tries NVIDIA CUDA device 0 using the built-in PTX kernel for compute capability 7.5 or later. The CUDA Toolkit is unnecessary. The probe reports which backend passed. A failed inference does not trigger a backend switch.

Linux looks for `libOpenCL.so.1` or `libcuda.so.1` in architecture-specific system library directories, `/usr/lib64` and `/usr/lib`. CUDA also checks the system Tegra or WSL driver location when applicable. Windows requests `OpenCL.dll` or `nvcuda.dll` through the System32 loader. No peer can supply a library path or kernel. GPU access may be unavailable inside a VM or on a headless host. Mesh relies on the host graphics driver and requires no external model server.

## Let a trusted device use this GPU

1. [Pair the machines](pairing.md) and compare the complete certificate fingerprints using an independent trusted channel.
2. On the worker, grant `infer` for whole-model requests, `shard` for participating in split inference, or both. Add `status` to allow inspection and group routing. The worker's GPU choice applies to **all** callers already granted those operations. Review those permissions before enabling a GPU. No job or cache permissions are needed.
3. Start sharing with GPU enabled. For the terminal example below, replace the example address with the worker's private address.

```sh
bolt-mesh serve --listen 192.168.1.20:9443 --share stories --gpu
```

On the controller, substitute the names of your paired workers. The first command checks capacity. The next runs a whole model on a remote GPU, even if the controller lacks a GPU. The last splits the model across this device and two workers, requiring GPU acceleration on every stage.

```sh
bolt-mesh status --on studio,lab
printf 'Once upon a time' | bolt-mesh generate --on studio --gpu
printf 'Once upon a time' | bolt-mesh generate --split studio,lab --gpu
```

The same `--gpu` requirement applies to the local API. GPU-required requests fail if a required stage cannot accelerate. A routing group can try another selected GPU worker. There is no automatic switch to CPU. Without the flag, a controller allows workers to use their configured hardware. Avoid sending sensitive prompts to untrusted machines. Activations can reveal prompt content.

Stop sharing from Desktop or stop the terminal worker with Ctrl+C. Restart without GPU acceleration to offer CPU inference. Pairing and cached models persist. Revoking a peer prevents future requests. It cannot remove previously delivered data.

## Capacity and limitations

Each GPU handles matrix-vector projections for its own layers. Metal and OpenCL unpack supported [GGUF](inference.md) weights while multiplying, including F16, BF16, Q4_0, Q4_1, Q5_0, Q5_1, Q8_0, Q4_K, Q5_K and Q6_K. CUDA unpacks bounded tiles on the host before uploading them. All three backends accumulate in FP32. Different workers can use different backends in the same split.

Attention, tokenization, sampling and sequence storage use the CPU and host memory. Each process serializes GPU dispatches and uploads at most 4 MiB of matrix data at a time, plus input and output vectors. The driver manages its own allocations outside the host memory budget. These limits apply per process. Other applications can use the same device. Cancellation is checked while waiting for the queue and between dispatches. An already submitted driver command must finish.

This mode does not pool VRAM, attach a GPU to a container, support training, or eliminate the local checkpoint requirement. Setup, transfer and network costs can exceed the CPU computation time, particularly for the tiny demonstration model. Floating-point rounding can change generated text across backends. Test your own model before choosing a route.

For a hardware test from the Mesh source directory, run `BOLT_MESH_TEST_GPU=1 go test -count=1 -run TestGPU -v ./internal/model`. This requires a working GPU. On macOS and Linux, build with cgo enabled and the native C compiler. The Windows backend calls the system driver directly.

To check a real model against the reference token IDs, set `BOLT_MESH_TEST_QWEN_GGUF` to the local path of Qwen2.5-0.5B-Instruct Q4_K_M and run `BOLT_MESH_TEST_GPU=1 go test -count=1 -run TestQwenReference -v ./internal/model`. This test uses your local file and never downloads a model.

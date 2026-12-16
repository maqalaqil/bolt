// Only QuickJS evaluates agent code. The worker has no engine configuration.
// One synchronous mailbox keeps engine operations ordered, including writes.
import { parentPort, workerData } from 'node:worker_threads';
import { newQuickJSWASMModuleFromVariant } from 'quickjs-emscripten-core';
import variant from '@jitl/quickjs-singlefile-cjs-release-sync';

async function main() {
  const { code, catalog, search, mailbox, deadline } = workerData;
  const state = new Int32Array(mailbox, 0, 1);
  const bytes = new Uint8Array(mailbox, 4);
  const vm = (await newQuickJSWASMModuleFromVariant(variant)).newContext();
  vm.runtime.setMemoryLimit(16 * 1024 * 1024);
  vm.runtime.setMaxStackSize(512 * 1024);
  vm.runtime.setInterruptHandler(() => Date.now() > deadline);

  function bridge(handle) {
    const request = vm.getString(handle);
    if (Buffer.byteLength(request) > 65536) return vm.newString('{"error":"Arguments exceed 64 KiB"}');
    Atomics.store(state, 0, 0);
    parentPort.postMessage({ request });
    Atomics.wait(state, 0, 0, Math.max(0, deadline - Date.now()));
    const length = Atomics.load(state, 0);
    return vm.newString(length ? new TextDecoder().decode(bytes.subarray(0, length))
      : '{"error":"Engine deadline exceeded"}');
  }

  try {
    if (!search) {
      const call = vm.newFunction('call', bridge);
      vm.setProp(vm.global, '__call', call);
      call.dispose();
    }
    // Generate bindings only from the server's catalog. A forged request must
    // still pass the same host-side name, permission and argument checks.
    const init = search ? 'const catalog = ' + JSON.stringify(catalog) : `
      const bolt = ((invoke) => {
        delete globalThis.__call;
        const bolt = Object.create(null);
        for (const path of ${JSON.stringify(catalog.map(op => op.name))}) {
          const [group, method] = path.split('.');
          bolt[group] ??= Object.create(null);
          bolt[group][method] = async (args = {}) => {
            const reply = JSON.parse(invoke(JSON.stringify({path, args})));
            if (reply.error) throw new Error(reply.error);
            return reply.value;
          };
        }
        return bolt;
      })(__call)`;
    const source = `"use strict"; ${init};
      (async () => {
        const value = await (\n${code}\n)();
        if (value === undefined) throw new Error("Return a JSON value from the function");
        return JSON.stringify(value);
      })()`;
    const promise = vm.unwrapResult(vm.evalCode(source, 'bolt.js', { type: 'global' }));
    vm.unwrapResult(vm.runtime.executePendingJobs());
    const result = vm.unwrapResult(vm.getPromiseState(promise));
    if (vm.typeof(result) !== 'string') throw new Error('Expected a JSON result');
    const text = vm.getString(result);
    if (Buffer.byteLength(text) > 65536) throw new Error('Result exceeds 64 KiB. Filter or summarize it.');
    parentPort.postMessage({ text });
  } catch (error) {
    parentPort.postMessage({ error: String(error?.message ?? error).slice(0, 2000) });
  }
  // The entire one-shot worker and its WASM heap are discarded by the parent.
}

main().catch(error => parentPort.postMessage({ error: String(error.message) }));

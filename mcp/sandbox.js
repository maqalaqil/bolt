import { Worker } from 'node:worker_threads';

export function evaluate({ code, search, catalog, invoke, signal, timeout = 15000 }) {
  if (Buffer.byteLength(code) > 16384) throw new Error('Code exceeds 16 KiB');
  signal.throwIfAborted();
  const mailbox = new SharedArrayBuffer(1024 * 1024 + 4);
  const state = new Int32Array(mailbox, 0, 1);
  const controller = new AbortController();
  const bundled = typeof BOLT_WORKER_SOURCE === 'string';
  const worker = new Worker(bundled ? BOLT_WORKER_SOURCE : new URL('./worker.js', import.meta.url), {
    eval: bundled,
    workerData: { code, search, catalog, mailbox, deadline: Date.now() + timeout },
    env: {}, execArgv: [], stdout: true, stderr: true,
    resourceLimits: { maxOldGenerationSizeMb: 64, stackSizeMb: 4 }
  });
  return new Promise((resolve, reject) => {
    let calls = 0;
    const abort = () => finish(new Error('Cancelled'));
    const timer = setTimeout(() => finish(new Error('Code Mode deadline exceeded')), timeout);
    function finish(error, text) {
      if (controller.signal.aborted) return;
      controller.abort();
      clearTimeout(timer);
      signal.removeEventListener('abort', abort);
      void worker.terminate();
      if (error) reject(error);
      else resolve(text);
    }
    signal.addEventListener('abort', abort, { once: true });
    worker.once('error', finish);
    worker.once('exit', () => finish(new Error('Code Mode worker stopped')));
    worker.on('message', async message => {
      if (controller.signal.aborted) return;
      if ('text' in message) return finish(null, message.text);
      if ('error' in message) return finish(new Error(message.error));
      if (search || ++calls > 32) return finish(new Error('Operation limit exceeded'));
      let response;
      try {
        const { path, args } = JSON.parse(message.request);
        const value = await invoke(path, args, controller.signal);
        response = JSON.stringify({ value });
        if (Buffer.byteLength(response) > mailbox.byteLength - 4) throw new Error('Engine response exceeds 1 MiB');
      } catch (error) {
        response = JSON.stringify({ error: String(error.message).slice(0, 2000) || 'Operation failed' });
      }
      if (controller.signal.aborted) return;
      const count = Buffer.from(mailbox, 4).write(response);
      Atomics.store(state, 0, count);
      Atomics.notify(state, 0);
    });
  });
}

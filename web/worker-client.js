/** Patch to a file handle using a dedicated worker and OPFS staging.
 * The supplied output handle may be user-selected or OPFS. Cancellation is
 * cooperative between asynchronous steps; synchronous WASM apply finishes
 * before the worker can receive cancellation. Verified parts remain cached.
 */
export function applyRouteFileInWorker(entry, options) {
  const { oldFile = null, outputFile, signal, onStage, onProgress,
          workerUrl = new URL("./patch-worker.js", import.meta.url), ...settings } = options;
  signal?.throwIfAborted();
  if (!outputFile?.createWritable) throw new Error("outputFile must be a writable file handle");
  // Resolve relative caller URLs here, before crossing the worker boundary.
  for (const key of ["wasmUrl", "baseUrl", "oldUrl"]) {
    if (settings[key]) settings[key] = new URL(settings[key], globalThis.location?.href ?? import.meta.url).href;
  }
  return new Promise((resolve, reject) => {
    const worker = new Worker(workerUrl, { type: "module" });
    let settled = false;
    let callbackError = null;
    let cancelTimer = null;
    const cancel = () => worker.postMessage({ type: "cancel" });
    const finish = (error, result) => {
      if (settled) return;
      settled = true;
      if (cancelTimer !== null) clearTimeout(cancelTimer);
      signal?.removeEventListener("abort", cancel);
      worker.terminate();
      if (error) reject(error); else resolve(result);
    };
    const abortFromCallback = (error) => {
      if (callbackError) return;
      callbackError = error;
      cancel();
      cancelTimer = setTimeout(() => finish(callbackError), 5000);
      cancelTimer.unref?.();
    };
    worker.onerror = event => finish(callbackError ?? new Error(event.message));
    worker.onmessage = ({ data }) => {
      if (data.type === "done") {
        finish(callbackError, callbackError ? undefined : data.result);
        return;
      }
      if (data.type === "error") {
        if (callbackError) { finish(callbackError); return; }
        const error = new Error(data.message); error.name = data.name;
        finish(error);
        return;
      }
      if (callbackError) return;
      try {
        if (data.type === "stage") onStage?.(data.stage);
        else if (data.type === "progress") onProgress?.(data.progress);
      } catch (error) { abortFromCallback(error); }
    };
    signal?.addEventListener("abort", cancel, { once: true });
    try { worker.postMessage({ type: "apply", entry, oldFile, outputFile, options: settings }); }
    catch (error) { finish(error); }
  });
}

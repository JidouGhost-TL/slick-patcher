import { createPatcher, applyRouteFileToWritable, blobReader } from "./slick-patch.js";
let control;
self.onmessage = async ({ data }) => {
  if (data.type === "cancel") { control?.abort(); return; }
  if (data.type !== "apply" || control) return;
  control = new AbortController();
  let writable;
  try {
    const { entry, oldFile, outputFile, options } = data;
    const patcher = await createPatcher({ wasmUrl: options.wasmUrl });
    control.signal.throwIfAborted();
    writable = await outputFile.createWritable();
    const result = await applyRouteFileToWritable(patcher, entry, writable, {
      ...options, signal: control.signal,
      oldReader: oldFile ? blobReader(oldFile) : null,
      onStage: stage => self.postMessage({ type: "stage", stage }),
      onProgress: progress => self.postMessage({ type: "progress", progress }),
    });
    self.postMessage({ type: "done", result });
  } catch (error) {
    if (writable) await writable.abort(error).catch(() => {});
    self.postMessage({ type: "error", name: error.name, message: error.message });
  } finally { control = null; }
};

import { createPatcher, applyRouteFile, applyRouteFileToWritable, spillPartsToOpfs,
         blobReader, memoryReader } from '../slick-patch.js';
const assert = (value, message) => { if (!value) throw new Error(message); };
async function rejects(action, pattern) {
  try { await action(); } catch (error) { assert(pattern.test(error.message), error.message); return; }
  throw new Error('expected rejection');
}
self.onmessage = async ({ data: scenario }) => {
  let dir;
  try {
    const root = await navigator.storage.getDirectory();
    const name = `test-${crypto.randomUUID()}`;
    dir = await root.getDirectoryHandle(name, { create: true });
    const entry = await (await fetch('/fixtures/entry.json')).json();
    const old = await (await fetch('/fixtures/old')).blob();
    const patcher = await createPatcher();
    const base = { opfsDir: dir, oldReader: blobReader(old), baseUrl: '/fixtures/', memoryBudgetBytes: 16 * 1024 };
    if (scenario === 'sources') {
      const out = await applyRouteFile(patcher, entry, { ...base, oldReader: null });
      assert(out.length === entry.output_bytes, 'source spill failed');
      for await (const key of dir.keys()) assert(!/^slick-(source|diff)-/.test(key), 'source or diff leaked');
    } else if (scenario === 'bounded') {
      const out = await applyRouteFile(patcher, entry, base);
      assert(out.length === entry.output_bytes, 'wrong output length');
      const digest = await crypto.subtle.digest('SHA-256', out);
      assert(Array.from(new Uint8Array(digest), x => x.toString(16).padStart(2, '0')).join('') === entry.to_sha256, 'bad hash');
      for await (const key of dir.keys()) assert(!key.startsWith('slick-diff-'), 'temporary diff leaked');
    } else if (scenario === 'writers') {
      const raw = new Uint8Array(await (await fetch('/fixtures/diff')).arrayBuffer());
      const oldBytes = new Uint8Array(await old.arrayBuffer());
      await rejects(() => patcher.applyStream({ old: memoryReader(oldBytes), diff: memoryReader(raw),
        newSize: entry.output_bytes, writer: { async write() { throw new Error('write failed'); } } }), /async writer refused/);
      const output = await dir.getFileHandle('output', { create: true });
      await applyRouteFileToWritable(patcher, entry, await output.createWritable(), base);
      assert((await output.getFile()).size === entry.output_bytes, 'async output missing');
      let aborted = false;
      await rejects(() => applyRouteFileToWritable(patcher, entry, {
        async write() { throw new Error('disk failed'); }, async close() { throw new Error('must not close'); },
        async abort() { aborted = true; },
      }, base), /disk failed/);
      assert(aborted, 'failed destination not aborted');
      let writes = 0;
      await rejects(() => applyRouteFileToWritable(patcher, { ...entry, to_sha256: 'bad' }, {
        async write() { writes++; }, async close() {}, async abort() {},
      }, base), /output sha mismatch/);
      assert(writes === 0, 'unverified output escaped');
      for await (const key of dir.keys()) assert(!/^slick-(output|diff)-/.test(key), 'staging leaked');
    } else if (scenario === 'resume') {
      const first = await dir.getFileHandle('joined', { create: true });
      const sink = await first.createWritable(); await sink.write('previous'); await sink.close();
      const downloads = [];
      const fetchBytes = async url => {
        downloads.push(url);
        return new Uint8Array(await (await fetch(url)).arrayBuffer());
      };
      await rejects(() => spillPartsToOpfs(dir, 'joined', entry.parts, async url => {
        if (!url.endsWith(entry.parts[0].name)) throw new Error('offline');
        return fetchBytes(url);
      }, '/fixtures/'), /offline/);
      assert(await (await first.getFile()).text() === 'previous', 'failed download replaced prior data');
      downloads.length = 0;
      const reader = await spillPartsToOpfs(dir, 'joined', entry.parts, fetchBytes, '/fixtures/');
      assert(!downloads.some(url => url.endsWith(entry.parts[0].name)), 'verified part fetched twice');
      const size = reader.size; reader.close(); reader.close();
      const reopened = await first.createSyncAccessHandle(); reopened.close();
      assert(size === entry.parts.reduce((n, p) => n + p.bytes, 0), 'joined length wrong');
      const corrupt = await dir.getFileHandle(`slick-part-${entry.parts[0].sha256}-${entry.parts[0].bytes}`);
      const bad = await corrupt.createWritable(); await bad.write(new Uint8Array(entry.parts[0].bytes)); await bad.close();
      downloads.length = 0;
      const repaired = await spillPartsToOpfs(dir, 'joined', entry.parts, fetchBytes, '/fixtures/'); repaired.close();
      assert(downloads.length === 1 && downloads[0].endsWith(entry.parts[0].name), 'cache was not repaired');
    } else if (scenario === 'cancel') {
      const control = new AbortController();
      await rejects(() => applyRouteFile(patcher, entry, { ...base, signal: control.signal,
        onProgress: p => { if (p.stage === 'download') control.abort(); } }), /abort/i);
      for await (const key of dir.keys()) assert(!key.startsWith('slick-diff-'), 'cancelled diff leaked');
    }
    await root.removeEntry(name, { recursive: true });
    self.postMessage({ ok: true });
  } catch (error) { self.postMessage({ ok: false, error: error.stack }); }
};

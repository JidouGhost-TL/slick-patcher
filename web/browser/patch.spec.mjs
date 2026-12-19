import { test, expect } from '@playwright/test';
for (const scenario of ['bounded', 'sources', 'writers', 'resume', 'cancel']) {
  test(`real Worker and OPFS: ${scenario}`, async ({ page }) => {
    await page.goto('/');
    const result = await page.evaluate(scenario => new Promise((resolve, reject) => {
      const worker = new Worker('/web/browser/worker.mjs', { type: 'module' });
      worker.onerror = event => { worker.terminate(); reject(new Error(event.message)); };
      worker.onmessage = ({ data }) => { worker.terminate(); resolve(data); };
      worker.postMessage(scenario);
    }), scenario);
    expect(result, result.error).toEqual({ ok: true });
  });
}
test('packaged worker client patches a transferred file handle', async ({ page }) => {
  await page.goto('/');
  const result = await page.evaluate(async () => {
    const { applyRouteFileInWorker } = await import('/web/worker-client.js');
    const entry = await (await fetch('/fixtures/entry.json')).json();
    const oldFile = await (await fetch('/fixtures/old')).blob();
    const dir = await navigator.storage.getDirectory();
    const name = `client-${crypto.randomUUID()}`;
    const outputFile = await dir.getFileHandle(name, { create: true });
    try {
      const report = await applyRouteFileInWorker(entry, { oldFile, outputFile,
        baseUrl: '/fixtures/', memoryBudgetBytes: 16 * 1024 });
      return { report, size: (await outputFile.getFile()).size, expected: entry.to_sha256 };
    } finally { await dir.removeEntry(name); }
  });
  expect(result.report.sha256).toBe(result.expected);
  expect(result.size).toBe(result.report.bytesWritten);
});

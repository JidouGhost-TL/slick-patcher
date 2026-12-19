// Run after building WASM. The package ships the exact JS/WASM pair it hashes.
import fs from "node:fs/promises";
import crypto from "node:crypto";
const root = new URL("../", import.meta.url);
const pkg = JSON.parse(await fs.readFile(new URL("package.json", root), "utf8"));
const artifacts = {};
for (const name of ["web/slick-patch.js", "web/slick-patch.d.ts", "web/worker-client.js",
                    "web/worker-client.d.ts", "web/patch-worker.js", "dist/hpatch.wasm"]) {
  const data = await fs.readFile(new URL(name, root));
  artifacts[name] = { bytes: data.length,
    sha256: crypto.createHash("sha256").update(data).digest("hex") };
}
await fs.writeFile(new URL("dist/release.json", root), JSON.stringify({
  schema: "slick-patcher-release/v1", version: pkg.version,
  hdiff: "5.1.3", zstd: "1.5.7", artifacts,
}, null, 2) + "\n");

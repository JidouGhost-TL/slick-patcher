export interface Reader { size: number; pread(offset: number, length: number): Uint8Array; bytes?: Uint8Array; close?(): void }
/** WASM callbacks are synchronous. Use applyRouteFileToWritable for async sinks. */
export interface Writer { write(chunk: Uint8Array): void; result?(): Uint8Array }
export interface AsyncWritable { write(chunk: Uint8Array): Promise<void>; close(): Promise<void>; abort(reason?: unknown): Promise<void> }
export interface Part { name: string; bytes: number; sha256: string }
export interface RouteEntry { path: string; from_sha256: string | null; from_bytes?: number; to_sha256: string; output_bytes: number; parts: Part[] }
export interface Progress { stage: string; name: string; bytes: number; total: number }
export interface DownloadOptions { signal?: AbortSignal; memoryBudgetBytes?: number; resume?: boolean; onProgress?: (progress: Progress) => void }
export type FetchBytes = (url: string, options?: { signal?: AbortSignal }) => Promise<Uint8Array>;
export interface ApplyOptions extends DownloadOptions {
  baseUrl?: string; oldPath?: string; oldUrl?: string; fetchBytes?: FetchBytes;
  oldReader?: Reader; diffReader?: Reader; writer?: Writer; stream?: boolean;
  opfsDir?: FileSystemDirectoryHandle; downloadConcurrency?: number; onStage?: (stage: string) => void;
}
export interface ApplyReport { bytesWritten: number; sha256: string }
export interface StreamingHash { update(bytes: Uint8Array): void; hex(): string }
export interface Patcher {
  createStreamingHash(): StreamingHash;
  apply(old: Uint8Array, diff: Uint8Array, onStage?: (stage: string) => void, expectedSize?: number | null): Uint8Array;
  applyStream(options: { old: Reader; diff: Reader; writer: Writer; newSize: number; onStage?: (stage: string) => void }): Promise<{ bytesWritten: number; outSha256: string; liveHash: boolean }>;
}
export const STREAM_HASH_THRESHOLD: number;
export function createSha256(): StreamingHash;
export function createPatcher(options?: { wasmUrl?: string | URL; wasmBytes?: Uint8Array | ArrayBuffer }): Promise<Patcher>;
export function memoryReader(bytes: Uint8Array): Reader;
export function partsReader(parts: Uint8Array[]): Reader;
export function blobReader(blob: Blob): Reader;
// Sync access handles are Worker-only and not declared in TypeScript's DOM lib.
export interface SyncAccessHandle { getSize(): number; read(data: Uint8Array, options: { at: number }): number; close(): void }
export function opfsReader(handle: SyncAccessHandle): Reader & { close(): void };
export function collectWriter(expectedSize?: number | null): Writer & { result(): Uint8Array };
export function spillPartsToOpfs(dir: FileSystemDirectoryHandle, fileName: string, parts: Part[], fetchBytes?: FetchBytes | null, baseUrl?: string, options?: DownloadOptions): Promise<Reader & { close(): void }>;
export function applyRouteFile(patcher: Patcher, entry: RouteEntry, options?: ApplyOptions): Promise<Uint8Array | ApplyReport>;
export function applyRouteFileToWritable(patcher: Patcher, entry: RouteEntry, writable: AsyncWritable, options?: Omit<ApplyOptions, 'writer' | 'stream'>): Promise<ApplyReport>;

export const MANIFEST_SCHEMA: string;

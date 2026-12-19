import type { RouteEntry, ApplyReport, Progress } from './slick-patch.js';
export interface WorkerOptions {
  oldFile?: Blob; outputFile: FileSystemFileHandle; signal?: AbortSignal;
  workerUrl?: string | URL; wasmUrl?: string | URL; baseUrl?: string;
  memoryBudgetBytes?: number; downloadConcurrency?: number;
  onStage?: (stage: string) => void; onProgress?: (progress: Progress) => void;
}
export function applyRouteFileInWorker(entry: RouteEntry, options: WorkerOptions): Promise<ApplyReport>;

import { api } from '../api/client';
import { appStore } from './app.svelte';

export type ConflictPolicy = 'ask' | 'overwrite' | 'rename' | 'skip';

export interface UploadJob {
  id: string;
  uploadId?: string;
  mount: string;
  targetPath: string;
  name: string;
  size: number;
  progress: number;
  speedBps: number;
  status: 'queued' | 'uploading' | 'paused_offline' | 'conflict' | 'done' | 'error' | 'cancelled';
  error?: string;
  file?: File;
}

const IDB_NAME = 'korafs_uploads_v1';
const IDB_STORE = 'jobs';

function openUploadDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === 'undefined') return Promise.resolve(null);
  return new Promise((resolve) => {
    try {
      const req = indexedDB.open(IDB_NAME, 1);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(IDB_STORE)) {
          db.createObjectStore(IDB_STORE, { keyPath: 'id' });
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

async function idbPutJob(record: {
  id: string;
  uploadId?: string;
  mount: string;
  targetPath: string;
  name: string;
  size: number;
  file: File;
}) {
  const db = await openUploadDb();
  if (!db) return;
  await new Promise<void>((resolve) => {
    const tx = db.transaction(IDB_STORE, 'readwrite');
    tx.objectStore(IDB_STORE).put(record);
    tx.oncomplete = () => resolve();
    tx.onerror = () => resolve();
  });
}

async function idbDeleteJob(id: string) {
  const db = await openUploadDb();
  if (!db) return;
  await new Promise<void>((resolve) => {
    const tx = db.transaction(IDB_STORE, 'readwrite');
    tx.objectStore(IDB_STORE).delete(id);
    tx.oncomplete = () => resolve();
    tx.onerror = () => resolve();
  });
}

async function idbClearAllJobs(): Promise<void> {
  const db = await openUploadDb();
  if (!db) return;
  await new Promise<void>((resolve) => {
    const tx = db.transaction(IDB_STORE, 'readwrite');
    tx.objectStore(IDB_STORE).clear();
    tx.oncomplete = () => resolve();
    tx.onerror = () => resolve();
  });
}

async function readDirectoryEntryRecursive(
  dirEntry: any,
  prefix: string
): Promise<Array<{ file: File; relPath: string }>> {
  const reader = dirEntry.createReader();
  const entries: any[] = [];
  while (true) {
    const batch: any[] = await new Promise((resolve) => {
      reader.readEntries(
        (res: any[]) => resolve(res || []),
        () => resolve([])
      );
    });
    if (!batch.length) break;
    entries.push(...batch);
  }
  const out: Array<{ file: File; relPath: string }> = [];
  for (const ent of entries) {
    const rel = prefix ? `${prefix}/${ent.name}` : ent.name;
    if (ent.isFile) {
      const f: File | null = await new Promise((resolve) =>
        ent.file((file: File) => resolve(file), () => resolve(null))
      );
      if (f) out.push({ file: f, relPath: rel });
    } else if (ent.isDirectory) {
      const sub = await readDirectoryEntryRecursive(ent, rel);
      out.push(...sub);
    }
  }
  return out;
}

export async function extractDroppedItems(
  dt: DataTransfer
): Promise<Array<{ file: File; relPath: string }>> {
  const items = Array.from(dt.items || []);
  const entries = items
    .map((it) => (typeof (it as any).webkitGetAsEntry === 'function' ? (it as any).webkitGetAsEntry() : null))
    .filter(Boolean);

  if (entries.length > 0) {
    const out: Array<{ file: File; relPath: string }> = [];
    for (const ent of entries) {
      if (ent.isFile) {
        const f: File | null = await new Promise((resolve) =>
          ent.file((file: File) => resolve(file), () => resolve(null))
        );
        if (f) out.push({ file: f, relPath: ent.name });
      } else if (ent.isDirectory) {
        const sub = await readDirectoryEntryRecursive(ent, ent.name);
        out.push(...sub);
      }
    }
    if (out.length > 0) return out;
  }

  return Array.from(dt.files || []).map((file) => ({
    file,
    relPath: (file as any).webkitRelativePath || file.name,
  }));
}

const MAX_CONCURRENT_FILES = 4;
const DIRECT_UPLOAD_MAX_BYTES = 8 * 1024 * 1024;

function xhrPut(
  url: string,
  body: Blob,
  signal: AbortSignal,
  onProgress?: (loaded: number, total: number) => void
): Promise<{ status: number; data: any }> {
  return new Promise((resolve, reject) => {
    if (signal.aborted) {
      reject(new DOMException('Aborted', 'AbortError'));
      return;
    }
    const xhr = new XMLHttpRequest();
    xhr.open('PUT', url, true);
    xhr.withCredentials = true;

    const onAbort = () => xhr.abort();
    signal.addEventListener('abort', onAbort, { once: true });

    if (onProgress && xhr.upload) {
      xhr.upload.onprogress = (ev) => {
        onProgress(ev.loaded, ev.lengthComputable ? ev.total : body.size);
      };
    }

    xhr.onload = () => {
      signal.removeEventListener('abort', onAbort);
      let data: any = {};
      try {
        data = xhr.responseText ? JSON.parse(xhr.responseText) : {};
      } catch {
        data = { error: xhr.statusText };
      }
      resolve({ status: xhr.status, data });
    };
    xhr.onerror = () => {
      signal.removeEventListener('abort', onAbort);
      reject(new Error('Network error'));
    };
    xhr.onabort = () => {
      signal.removeEventListener('abort', onAbort);
      reject(new DOMException('Aborted', 'AbortError'));
    };

    xhr.send(body);
  });
}

class UploadManager {
  jobs = $state<UploadJob[]>([]);
  expanded = $state(false);
  conflictJob = $state<UploadJob | null>(null);
  applyConflictToAll = $state(false);
  realSpeedBps = $state(0);

  private batchPolicy: ConflictPolicy = 'ask';
  private conflictResolver: ((policy: ConflictPolicy) => void) | null = null;
  private conflictQueue: Promise<void> = Promise.resolve();
  private aborters = new Map<string, AbortController>();
  private activeWorkers = 0;
  private initialized = false;
  private listeners = new Set<() => void>();
  private notifyTimer: ReturnType<typeof setTimeout> | null = null;
  // 仅基于服务端已确认落盘的分片/文件计算真实网络吞吐速率（4.5 秒滑动窗口），避免本地 OS TCP 缓冲区瞬时虚高
  private confirmedSamples: Array<{ start: number; end: number; bytes: number }> = [];
  private speedDecayTimer: ReturnType<typeof setTimeout> | null = null;

  private recordConfirmedTransfer(startTs: number, endTs: number, bytes: number) {
    if (bytes <= 0) return;
    const now = endTs || performance.now();
    this.confirmedSamples.push({ start: Math.min(startTs, now - 20), end: now, bytes });
    this.recomputeRealSpeed(now);
  }

  private recomputeRealSpeed(now = performance.now()) {
    const windowMs = 4500;
    const cutoff = now - windowMs;
    this.confirmedSamples = this.confirmedSamples.filter((s) => s.end >= cutoff);
    if (this.confirmedSamples.length === 0) {
      this.realSpeedBps = 0;
      return;
    }
    let totalBytes = 0;
    let earliest = now;
    for (const s of this.confirmedSamples) {
      totalBytes += s.bytes;
      if (s.start < earliest) earliest = s.start;
    }
    const spanSec = Math.max(0.15, Math.min(windowMs, now - earliest) / 1000);
    this.realSpeedBps = Math.round(totalBytes / spanSec);

    if (this.speedDecayTimer) clearTimeout(this.speedDecayTimer);
    this.speedDecayTimer = setTimeout(() => {
      if (this.activeWorkers === 0) {
        this.realSpeedBps = 0;
        this.confirmedSamples = [];
      } else {
        this.recomputeRealSpeed(performance.now());
      }
    }, 2500);
  }

  onComplete(fn: () => void) {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private notifyComplete() {
    if (this.notifyTimer) clearTimeout(this.notifyTimer);
    this.notifyTimer = setTimeout(() => {
      this.notifyTimer = null;
      for (const fn of this.listeners) {
        try {
          fn();
        } catch {}
      }
    }, 300);
  }

  initLifecycle() {
    if (this.initialized || typeof window === 'undefined') return;
    this.initialized = true;

    window.addEventListener('online', () => {
      for (const j of this.jobs) {
        if (j.status === 'paused_offline' || j.status === 'error') {
          j.status = 'queued';
          j.error = undefined;
        }
      }
      this.pump();
    });

    // 上传依赖客户端-服务端连接：刷新或关闭网页时立即中止所有进行中的上传并通知服务端清理分片，绝不跨刷新恢复
    const abortOnUnload = () => {
      for (const ctrl of this.aborters.values()) {
        try { ctrl.abort(); } catch {}
      }
      this.aborters.clear();
      for (const j of this.jobs) {
        if (j.uploadId && (j.status === 'uploading' || j.status === 'queued' || j.status === 'conflict' || j.status === 'paused_offline')) {
          try {
            navigator.sendBeacon(`/api/v1/fs/upload/${encodeURIComponent(j.uploadId)}/abort`);
          } catch {}
        }
      }
      this.jobs = [];
      this.conflictJob = null;
      this.expanded = false;
      void idbClearAllJobs().catch(() => {});
    };
    window.addEventListener('beforeunload', abortOnUnload);
    window.addEventListener('pagehide', abortOnUnload);

    // 启动时清理历史残留 IndexedDB 上传记录，确保刷新后上传状态完全消失
    void idbClearAllJobs().catch(() => {});
  }

  async enqueue(mount: string, baseDir: string, rawItems: Array<{ file: File; relPath: string }>) {
    if (!rawItems.length) return;
    this.initLifecycle();
    this.batchPolicy = 'ask';

    for (const item of rawItems) {
      const cleanRel = item.relPath.replace(/^\/+/, '').replace(/\\/g, '/');
      if (!cleanRel) continue;
      const targetPath = baseDir ? `${baseDir}/${cleanRel}` : cleanRel;
      const id = `up_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
      const job: UploadJob = {
        id,
        mount,
        targetPath,
        name: cleanRel.split('/').pop() || item.file.name,
        size: item.file.size,
        progress: 0,
        speedBps: 0,
        status: 'queued',
        file: item.file,
      };
      this.jobs.push(job);
      // 上传仅保持在当前页面内存中，刷新即自动取消并消失
    }
    this.pump();
  }

  resolveConflict(policy: 'overwrite' | 'rename' | 'skip') {
    if (this.applyConflictToAll) {
      this.batchPolicy = policy;
    }
    const resolver = this.conflictResolver;
    this.conflictResolver = null;
    this.conflictJob = null;
    if (resolver) resolver(policy);
  }

  private askConflict(job: UploadJob): Promise<ConflictPolicy> {
    if (this.batchPolicy !== 'ask') return Promise.resolve(this.batchPolicy);
    let release!: () => void;
    const prev = this.conflictQueue;
    this.conflictQueue = new Promise<void>((r) => {
      release = r;
    });

    return prev.then(() => {
      if ((job.status as string) === 'cancelled') {
        release();
        return 'skip' as ConflictPolicy;
      }
      if (this.batchPolicy !== 'ask') {
        release();
        return this.batchPolicy;
      }
      job.status = 'conflict';
      this.conflictJob = job;
      this.applyConflictToAll = false;
      return new Promise<ConflictPolicy>((resolve) => {
        this.conflictResolver = (policy) => {
          release();
          resolve(policy);
        };
      });
    });
  }

  async cancelJob(id: string) {
    const idx = this.jobs.findIndex((j) => j.id === id);
    if (idx < 0) return;
    const job = this.jobs[idx];
    job.status = 'cancelled';
    const ctrl = this.aborters.get(id);
    if (ctrl) {
      ctrl.abort();
      this.aborters.delete(id);
    }
    if (this.conflictJob?.id === id) {
      this.conflictJob = null;
      const resolver = this.conflictResolver;
      this.conflictResolver = null;
      if (resolver) resolver('skip');
    }
    if (job.uploadId) {
      api(`/fs/upload/${encodeURIComponent(job.uploadId)}`, { method: 'DELETE' }).catch(() => {});
    }
    await idbDeleteJob(id);
    this.jobs = this.jobs.filter((j) => j.id !== id);
  }

  async cancelAllAndPurge() {
    const snapshot = [...this.jobs];
    for (const j of snapshot) {
      await this.cancelJob(j.id);
    }
    this.jobs = [];
  }

  clearFinished() {
    this.jobs = this.jobs.filter((j) => j.status !== 'done' && j.status !== 'cancelled');
  }

  private pump() {
    while (this.activeWorkers < MAX_CONCURRENT_FILES) {
      const next = this.jobs.find((j) => j.status === 'queued');
      if (!next) break;
      next.status = 'uploading';
      this.activeWorkers++;
      void this.runSingleJob(next).finally(() => {
        this.activeWorkers = Math.max(0, this.activeWorkers - 1);
        this.pump();
      });
    }
  }

  private async runSingleJob(job: UploadJob) {
    const file = job.file;
    if (!file) {
      job.status = 'error';
      job.error = '本地文件句柄已失效';
      await idbDeleteJob(job.id);
      return;
    }

    job.status = 'uploading';

    // 1. 小文件（<= 8MB 且非断点续传恢复任务）：走 1-RTT 原子直传 + XHR 实时进度，毫秒级起传
    if (file.size <= DIRECT_UPLOAD_MAX_BYTES && !job.uploadId) {
      await this.runDirectUpload(job, file);
      return;
    }

    // 2. 大文件（> 8MB）：2MB 分片断点续传 + 并发分片 + 真实服务端确认速率
    const chunkSize = 2 * 1024 * 1024;
    let policy: ConflictPolicy = this.batchPolicy;

    let initRes: {
      upload_id: string;
      skipped?: boolean;
      final_path?: string;
      total_chunks: number;
      chunk_size: number;
      received_chunks: number[];
    };

    try {
      if (job.uploadId) {
        try {
          initRes = await api(`/fs/upload/${encodeURIComponent(job.uploadId)}`);
        } catch {
          job.uploadId = undefined;
          initRes = await this.initSessionWithConflict(job, chunkSize, policy);
        }
      } else {
        initRes = await this.initSessionWithConflict(job, chunkSize, policy);
      }
    } catch (e: any) {
      if ((job.status as string) === 'cancelled') return;
      if (typeof navigator !== 'undefined' && !navigator.onLine) {
        job.status = 'paused_offline';
        return;
      }
      job.status = 'error';
      job.error = appStore.err(e?.message);
      return;
    }

    if (initRes.skipped || (job.status as string) === 'cancelled') {
      await idbDeleteJob(job.id);
      this.jobs = this.jobs.filter((j) => j.id !== job.id);
      return;
    }

    job.uploadId = initRes.upload_id;
    if (initRes.final_path) {
      job.targetPath = initRes.final_path;
      job.name = initRes.final_path.split('/').pop() || job.name;
    }
    // 异步记录 uploadId，不阻塞分片传输启动
    void idbPutJob({
      id: job.id,
      uploadId: job.uploadId,
      mount: job.mount,
      targetPath: job.targetPath,
      name: job.name,
      size: job.size,
      file,
    }).catch(() => {});

    const totalChunks = Math.max(1, initRes.total_chunks);
    const done = new Set<number>(initRes.received_chunks || []);
    const baseBytes = done.size * initRes.chunk_size;
    job.progress = Math.min(99, Math.round((done.size / totalChunks) * 100));

    const ctrl = new AbortController();
    this.aborters.set(job.id, ctrl);

    try {
      const pendingIndices: number[] = [];
      for (let idx = 0; idx < totalChunks; idx++) {
        if (!done.has(idx)) pendingIndices.push(idx);
      }

      const startAt = performance.now();
      const inFlightBytes = new Map<number, number>();
      let completedNewBytes = 0;
      let cursor = 0;
      let offlinePaused = false;
      let fatalErr: unknown = null;

      const updateProgress = () => {
        let activeSum = 0;
        for (const v of inFlightBytes.values()) activeSum += v;
        const sentNow = completedNewBytes + activeSum;
        const totalUploaded = Math.min(file.size, baseBytes + sentNow);
        if (file.size > 0) {
          job.progress = Math.min(98, Math.round((totalUploaded / file.size) * 98));
        }
      };

      // HTTP/1.1 浏览器同源最多 6 连接：多文件并发时单文件 2 分片，单文件时 3 分片
      const maxChunks = this.activeWorkers > 1 ? 2 : 3;
      const chunkWorkerCount = Math.min(maxChunks, Math.max(1, pendingIndices.length));

      const uploadOneChunk = async (idx: number) => {
        const start = idx * initRes.chunk_size;
        const end = Math.min(file.size, (idx + 1) * initRes.chunk_size);
        const blob = file.slice(start, end);

        let attempt = 0;
        while (true) {
          if ((job.status as string) === 'cancelled' || offlinePaused || fatalErr) return;
          inFlightBytes.set(idx, 0);
          const chunkStart = performance.now();
          try {
            const { status, data } = await xhrPut(
              `/api/v1/fs/upload/${encodeURIComponent(initRes.upload_id)}/${idx}`,
              blob,
              ctrl.signal,
              (loaded) => {
                inFlightBytes.set(idx, Math.min(blob.size, loaded));
                updateProgress();
              }
            );
            if (status < 200 || status >= 300) {
              throw new Error(data?.error || data?.message || `HTTP ${status}`);
            }
            const chunkEnd = performance.now();
            inFlightBytes.delete(idx);
            completedNewBytes += blob.size;
            done.add(idx);
            this.recordConfirmedTransfer(chunkStart, chunkEnd, blob.size);
            job.speedBps = this.realSpeedBps;
            updateProgress();
            return;
          } catch (err: any) {
            inFlightBytes.delete(idx);
            if (ctrl.signal.aborted || (job.status as string) === 'cancelled') return;
            if (typeof navigator !== 'undefined' && !navigator.onLine) {
              offlinePaused = true;
              job.status = 'paused_offline';
              ctrl.abort();
              return;
            }
            if (++attempt > 6) {
              fatalErr = err;
              ctrl.abort();
              throw err;
            }
            await new Promise((r) => setTimeout(r, Math.min(8000, 600 * 2 ** attempt)));
          }
        }
      };

      const runChunkWorker = async () => {
        while (true) {
          if ((job.status as string) === 'cancelled' || offlinePaused || fatalErr) return;
          const pos = cursor++;
          if (pos >= pendingIndices.length) return;
          await uploadOneChunk(pendingIndices[pos]);
        }
      };

      await Promise.all(Array.from({ length: chunkWorkerCount }, () => runChunkWorker()));

      if ((job.status as string) === 'cancelled' || offlinePaused) return;
      if (fatalErr) throw fatalErr;

      await api(`/fs/upload/${encodeURIComponent(initRes.upload_id)}/complete`, { method: 'POST' });
      this.finishJob(job);
    } catch (e: any) {
      if ((job.status as string) === 'cancelled') return;
      job.status = 'error';
      job.speedBps = 0;
      job.error = appStore.err(e?.message);
    } finally {
      this.aborters.delete(job.id);
    }
  }

  private async runDirectUpload(job: UploadJob, file: File) {
    const ctrl = new AbortController();
    this.aborters.set(job.id, ctrl);
    let policy: ConflictPolicy = this.batchPolicy;

    try {
      let attempt = 0;
      while (true) {
        if ((job.status as string) === 'cancelled') return;
        const startAt = performance.now();
        const url =
          `/api/v1/fs/upload/direct?mount=${encodeURIComponent(job.mount)}` +
          `&path=${encodeURIComponent(job.targetPath)}` +
          `&conflict=${encodeURIComponent(policy)}`;

        try {
          const { status, data } = await xhrPut(url, file, ctrl.signal, (loaded, total) => {
            if (total > 0) {
              // XHR upload progress 表示本地发送缓冲区进度，封顶 95%，收到服务端落盘响应后再跃升 100%
              job.progress = Math.min(95, Math.round((loaded / total) * 95));
            }
          });

          if (status === 409 && String(data?.error || data?.message || '').includes('FILE_EXISTS')) {
            const chosen = await this.askConflict(job);
            if ((job.status as string) === 'cancelled') return;
            if (chosen === 'skip') {
              this.jobs = this.jobs.filter((j) => j.id !== job.id);
              return;
            }
            job.status = 'uploading';
            job.progress = 0;
            policy = chosen;
            attempt = 0;
            continue;
          }

          if (status < 200 || status >= 300) {
            throw new Error(data?.error || data?.message || `HTTP ${status}`);
          }

          if (data?.skipped) {
            this.jobs = this.jobs.filter((j) => j.id !== job.id);
            return;
          }
          this.recordConfirmedTransfer(startAt, performance.now(), file.size);
          job.speedBps = this.realSpeedBps;
          if (data?.path) {
            job.targetPath = data.path;
            job.name = String(data.path).split('/').pop() || job.name;
          }
          this.finishJob(job);
          return;
        } catch (err: any) {
          if (ctrl.signal.aborted || (job.status as string) === 'cancelled') return;
          if (typeof navigator !== 'undefined' && !navigator.onLine) {
            job.status = 'paused_offline';
            return;
          }
          if (++attempt > 4) throw err;
          await new Promise((r) => setTimeout(r, Math.min(5000, 400 * 2 ** attempt)));
        }
      }
    } catch (e: any) {
      if ((job.status as string) === 'cancelled') return;
      job.status = 'error';
      job.speedBps = 0;
      job.error = appStore.err(e?.message);
    } finally {
      this.aborters.delete(job.id);
    }
  }

  private finishJob(job: UploadJob) {
    job.progress = 100;
    job.speedBps = 0;
    job.status = 'done';
    job.uploadId = undefined;
    job.file = undefined;
    void idbDeleteJob(job.id).catch(() => {});
    this.notifyComplete();

    setTimeout(() => {
      this.jobs = this.jobs.filter((j) => j.id !== job.id);
    }, 3000);
  }

  private async initSessionWithConflict(
    job: UploadJob,
    chunkSize: number,
    initialPolicy: ConflictPolicy
  ): Promise<any> {
    let policy = initialPolicy;
    while (true) {
      try {
        return await api('/fs/upload/init', {
          method: 'POST',
          body: JSON.stringify({
            mount: job.mount,
            path: job.targetPath,
            total_size: job.size,
            chunk_size: chunkSize,
            conflict: policy,
          }),
        });
      } catch (e: any) {
        const msg = String(e?.message || '');
        if (msg.includes('FILE_EXISTS')) {
          const chosen = await this.askConflict(job);
          if ((job.status as string) === 'cancelled') throw e;
          if (chosen === 'skip') {
            return { skipped: true, upload_id: '', total_chunks: 1, chunk_size: chunkSize, received_chunks: [] };
          }
          job.status = 'uploading';
          policy = chosen;
          continue;
        }
        throw e;
      }
    }
  }
}

export const uploadStore = new UploadManager();

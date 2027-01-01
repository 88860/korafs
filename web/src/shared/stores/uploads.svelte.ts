import { api, notifyUnauthorized } from '../api/client';
import { appStore } from './app.svelte';

type ConflictPolicy = 'ask' | 'overwrite' | 'rename' | 'skip';

export interface UploadJob {
  id: string;
  batchId: number;
  uploadId?: string;
  mount: string;
  targetPath: string;
  name: string;
  size: number;
  progress: number;
  status: 'queued' | 'uploading' | 'paused_offline' | 'conflict' | 'done' | 'error' | 'cancelled';
  error?: string;
  file?: File;
}

class HttpStatusError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.name = 'HttpStatusError';
    this.status = status;
  }
}

function isRetryableUploadError(err: unknown): boolean {
  if (err instanceof HttpStatusError) {
    return err.status === 408 || err.status === 429 || err.status >= 500;
  }
  return true;
}

function retryDelayMs(attempt: number, baseMs: number, maxMs: number): number {
  const exp = Math.min(maxMs, baseMs * 2 ** Math.min(attempt, 6));
  // 轻微随机抖动（±20%），避免并发分片同时撞击重试雪崩
  return Math.round(exp * (0.8 + Math.random() * 0.4));
}

async function apiRetry<T>(path: string, init?: RequestInit): Promise<T> {
  const backoffs = [350, 800, 1800];
  for (let attempt = 0; ; attempt++) {
    let res: Response;
    try {
      const { headers: customHeaders, ...restInit } = init || {};
      const mergedHeaders = new Headers(customHeaders);
      if (!mergedHeaders.has('Content-Type') && !(restInit.body instanceof FormData)) {
        mergedHeaders.set('Content-Type', 'application/json');
      }
      res = await fetch(`/api/v1${path}`, {
        credentials: 'include',
        cache: 'no-store',
        ...restInit,
        headers: mergedHeaders,
      });
    } catch (err) {
      if (attempt < backoffs.length) {
        await new Promise((r) => setTimeout(r, backoffs[attempt]));
        continue;
      }
      throw err;
    }
    if (!res.ok) {
      if (
        (res.status === 408 || res.status === 429 || res.status === 502 || res.status === 503 || res.status === 504) &&
        attempt < backoffs.length
      ) {
        await new Promise((r) => setTimeout(r, backoffs[attempt]));
        continue;
      }
      if (res.status === 401) {
        notifyUnauthorized();
      }
      const err = await res.json().catch(() => ({ message: res.statusText }));
      throw new HttpStatusError(res.status, err.message || res.statusText);
    }
    return res.json();
  }
}

type DroppedItem = { file: File; relPath: string };
const DROP_STREAM_BATCH_SIZE = 32;

async function readDirectoryEntryStreaming(
  dirEntry: any,
  prefix: string,
  buffer: DroppedItem[],
  out: DroppedItem[],
  onBatch?: (batch: DroppedItem[]) => void
): Promise<void> {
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

  for (const ent of entries) {
    const rel = prefix ? `${prefix}/${ent.name}` : ent.name;
    if (ent.isFile) {
      const f: File | null = await new Promise((resolve) =>
        ent.file((file: File) => resolve(file), () => resolve(null))
      );
      if (f) {
        const item = { file: f, relPath: rel };
        if (onBatch) {
          buffer.push(item);
          if (buffer.length >= DROP_STREAM_BATCH_SIZE) {
            onBatch(buffer.splice(0, buffer.length));
          }
        } else {
          out.push(item);
        }
      }
    } else if (ent.isDirectory) {
      await readDirectoryEntryStreaming(ent, rel, buffer, out, onBatch);
    }
  }
}

export async function extractDroppedItems(
  dt: DataTransfer,
  onBatch?: (batch: DroppedItem[]) => void
): Promise<DroppedItem[]> {
  const items = Array.from(dt.items || []);
  const entries = items
    .map((it) => (typeof (it as any).webkitGetAsEntry === 'function' ? (it as any).webkitGetAsEntry() : null))
    .filter(Boolean);

  if (entries.length > 0) {
    const buffer: DroppedItem[] = [];
    const out: DroppedItem[] = [];
    for (const ent of entries) {
      if (ent.isFile) {
        const f: File | null = await new Promise((resolve) =>
          ent.file((file: File) => resolve(file), () => resolve(null))
        );
        if (f) {
          const item = { file: f, relPath: ent.name };
          if (onBatch) {
            buffer.push(item);
            if (buffer.length >= DROP_STREAM_BATCH_SIZE) {
              onBatch(buffer.splice(0, buffer.length));
            }
          } else {
            out.push(item);
          }
        }
      } else if (ent.isDirectory) {
        await readDirectoryEntryStreaming(ent, ent.name, buffer, out, onBatch);
      }
    }
    if (onBatch) {
      if (buffer.length > 0) onBatch(buffer.splice(0, buffer.length));
      return [];
    }
    if (out.length > 0) return out;
  }

  const fallback = Array.from(dt.files || []).map((file) => ({
    file,
    relPath: (file as any).webkitRelativePath || file.name,
  }));
  if (onBatch && fallback.length > 0) {
    for (let i = 0; i < fallback.length; i += DROP_STREAM_BATCH_SIZE) {
      onBatch(fallback.slice(i, i + DROP_STREAM_BATCH_SIZE));
    }
    return [];
  }
  return fallback;
}

const MAX_CONCURRENT_SMALL = 6;
const MAX_CONCURRENT_LARGE = 2;
const MAX_TOTAL_WORKERS = 6;
const DIRECT_UPLOAD_MAX_BYTES = 8 * 1024 * 1024;
const STALL_IDLE_MS = 45_000;
const RESPONSE_WAIT_MS = 90_000;

function pickChunkSize(fileSize: number): number {
  if (fileSize <= 64 * 1024 * 1024) return 4 * 1024 * 1024;
  if (fileSize <= 512 * 1024 * 1024) return 8 * 1024 * 1024;
  return 16 * 1024 * 1024;
}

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

    let stalled = false;
    let watchdog: ReturnType<typeof setTimeout> | null = null;
    const clearWatchdog = () => {
      if (watchdog) {
        clearTimeout(watchdog);
        watchdog = null;
      }
    };
    const armWatchdog = (ms: number) => {
      clearWatchdog();
      watchdog = setTimeout(() => {
        stalled = true;
        xhr.abort();
      }, ms);
    };

    const onAbort = () => {
      clearWatchdog();
      xhr.abort();
    };
    signal.addEventListener('abort', onAbort, { once: true });

    armWatchdog(STALL_IDLE_MS);

    if (xhr.upload) {
      xhr.upload.onprogress = (ev) => {
        armWatchdog(STALL_IDLE_MS);
        onProgress?.(ev.loaded, ev.lengthComputable ? ev.total : body.size);
      };
      xhr.upload.onload = () => {
        // 请求体已发完，等待服务端落盘响应
        armWatchdog(RESPONSE_WAIT_MS);
      };
    }

    xhr.onload = () => {
      clearWatchdog();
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
      clearWatchdog();
      signal.removeEventListener('abort', onAbort);
      reject(new Error('Network error'));
    };
    xhr.onabort = () => {
      clearWatchdog();
      signal.removeEventListener('abort', onAbort);
      if (stalled && !signal.aborted) {
        reject(new Error('Stream stalled'));
      } else {
        reject(new DOMException('Aborted', 'AbortError'));
      }
    };

    xhr.send(body);
  });
}

class UploadManager {
  jobs = $state<UploadJob[]>([]);
  conflictJob = $state<UploadJob | null>(null);
  applyConflictToAll = $state(false);
  realSpeedBps = $state(0);

  private batchPolicies = new Map<number, ConflictPolicy>();
  private nextBatchId = 1;
  private activeBatchId = 1;
  private conflictResolver: ((policy: ConflictPolicy) => void) | null = null;
  private conflictQueue: Promise<void> = Promise.resolve();
  private aborters = new Map<string, AbortController>();
  private activeSmallWorkers = 0;
  private activeLargeWorkers = 0;
  private initialized = false;
  private listeners = new Set<() => void>();
  private notifyTimer: ReturnType<typeof setTimeout> | null = null;
  // 仅基于服务端已确认落盘的分片/文件计算真实网络吞吐速率（8 秒滑动窗口），兼顾大 8MB/16MB 分片平滑显示且避免本地 TCP 缓冲区虚高
  private confirmedSamples: Array<{ start: number; end: number; bytes: number }> = [];
  private speedDecayTimer: ReturnType<typeof setTimeout> | null = null;

  private get activeWorkers(): number {
    return this.activeSmallWorkers + this.activeLargeWorkers;
  }

  private recordConfirmedTransfer(startTs: number, endTs: number, bytes: number) {
    if (bytes <= 0) return;
    const now = endTs || performance.now();
    this.confirmedSamples.push({ start: Math.min(startTs, now - 20), end: now, bytes });
    this.recomputeRealSpeed(now);
  }

  private recomputeRealSpeed(now = performance.now()) {
    const windowMs = 8000;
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
        this.resetSpeedMeter();
      } else {
        this.recomputeRealSpeed(performance.now());
      }
    }, 6000);
  }

  private resetSpeedMeter() {
    if (this.speedDecayTimer) {
      clearTimeout(this.speedDecayTimer);
      this.speedDecayTimer = null;
    }
    this.realSpeedBps = 0;
    this.confirmedSamples = [];
  }

  onComplete(fn: () => void) {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private notifyComplete() {
    if (this.notifyTimer) clearTimeout(this.notifyTimer);
    // 批量上传进行中 1.5s 节流刷新目录避免抢占连接；队列空闲时 200ms 立即刷新
    const delay = this.activeWorkers > 0 ? 1500 : 200;
    this.notifyTimer = setTimeout(() => {
      this.notifyTimer = null;
      for (const fn of this.listeners) {
        try {
          fn();
        } catch {}
      }
    }, delay);
  }

  initLifecycle() {
    if (this.initialized || typeof window === 'undefined') return;
    this.initialized = true;

    window.addEventListener('online', () => {
      let resumed = false;
      for (const j of this.jobs) {
        if (j.status === 'paused_offline' && j.file) {
          j.status = 'queued';
          j.error = undefined;
          resumed = true;
        }
      }
      if (resumed) this.pump();
    });

    // 有活跃上传时在 beforeunload 提示确认离开，绝不提前中止传输
    const warnBeforeUnload = (e: BeforeUnloadEvent) => {
      const hasActive = this.jobs.some(
        (j) =>
          j.status === 'uploading' ||
          j.status === 'queued' ||
          j.status === 'conflict' ||
          j.status === 'paused_offline'
      );
      if (hasActive) {
        e.preventDefault();
        e.returnValue = '';
      }
    };

    // 页面确认卸载（pagehide）时中止进行中的上传并通知服务端清理分片（保留 bfcache 页面）
    const abortOnPageHide = (e: PageTransitionEvent) => {
      if (e.persisted) return;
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
    };
    window.addEventListener('beforeunload', warnBeforeUnload);
    window.addEventListener('pagehide', abortOnPageHide);
  }

  async enqueue(mount: string, baseDir: string, rawItems: Array<{ file: File; relPath: string }>, resetPolicy = true) {
    if (!rawItems.length) return;
    this.initLifecycle();
    if (resetPolicy) {
      this.activeBatchId = this.nextBatchId++;
      this.batchPolicies.delete(this.activeBatchId);
      if (this.activeWorkers === 0) {
        this.batchPolicies.clear();
        this.resetSpeedMeter();
        // 上一批全部结束后开启新上传，自动清空已完成的旧记录让新批次从 0/N 干净计数（保留未处理的失败项）
        if (this.jobs.some((j) => j.status === 'done' || j.status === 'cancelled')) {
          this.jobs = this.jobs.filter((j) => j.status !== 'done' && j.status !== 'cancelled');
        }
      }
    }
    const batchId = this.activeBatchId;

    const newJobs: UploadJob[] = [];
    const ts = Date.now();
    for (let i = 0; i < rawItems.length; i++) {
      const item = rawItems[i];
      const cleanRel = item.relPath.replace(/^\/+/, '').replace(/\\/g, '/');
      if (!cleanRel) continue;
      const targetPath = baseDir ? `${baseDir}/${cleanRel}` : cleanRel;
      const id = `up_${ts}_${i}_${Math.random().toString(36).slice(2, 7)}`;
      newJobs.push({
        id,
        batchId,
        mount,
        targetPath,
        name: cleanRel.split('/').pop() || item.file.name,
        size: item.file.size,
        progress: 0,
        status: 'queued',
        file: item.file,
      });
    }
    if (newJobs.length > 0) {
      this.jobs.push(...newJobs);
      this.pump();
    }
  }

  private getBatchPolicy(batchId: number): ConflictPolicy {
    return this.batchPolicies.get(batchId) ?? 'ask';
  }

  resolveConflict(policy: 'overwrite' | 'rename' | 'skip') {
    const curJob = this.conflictJob;
    if (this.applyConflictToAll && curJob) {
      this.batchPolicies.set(curJob.batchId, policy);
    }
    const resolver = this.conflictResolver;
    this.conflictResolver = null;
    this.conflictJob = null;
    if (resolver) resolver(policy);
  }

  private askConflict(job: UploadJob): Promise<ConflictPolicy> {
    const existing = this.getBatchPolicy(job.batchId);
    if (existing !== 'ask') return Promise.resolve(existing);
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
      const batchPol = this.getBatchPolicy(job.batchId);
      if (batchPol !== 'ask') {
        release();
        return batchPol;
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

  reset() {
    for (const ctrl of this.aborters.values()) {
      try { ctrl.abort(); } catch {}
    }
    this.aborters.clear();
    for (const j of this.jobs) {
      j.status = 'cancelled';
    }
    const resolver = this.conflictResolver;
    this.conflictResolver = null;
    this.conflictJob = null;
    if (resolver) resolver('skip');
    this.batchPolicies.clear();
    this.jobs = [];
    if (this.notifyTimer) {
      clearTimeout(this.notifyTimer);
      this.notifyTimer = null;
    }
    if (this.speedDecayTimer) {
      clearTimeout(this.speedDecayTimer);
      this.speedDecayTimer = null;
    }
    this.confirmedSamples = [];
    this.realSpeedBps = 0;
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
    this.jobs = this.jobs.filter((j) => j.id !== id);
  }

  async cancelAllAndPurge() {
    for (const job of this.jobs) {
      if (job.status === 'done') continue;
      job.status = 'cancelled';
      const ctrl = this.aborters.get(job.id);
      if (ctrl) {
        ctrl.abort();
        this.aborters.delete(job.id);
      }
      if (job.uploadId) {
        api(`/fs/upload/${encodeURIComponent(job.uploadId)}`, { method: 'DELETE' }).catch(() => {});
      }
    }
    if (this.conflictJob && this.conflictJob.status !== 'done') {
      this.conflictJob = null;
      const resolver = this.conflictResolver;
      this.conflictResolver = null;
      if (resolver) resolver('skip');
    }
    this.jobs = this.jobs.filter((j) => j.status === 'done');
  }

  retryJob(id: string) {
    const idx = this.jobs.findIndex((j) => j.id === id);
    if (idx < 0) return;
    const job = this.jobs[idx];
    if (job.status !== 'error' || !job.file) return;
    job.status = 'queued';
    job.error = undefined;
    if (!job.uploadId) job.progress = 0;
    this.pump();
  }

  retryAllFailed() {
    let changed = false;
    for (const job of this.jobs) {
      if (job.status === 'error' && job.file) {
        job.status = 'queued';
        job.error = undefined;
        if (!job.uploadId) job.progress = 0;
        changed = true;
      }
    }
    if (changed) {
      this.pump();
    }
  }

  clearFinished() {
    this.jobs = this.jobs.filter((j) => j.status !== 'done' && j.status !== 'cancelled' && j.status !== 'error');
  }

  private isLargeJob(job: UploadJob): boolean {
    return job.size > DIRECT_UPLOAD_MAX_BYTES || Boolean(job.uploadId);
  }

  private pump() {
    while (this.activeWorkers < MAX_TOTAL_WORKERS) {
      const canSmall = this.activeSmallWorkers < MAX_CONCURRENT_SMALL;
      const canLarge = this.activeLargeWorkers < MAX_CONCURRENT_LARGE;
      if (!canSmall && !canLarge) break;
      let next: UploadJob | undefined;
      for (let i = 0; i < this.jobs.length; i++) {
        const j = this.jobs[i];
        if (j.status !== 'queued') continue;
        const large = this.isLargeJob(j);
        if (large ? canLarge : canSmall) {
          next = j;
          break;
        }
      }
      if (!next) break;
      const large = this.isLargeJob(next);
      next.status = 'uploading';
      if (large) this.activeLargeWorkers++;
      else this.activeSmallWorkers++;
      void this.runSingleJob(next).finally(() => {
        if (large) this.activeLargeWorkers = Math.max(0, this.activeLargeWorkers - 1);
        else this.activeSmallWorkers = Math.max(0, this.activeSmallWorkers - 1);
        this.pump();
        if (this.activeWorkers === 0) {
          this.resetSpeedMeter();
        }
      });
    }
  }

  private async runSingleJob(job: UploadJob) {
    const file = job.file;
    if (!file) {
      job.status = 'error';
      job.error = appStore.t('upload.handleExpired');
      return;
    }

    job.status = 'uploading';

    // 1. 小文件（<= 8MB 且非断点续传恢复任务）：走 1-RTT 原子直传 + XHR 实时进度，毫秒级起传
    if (file.size <= DIRECT_UPLOAD_MAX_BYTES && !job.uploadId) {
      await this.runDirectUpload(job, file);
      return;
    }

    // 2. 大文件（> 8MB）：自适应 4/8/16MB 分片断点续传 + 并发分片 + 防断流看门狗
    const chunkSize = pickChunkSize(file.size);
    let policy: ConflictPolicy = this.getBatchPolicy(job.batchId);

    let initRes: {
      upload_id: string;
      skipped?: boolean;
      final_path?: string;
      total_chunks: number;
      chunk_size: number;
      received_chunks: number[];
    };

    const ctrl = new AbortController();
    this.aborters.set(job.id, ctrl);

    try {
      if (job.uploadId) {
        try {
          initRes = await apiRetry(`/fs/upload/${encodeURIComponent(job.uploadId)}`, { signal: ctrl.signal });
        } catch (err: unknown) {
          if (ctrl.signal.aborted || (job.status as string) === 'cancelled') {
            this.aborters.delete(job.id);
            return;
          }
          if (err instanceof HttpStatusError && (err.status === 404 || err.status === 410)) {
            job.uploadId = undefined;
            initRes = await this.initSessionWithConflict(job, chunkSize, policy, ctrl.signal);
          } else {
            throw err;
          }
        }
      } else {
        initRes = await this.initSessionWithConflict(job, chunkSize, policy, ctrl.signal);
      }
    } catch (e: unknown) {
      this.aborters.delete(job.id);
      if ((job.status as string) === 'cancelled') return;
      if (typeof navigator !== 'undefined' && !navigator.onLine) {
        job.status = 'paused_offline';
        return;
      }
      job.status = 'error';
      job.error = appStore.err(e);
      return;
    }

    if ((job.status as string) === 'cancelled') {
      if (initRes.upload_id && initRes.upload_id !== 'skipped') {
        fetch(`/api/v1/fs/upload/${encodeURIComponent(initRes.upload_id)}`, {
          method: 'DELETE',
          credentials: 'include',
        }).catch(() => {});
      }
      this.jobs = this.jobs.filter((j) => j.id !== job.id);
      return;
    }
    if (initRes.skipped) {
      this.jobs = this.jobs.filter((j) => j.id !== job.id);
      return;
    }

    job.uploadId = initRes.upload_id;
    if (initRes.final_path) {
      job.targetPath = initRes.final_path;
      job.name = initRes.final_path.split('/').pop() || job.name;
    }
    const totalChunks = Math.max(1, initRes.total_chunks);
    const done = new Set<number>(initRes.received_chunks || []);
    const baseBytes = done.size * initRes.chunk_size;
    const initPct = Math.min(99, Math.round((done.size / totalChunks) * 100));
    if (initPct !== job.progress) job.progress = initPct;

    try {
      const pendingIndices: number[] = [];
      for (let idx = 0; idx < totalChunks; idx++) {
        if (!done.has(idx)) pendingIndices.push(idx);
      }

      const inFlightBytes = new Map<number, number>();
      let completedNewBytes = 0;
      let cursor = 0;
      let offlinePaused = false;
      let fatalErr: unknown = null;

      const updateProgress = () => {
        if (file.size <= 0) return;
        let activeSum = 0;
        for (const v of inFlightBytes.values()) activeSum += v;
        const sentNow = completedNewBytes + activeSum;
        const totalUploaded = Math.min(file.size, baseBytes + sentNow);
        const nextPct = Math.min(98, Math.round((totalUploaded / file.size) * 98));
        if (nextPct !== job.progress) job.progress = nextPct;
      };

      // 动态分片并发：单大文件 4 路拉满带宽，双大文件各 3 路均衡吞吐
      const maxChunks = this.activeLargeWorkers > 1 ? 3 : 4;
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
            if (status === 401) {
              notifyUnauthorized();
            }
            if (status < 200 || status >= 300) {
              throw new HttpStatusError(status, data?.error || data?.message || `HTTP ${status}`);
            }
            const chunkEnd = performance.now();
            inFlightBytes.delete(idx);
            completedNewBytes += blob.size;
            done.add(idx);
            this.recordConfirmedTransfer(chunkStart, chunkEnd, blob.size);
            updateProgress();
            return;
          } catch (err: unknown) {
            inFlightBytes.delete(idx);
            if (ctrl.signal.aborted || (job.status as string) === 'cancelled') return;
            if (typeof navigator !== 'undefined' && !navigator.onLine) {
              offlinePaused = true;
              job.status = 'paused_offline';
              ctrl.abort();
              return;
            }
            if (!isRetryableUploadError(err) || ++attempt > 8) {
              fatalErr = err;
              ctrl.abort();
              throw err;
            }
            await new Promise((r) => setTimeout(r, retryDelayMs(attempt, 450, 8000)));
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

      await apiRetry(`/fs/upload/${encodeURIComponent(initRes.upload_id)}/complete`, {
        method: 'POST',
        signal: ctrl.signal,
      });
      this.finishJob(job);
    } catch (e: unknown) {
      if ((job.status as string) === 'cancelled') return;
      if (typeof navigator !== 'undefined' && !navigator.onLine) {
        job.status = 'paused_offline';
        return;
      }
      job.status = 'error';
      job.error = appStore.err(e);
    } finally {
      this.aborters.delete(job.id);
    }
  }

  private async runDirectUpload(job: UploadJob, file: File) {
    const ctrl = new AbortController();
    this.aborters.set(job.id, ctrl);
    let policy: ConflictPolicy = this.getBatchPolicy(job.batchId);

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
              const nextPct = Math.min(95, Math.round((loaded / total) * 95));
              if (nextPct !== job.progress) job.progress = nextPct;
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

          if (status === 401) {
            notifyUnauthorized();
          }
          if (status < 200 || status >= 300) {
            throw new HttpStatusError(status, data?.error || data?.message || `HTTP ${status}`);
          }

          if (data?.skipped) {
            this.jobs = this.jobs.filter((j) => j.id !== job.id);
            return;
          }
          this.recordConfirmedTransfer(startAt, performance.now(), file.size);
          if (data?.path) {
            job.targetPath = data.path;
            job.name = String(data.path).split('/').pop() || job.name;
          }
          this.finishJob(job);
          return;
        } catch (err: unknown) {
          if (ctrl.signal.aborted || (job.status as string) === 'cancelled') return;
          if (typeof navigator !== 'undefined' && !navigator.onLine) {
            job.status = 'paused_offline';
            return;
          }
          if (!isRetryableUploadError(err) || ++attempt > 6) throw err;
          await new Promise((r) => setTimeout(r, retryDelayMs(attempt, 400, 6000)));
        }
      }
    } catch (e: unknown) {
      if ((job.status as string) === 'cancelled') return;
      job.status = 'error';
      job.error = appStore.err(e);
    } finally {
      this.aborters.delete(job.id);
    }
  }

  private finishJob(job: UploadJob) {
    job.progress = 100;
    job.status = 'done';
    job.uploadId = undefined;
    job.file = undefined;
    this.notifyComplete();
  }

  private async initSessionWithConflict(
    job: UploadJob,
    chunkSize: number,
    initialPolicy: ConflictPolicy,
    signal?: AbortSignal
  ): Promise<any> {
    let policy = initialPolicy;
    while (true) {
      try {
        return await apiRetry('/fs/upload/init', {
          method: 'POST',
          signal,
          body: JSON.stringify({
            mount: job.mount,
            path: job.targetPath,
            total_size: job.size,
            chunk_size: chunkSize,
            conflict: policy,
          }),
        });
      } catch (e: unknown) {
        const msg = e instanceof Error ? e.message : String(e ?? '');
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
appStore.registerSessionReset(() => uploadStore.reset());

import { api } from '../api/client';
import { appStore } from './app.svelte';

interface BgJob {
  id: string;
  kind: string;
  status: 'running' | 'done' | 'failed' | 'cancelled';
  progress: number;
  message: string;
  updated_at: number;
  cancellable?: boolean;
}

class TaskManager {
  jobs = $state<BgJob[]>([]);
  cancellingIds = $state<Set<string>>(new Set());

  private pollTimer: ReturnType<typeof setInterval> | null = null;
  private syncInFlight = false;
  private lastRunningIds = new Set<string>();
  private autoCloseTimers = new Map<string, ReturnType<typeof setTimeout>>();
  private finishedSeenAt = new Map<string, number>();
  private activeSessionIds = new Set<string>();
  private listeners = new Set<() => void>();

  get visibleJobs(): BgJob[] {
    return this.jobs.filter((j) => !appStore.dismissedJobIds.has(j.id));
  }

  trackSessionTask(id: string) {
    if (id) this.activeSessionIds.add(id);
  }

  onComplete(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private notifyComplete() {
    for (const fn of this.listeners) {
      try {
        fn();
      } catch {}
    }
  }

  private scheduleAutoClose(job: BgJob) {
    if (job.status === 'running') {
      const prev = this.autoCloseTimers.get(job.id);
      if (prev) {
        clearTimeout(prev);
        this.autoCloseTimers.delete(job.id);
      }
      return;
    }
    if (appStore.dismissedJobIds.has(job.id) || this.autoCloseTimers.has(job.id)) return;
    const now = Date.now();
    const serverAgeMs = job.updated_at ? Math.max(0, now - job.updated_at * 1000) : 0;
    // 刚结束超过 3.5 秒的历史任务不重新弹出（避免刷新页面后旧失败/完成任务反复诈尸）；本会话发起的绝不因时钟偏差被吞掉
    if (!this.activeSessionIds.has(job.id) && !this.finishedSeenAt.has(job.id) && serverAgeMs >= 3500) {
      appStore.dismissJob(job.id);
      return;
    }
    // 失败任务在当前会话持久保留，绝不 3 秒自动消失
    if (job.status === 'failed') {
      if (!this.finishedSeenAt.has(job.id)) this.finishedSeenAt.set(job.id, now);
      return;
    }
    const firstSeen = this.finishedSeenAt.get(job.id) ?? now;
    if (!this.finishedSeenAt.has(job.id)) this.finishedSeenAt.set(job.id, firstSeen);
    const elapsedMs = Math.max(now - firstSeen, Math.min(serverAgeMs, 1000));
    const remainMs = Math.max(300, 3000 - elapsedMs);
    const t = setTimeout(() => {
      appStore.dismissJob(job.id);
      this.autoCloseTimers.delete(job.id);
      this.finishedSeenAt.delete(job.id);
      this.activeSessionIds.delete(job.id);
    }, remainMs);
    this.autoCloseTimers.set(job.id, t);
  }

  private sessionGen = 0;

  async sync(): Promise<BgJob[]> {
    if (this.syncInFlight) return this.jobs;
    this.syncInFlight = true;
    const myGen = this.sessionGen;
    try {
      const list = await api<BgJob[]>('/tasks');
      if (myGen !== this.sessionGen) return this.jobs;
      this.jobs = list;
      for (const job of list) {
        this.scheduleAutoClose(job);
      }
      const nowRunning = new Set(list.filter((j) => j.status === 'running').map((j) => j.id));
      let justFinished = false;
      for (const id of this.lastRunningIds) {
        if (!nowRunning.has(id)) {
          justFinished = true;
          break;
        }
      }
      this.lastRunningIds = nowRunning;
      if (justFinished) {
        this.notifyComplete();
      }
      if (nowRunning.size > 0 && !this.pollTimer) {
        this.pollTimer = setInterval(() => {
          if (typeof document === 'undefined' || !document.hidden) {
            void this.sync();
          }
        }, 850);
      } else if (nowRunning.size === 0 && this.pollTimer) {
        clearInterval(this.pollTimer);
        this.pollTimer = null;
      }
      return list;
    } catch {
      return this.jobs;
    } finally {
      this.syncInFlight = false;
    }
  }

  async cancel(taskId: string): Promise<{ ok: boolean; alreadyFinished?: boolean; error?: string }> {
    this.cancellingIds = new Set([...this.cancellingIds, taskId]);
    try {
      const res = await api<{ ok?: boolean; already_finished?: boolean }>(
        `/tasks/${encodeURIComponent(taskId)}/cancel`,
        { method: 'POST' }
      );
      if (!res?.already_finished) {
        this.lastRunningIds.add(taskId);
      }
      await this.sync();
      this.notifyComplete();
      return { ok: true, alreadyFinished: Boolean(res?.already_finished) };
    } catch (err: unknown) {
      return { ok: false, error: appStore.err(err) };
    } finally {
      const next = new Set(this.cancellingIds);
      next.delete(taskId);
      this.cancellingIds = next;
    }
  }

  dismiss(taskId: string) {
    const t = this.autoCloseTimers.get(taskId);
    if (t) {
      clearTimeout(t);
      this.autoCloseTimers.delete(taskId);
    }
    this.finishedSeenAt.delete(taskId);
    this.activeSessionIds.delete(taskId);
    appStore.dismissJob(taskId);
  }

  dismissFinished() {
    for (const j of this.visibleJobs) {
      if (j.status !== 'running') {
        this.dismiss(j.id);
      }
    }
  }

  reset() {
    this.sessionGen += 1;
    if (this.pollTimer) {
      clearInterval(this.pollTimer);
      this.pollTimer = null;
    }
    for (const t of this.autoCloseTimers.values()) {
      clearTimeout(t);
    }
    this.autoCloseTimers.clear();
    this.finishedSeenAt.clear();
    this.activeSessionIds.clear();
    this.lastRunningIds.clear();
    this.jobs = [];
    this.cancellingIds = new Set();
  }
}

export const taskStore = new TaskManager();
appStore.registerSessionReset(() => taskStore.reset());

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

  private pollTimer: ReturnType<typeof setTimeout> | null = null;
  private pollFailCount = 0;
  private syncInFlight = false;
  private resyncRequested = false;
  private lastRunningIds = new Set<string>();
  private autoCloseTimers = new Map<string, ReturnType<typeof setTimeout>>();
  private finishedSeenAt = new Map<string, number>();
  private activeSessionIds = new Set<string>();
  private listeners = new Set<() => void>();

  visibleJobs = $derived(this.jobs.filter((j) => !appStore.dismissedJobIds.has(j.id)));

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
    const elapsedMs = Math.max(0, now - firstSeen);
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

  private scheduleNextPoll(delayMs: number) {
    if (this.pollTimer) clearTimeout(this.pollTimer);
    this.pollTimer = setTimeout(() => {
      this.pollTimer = null;
      if (typeof document === 'undefined' || !document.hidden) {
        void this.sync();
      } else {
        this.scheduleNextPoll(delayMs);
      }
    }, delayMs);
  }

  async sync(): Promise<BgJob[]> {
    if (this.syncInFlight) {
      this.resyncRequested = true;
      return this.jobs;
    }
    this.syncInFlight = true;
    const myGen = this.sessionGen;
    try {
      const list = await api<BgJob[]>('/tasks');
      if (myGen !== this.sessionGen) return this.jobs;
      this.pollFailCount = 0;
      const same =
        list.length === this.jobs.length &&
        list.every((j, i) => {
          const p = this.jobs[i];
          return (
            p &&
            j.id === p.id &&
            j.status === p.status &&
            j.progress === p.progress &&
            j.message === p.message &&
            j.updated_at === p.updated_at &&
            j.cancellable === p.cancellable
          );
        });
      if (!same) this.jobs = list;
      const nowRunning = new Set<string>();
      for (const job of list) {
        if (job.status === 'running') {
          nowRunning.add(job.id);
          this.activeSessionIds.add(job.id);
        }
        this.scheduleAutoClose(job);
      }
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
      if (nowRunning.size > 0) {
        this.scheduleNextPoll(850);
      } else if (this.pollTimer) {
        clearTimeout(this.pollTimer);
        this.pollTimer = null;
      }
      return list;
    } catch {
      if (myGen === this.sessionGen && this.lastRunningIds.size > 0) {
        this.pollFailCount += 1;
        this.scheduleNextPoll(Math.min(15000, 850 * 2 ** Math.min(this.pollFailCount, 5)));
      }
      return this.jobs;
    } finally {
      this.syncInFlight = false;
      if (this.resyncRequested && myGen === this.sessionGen) {
        this.resyncRequested = false;
        void this.sync();
      }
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
    const ids: string[] = [];
    for (const j of this.visibleJobs) {
      if (j.status !== 'running') {
        const t = this.autoCloseTimers.get(j.id);
        if (t) {
          clearTimeout(t);
          this.autoCloseTimers.delete(j.id);
        }
        this.finishedSeenAt.delete(j.id);
        this.activeSessionIds.delete(j.id);
        ids.push(j.id);
      }
    }
    if (ids.length > 0) appStore.dismissJobs(ids);
  }

  reset() {
    this.sessionGen += 1;
    if (this.pollTimer) {
      clearTimeout(this.pollTimer);
      this.pollTimer = null;
    }
    this.pollFailCount = 0;
    this.resyncRequested = false;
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

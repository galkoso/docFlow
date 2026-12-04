import { inject, Injectable, signal } from '@angular/core';
import { HttpErrorResponse } from '@angular/common/http';
import { Subscription } from 'rxjs';
import { BaseUpdateJobStatus, ConflictContent, ProposalApi, RefreshBaseAccepted } from '../../core/api/proposal-api';

export interface ConflictStageFile {
  path: string;
  baseBlobSha: string | null;
  oursBlobSha: string | null;
  theirsBlobSha: string | null;
}
export interface BaseConflictManifest {
  baseSha: string | null;
  oursSha: string;
  theirsSha: string;
  files: ConflictStageFile[];
}

@Injectable()
export class BaseUpdateState {
  private readonly api = inject(ProposalApi);
  private actor = '';
  private proposal = '';
  private expectedHead = '';
  private expectedTarget = '';
  private key: string | null = null;
  private jobId: string | null = null;
  private generation = 0;
  private requests = new Subscription();
  private timer?: ReturnType<typeof setTimeout>;
  readonly busy = signal(false);
  readonly phase = signal('');
  readonly error = signal<string | null>(null);
  readonly completed = signal(false);
  readonly authRequired = signal(false);
  readonly conflictManifest = signal<BaseConflictManifest | null>(null);
  readonly selectedConflictPath = signal<string | null>(null);
  readonly conflictContent = signal<ConflictContent | null>(null);
  readonly conflictContentLoading = signal(false);
  readonly conflictContentError = signal<string | null>(null);

  scope(actor: string, proposal: string): void {
    if (this.actor === actor && this.proposal === proposal) return;
    this.clear(); this.actor = actor; this.proposal = proposal; this.loadConflictSummary();
  }
  clear(): void {
    ++this.generation; this.requests.unsubscribe(); this.requests = new Subscription(); clearTimeout(this.timer);
    this.actor = ''; this.proposal = ''; this.expectedHead = ''; this.expectedTarget = '';
    this.key = null; this.jobId = null; this.busy.set(false); this.phase.set(''); this.error.set(null);
    this.completed.set(false); this.authRequired.set(false);
    this.conflictManifest.set(null);
    this.selectedConflictPath.set(null); this.conflictContent.set(null);
    this.conflictContentLoading.set(false); this.conflictContentError.set(null);
  }
  update(expectedHead: string, expectedTarget: string): void {
    if (!this.actor || !this.proposal || this.busy()) return;
    this.expectedHead = expectedHead; this.expectedTarget = expectedTarget;
    this.busy.set(true); this.error.set(null); this.conflictManifest.set(null);
    this.selectedConflictPath.set(null); this.conflictContent.set(null); clearTimeout(this.timer);
    const generation = this.generation;
    if (this.jobId) { this.poll(generation, 0); return; }
    this.key ??= crypto.randomUUID(); this.phase.set('SENDING');
    this.requests.add(this.api.refreshBase(this.proposal, this.actor, this.key, expectedHead, expectedTarget).subscribe({
      next: result => {
        if (generation !== this.generation) return;
        if (!this.validAccepted(result)) { this.uncertain(); return; }
        this.jobId = result.job_id; this.phase.set('QUEUED'); this.poll(generation, 0);
      }, error: error => { if (generation === this.generation) this.failed(error); },
    }));
  }
  private validAccepted(value: RefreshBaseAccepted): boolean {
    const uuid = (candidate: unknown) => typeof candidate === 'string'
      && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(candidate);
    return value?.proposal_id === this.proposal && uuid(value.operation_id) && uuid(value.job_id)
      && typeof value.replayed === 'boolean';
  }
  private poll(generation: number, checks: number): void {
    this.requests.add(this.api.baseUpdateJob(this.jobId!).subscribe({
      next: result => {
        if (generation !== this.generation) return;
        if (!this.validStatus(result)) { this.uncertain(); return; }
        this.phase.set(result.phase);
        if (result.state === 'SUCCEEDED' || result.state === 'FAILED') {
          const manifest = this.parseConflictManifest(result.base_update?.conflict_manifest);
          this.conflictManifest.set(manifest);
          if (manifest?.files.length) this.selectConflict(manifest.files[0].path);
          this.busy.set(false); this.completed.set(true); this.key = null; this.jobId = null; return;
        }
        if (checks >= 90) { this.busy.set(false); return; }
        this.timer = setTimeout(() => {
          if (generation === this.generation) this.poll(generation, checks + 1);
        }, globalThis.document?.visibilityState === 'hidden' ? 10000 : 2000);
      }, error: error => { if (generation === this.generation) this.failed(error); },
    }));
  }
  private validStatus(value: BaseUpdateJobStatus): boolean {
    return value?.job_id === this.jobId && typeof value.proposal_id === 'string'
      && typeof value.state === 'string' && ['QUEUED', 'RUNNING', 'SUCCEEDED', 'FAILED'].includes(value.state)
      && typeof value.phase === 'string';
  }
  selectConflict(path: string): void {
    if (!this.actor || !this.proposal || !this.conflictManifest()?.files.some(file => file.path === path)) return;
    this.selectedConflictPath.set(path); this.conflictContent.set(null);
    this.conflictContentLoading.set(true); this.conflictContentError.set(null);
    const generation = this.generation;
    this.requests.add(this.api.conflictContent(this.proposal, this.actor, path).subscribe({
      next: content => {
        if (generation !== this.generation || content.path !== this.selectedConflictPath()) return;
        this.conflictContent.set(content); this.conflictContentLoading.set(false);
      },
      error: () => {
        if (generation !== this.generation) return;
        this.conflictContentLoading.set(false);
        this.conflictContentError.set('לא ניתן לטעון את שלבי הקובץ. אפשר לבחור שוב את הקובץ.');
      },
    }));
  }
  private parseConflictManifest(value: unknown): BaseConflictManifest | null {
    if (!value || typeof value !== 'object') return null;
    const manifest = value as Record<string, unknown>;
    if (manifest['state'] !== 'CONFLICT' || !Array.isArray(manifest['files'])) return null;
    const sha = (candidate: unknown): candidate is string => typeof candidate === 'string'
      && /^[0-9a-f]{40,128}$/.test(candidate) && candidate.length % 2 === 0;
    const files = manifest['files'].flatMap(item => {
      if (!item || typeof item !== 'object') return [];
      const file = item as Record<string, unknown>;
      if (typeof file['path'] !== 'string' || file['path'].length > 240) return [];
      const stage = (candidate: unknown) => candidate === null ? null : sha(candidate) ? candidate : null;
      return [{ path: file['path'], baseBlobSha: stage(file['base_blob_sha']),
        oursBlobSha: stage(file['ours_blob_sha']), theirsBlobSha: stage(file['theirs_blob_sha']) }];
    });
    return { baseSha: sha(manifest['base_sha']) ? manifest['base_sha'] : null,
      oursSha: sha(manifest['ours_sha']) ? manifest['ours_sha'] : '',
      theirsSha: sha(manifest['theirs_sha']) ? manifest['theirs_sha'] : '', files };
  }
  private loadConflictSummary(): void {
    const generation = this.generation;
    this.requests.add(this.api.conflictSummary(this.proposal, this.actor).subscribe({
      next: summary => {
        if (generation !== this.generation || summary.proposal_id !== this.proposal) return;
        const manifest = this.parseConflictManifest(summary.conflict_manifest);
        this.conflictManifest.set(manifest);
        if (manifest?.files.length) this.selectConflict(manifest.files[0].path);
      },
      error: () => {},
    }));
  }
  private uncertain(): void {
    this.busy.set(false); this.phase.set('UNCERTAIN');
    this.error.set('לא ניתן לאמת את מצב עדכון הבסיס. ניסיון נוסף יבדוק את אותה פעולה.');
  }
  private failed(error: unknown): void {
    this.busy.set(false);
    const response = error instanceof HttpErrorResponse ? error : null;
    if (response && [401, 403, 404, 409].includes(response.status)) this.clear();
    if (response?.status === 401 || response?.error?.error?.code === 'SESSION_IDENTITY_CHANGED') this.authRequired.set(true);
    const message = response?.error?.error?.message_he;
    this.error.set(typeof message === 'string' ? message : 'עדכון הבסיס לא הושלם. אפשר לבדוק שוב את אותה פעולה.');
  }
}

import { inject, Injectable, signal } from '@angular/core';
import { HttpErrorResponse } from '@angular/common/http';
import { Subscription } from 'rxjs';
import { BaseUpdateJobStatus, ProposalApi, RefreshBaseAccepted } from '../../core/api/proposal-api';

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

  scope(actor: string, proposal: string): void {
    if (this.actor === actor && this.proposal === proposal) return;
    this.clear(); this.actor = actor; this.proposal = proposal;
  }
  clear(): void {
    ++this.generation; this.requests.unsubscribe(); this.requests = new Subscription(); clearTimeout(this.timer);
    this.actor = ''; this.proposal = ''; this.expectedHead = ''; this.expectedTarget = '';
    this.key = null; this.jobId = null; this.busy.set(false); this.phase.set(''); this.error.set(null);
    this.completed.set(false); this.authRequired.set(false);
  }
  update(expectedHead: string, expectedTarget: string): void {
    if (!this.actor || !this.proposal || this.busy()) return;
    this.expectedHead = expectedHead; this.expectedTarget = expectedTarget;
    this.busy.set(true); this.error.set(null); clearTimeout(this.timer);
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

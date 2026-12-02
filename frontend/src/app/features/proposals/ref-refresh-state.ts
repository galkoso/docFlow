import { inject, Injectable, signal } from '@angular/core';
import { HttpErrorResponse } from '@angular/common/http';
import { Subscription } from 'rxjs';
import { ProposalApi, RefRefreshResult } from '../../core/api/proposal-api';

@Injectable()
export class RefRefreshState {
  private readonly api = inject(ProposalApi);
  private actor = '';
  private proposal = '';
  private key: string | null = null;
  private requestId: string | null = null;
  private generation = 0;
  private requests = new Subscription();
  private timer?: ReturnType<typeof setTimeout>;
  readonly busy = signal(false);
  readonly phase = signal('');
  readonly error = signal<string | null>(null);
  readonly completed = signal<string | null>(null);
  readonly authRequired = signal(false);
  readonly denied = signal(false);
  scope(actor: string, proposal: string): void {
    if (this.actor === actor && this.proposal === proposal) return;
    this.clear(); this.actor = actor; this.proposal = proposal;
  }
  clear(): void {
    ++this.generation; this.requests.unsubscribe(); this.requests = new Subscription(); clearTimeout(this.timer);
    this.actor = ''; this.proposal = ''; this.key = null; this.requestId = null;
    this.busy.set(false); this.phase.set(''); this.error.set(null); this.completed.set(null); this.authRequired.set(false); this.denied.set(false);
  }
  refresh(): void {
    if (!this.actor || !this.proposal || this.busy()) return;
    this.busy.set(true); this.error.set(null); clearTimeout(this.timer);
    const generation = this.generation;
    if (this.requestId) { this.poll(generation, 0); return; }
    this.key ??= crypto.randomUUID();
    this.phase.set('SENDING');
    this.requests.add(this.api.requestRefRefresh(this.proposal, this.actor, this.key).subscribe({
      next: result => {
        if (generation !== this.generation) return;
        if (!this.valid(result) || result.state !== 'ACCEPTED') { this.invalid(); return; }
        this.requestId = result.request_id; this.phase.set('QUEUED'); this.poll(generation, 0);
      }, error: error => { if (generation === this.generation) this.failed(error); },
    }));
  }
  private valid(result: RefRefreshResult): boolean {
    return result?.proposal_id === this.proposal && typeof result.request_id === 'string'
      && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(result.request_id)
      && (!this.requestId || this.requestId === result.request_id);
  }
  private invalid(): void {
    this.busy.set(false); if (!this.requestId) this.phase.set('UNCERTAIN');
    this.error.set('תוצאת בקשת הרענון אינה תואמת לבקשה. אפשר לבדוק שוב את אותה פעולה.');
  }
  private poll(generation: number, checks: number): void {
    this.requests.add(this.api.refRefreshStatus(this.proposal, this.actor, this.requestId!).subscribe({
      next: result => {
        if (generation !== this.generation) return;
        if (!this.valid(result) || !['QUEUED', 'RUNNING', 'DEFERRED', 'OBSERVED', 'SUPERSEDED'].includes(result.state)) { this.invalid(); return; }
        this.phase.set(result.state);
        if (result.state === 'OBSERVED' || result.state === 'SUPERSEDED') {
          this.busy.set(false); this.requestId = null; this.key = null;
          if (result.state === 'OBSERVED') this.completed.set(result.request_id);
          return;
        }
        if (checks >= 90) { this.busy.set(false); return; }
        this.timer = setTimeout(() => {
          if (generation === this.generation) this.poll(generation, checks + 1);
        }, globalThis.document?.visibilityState === 'hidden' ? 10000 : 2000);
      }, error: error => { if (generation === this.generation) this.failed(error); },
    }));
  }
  private failed(error: unknown): void {
    this.busy.set(false);
    if (!this.requestId) this.phase.set('UNCERTAIN');
    const text = error instanceof HttpErrorResponse ? error.error?.error?.message_he : null;
    if (error instanceof HttpErrorResponse && [401, 403, 404, 409].includes(error.status)) this.clear();
    if (error instanceof HttpErrorResponse && [401, 403, 404, 409].includes(error.status)) this.denied.set(true);
    if (error instanceof HttpErrorResponse && (error.status === 401 || error.error?.error?.code === 'SESSION_IDENTITY_CHANGED')) this.authRequired.set(true);
    this.error.set(typeof text === 'string' ? text : 'בדיקת הרענון לא הושלמה. ניסיון נוסף יבדוק את אותה בקשה.');
  }
}

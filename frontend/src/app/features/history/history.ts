import { ChangeDetectionStrategy, Component, effect, inject, signal, untracked } from '@angular/core';
import { DatePipe } from '@angular/common';
import { RouterLink } from '@angular/router';
import { HttpErrorResponse } from '@angular/common/http';
import { Subscription, catchError, of, switchMap, takeWhile, timer } from 'rxjs';
import { SessionState } from '../../core/auth/session-state';
import { ProposalApi, ProposalChoices } from '../../core/api/proposal-api';
import { HistoryApi, MergeHistoryItem, RestorationJobStatus, RestorationPreview } from '../../core/api/history-api';

function message(error: unknown): string {
  const value: unknown = error instanceof HttpErrorResponse ? error.error?.error?.message_he : null;
  return typeof value === 'string' ? value : 'לא ניתן לטעון את המידע כעת. אפשר לנסות שוב.';
}

@Component({
  selector: 'app-history',
  imports: [DatePipe, RouterLink],
  changeDetection: ChangeDetectionStrategy.OnPush,
  styleUrl: './history.css',
  template: `
    <h1>היסטוריית האפיון</h1>
    <p class="page-description">מיזוגים שפורסמו והחלטות השחזור עבורם.</p>
    @if (session.profile()) {
      @if (choicesError()) {<p role="alert">{{ choicesError() }} <button (click)="loadChoices()">טעינה מחדש</button></p>}
      <label>מאגר<select #repo [value]="repository()" [disabled]="!choices()" (change)="selectRepository(repo.value)">
        <option value="">בחירת מאגר</option>
        @for (item of choices()?.repositories ?? []; track item.repository_id) {<option [value]="item.repository_id">מאגר {{ item.repository_id.slice(0, 8) }}</option>}
      </select></label>
      @if (loading()) {<p role="status">טוענים היסטוריית מיזוגים…</p>}
      @if (historyError()) {<p role="alert">{{ historyError() }} <button (click)="loadHistory()">טעינה מחדש</button></p>}
      @if (repository() && !loading() && !historyError() && merges().length === 0) {
        <section class="empty-state"><h2>אין מיזוגים להצגה</h2><p>מיזוגים מוצלחים במאגר יופיעו כאן.</p></section>
      }
      @if (merges().length) {
        <section aria-label="מיזוגים מוצלחים">
          @for (item of merges(); track item.merge_commit_sha) {
            <article class="card">
              <h2>#{{ item.number }} · {{ item.title }}</h2>
              <p>ענף <bdi>{{ item.branch }}</bdi> · {{ item.merged_at | date:'dd/MM/yyyy HH:mm' }}</p>
              <p>מזהה מיזוג: <code>{{ item.merge_commit_sha }}</code></p>
              <button (click)="preview(item)" [disabled]="previewing() === item.merge_commit_sha">בדיקת שחזור</button>
              @if (previewing() === item.merge_commit_sha) {<p role="status">בודקים את השינויים מול הגרסה הנוכחית…</p>}
              @if (previewError() && selectedMerge() === item.merge_commit_sha) {<p role="alert">{{ previewError() }}</p>}
              @if (previewResult(); as plan) {
                @if (selectedMerge() === item.merge_commit_sha) {
                  <div class="preview" aria-live="polite">
                    <h3>שינויים מוצעים · {{ plan.changes.length }} קבצים</h3>
                    <p>גרסת בסיס: <code>{{ plan.before_commit_sha }}</code></p>
                    <p>הגרסה הנוכחית: <code>{{ plan.current_main_sha }}</code></p>
                    <ul>@for (change of plan.changes; track change.path) {<li><b>{{ change.action === 'delete' ? 'מחיקה' : 'שחזור' }}</b> · <code>{{ change.path }}</code></li>}</ul>
                    @if (!createdProposal()) {<button (click)="createProposal(item)" [disabled]="creating()">פתיחת הצעת שחזור</button>}
                    @if (creating()) {<p role="status">פותחים הצעת שחזור…</p>}
                    @if (createdProposal(); as created) {
                      <p role="status">ההצעה #{{ created.number }} · {{ jobStatusText() }}</p>
                      @if (jobError()) {<p role="alert">{{ jobError() }} <button (click)="watchJob(created.job_id)">בדיקה מחדש</button></p>}
                      @if (jobStatus()?.state === 'SUCCEEDED') {<a class="button" [routerLink]="['/proposals', created.proposal_id]">פתיחת ההצעה</a>}
                    }
                    @if (createError()) {<p role="alert">{{ createError() }}</p>}
                  </div>
                }
              }
            </article>
          }
        </section>
      }
    } @else {
      <section class="empty-state"><h2>ההיסטוריה זמינה לאחר התחברות</h2><p>יש להתחבר לחשבון הארגוני כדי לראות מיזוגים.</p>
        @if (session.status() === 'loading') {<p role="status">בודקים התחברות…</p>}
        @else if (session.status() === 'unconfigured') {<a class="button" routerLink="/settings">הגדרת התחברות</a>}
        @else if (session.status() === 'error') {<button (click)="session.refresh()">בדיקת התחברות מחדש</button>}
        @else {<a class="button" href="/api/v1/auth/login">התחברות ארגונית</a>}
      </section>
    }
  `,
})
export class History {
  readonly session = inject(SessionState);
  private readonly proposals = inject(ProposalApi);
  private readonly api = inject(HistoryApi);
  private requests = new Subscription();
  private jobWatch?: Subscription;
  private lastProfile: unknown;
  readonly choices = signal<ProposalChoices | null>(null);
  readonly choicesError = signal<string | null>(null);
  readonly repository = signal('');
  readonly merges = signal<MergeHistoryItem[]>([]);
  readonly loading = signal(false);
  readonly historyError = signal<string | null>(null);
  readonly previewing = signal<string | null>(null);
  readonly selectedMerge = signal<string | null>(null);
  readonly previewResult = signal<RestorationPreview | null>(null);
  readonly previewError = signal<string | null>(null);
  readonly creating = signal(false);
  readonly createdProposal = signal<{ proposal_id: string; number: number; operation_id: string; job_id: string } | null>(null);
  readonly jobStatus = signal<RestorationJobStatus | null>(null);
  readonly jobError = signal<string | null>(null);
  readonly jobStatusText = () => {
    const status = this.jobStatus();
    if (!status) return 'ממתינים ליצירת הענף וההצעה…';
    if (status.state === 'SUCCEEDED') return 'הצעת השחזור מוכנה לבדיקה';
    if (status.state === 'FAILED') return 'יצירת הצעת השחזור נכשלה';
    if (status.state === 'RUNNING') return 'יוצרים ומאמתים את הצעת השחזור…';
    return 'הצעת השחזור ממתינה לעיבוד…';
  };
  readonly createError = signal<string | null>(null);

  constructor() {
    effect(() => {
      const profile = this.session.profile();
      untracked(() => {
        if (profile !== this.lastProfile) {
          this.lastProfile = profile;
          this.requests.unsubscribe(); this.requests = new Subscription();
          this.jobWatch = undefined;
          this.choices.set(null); this.repository.set(''); this.merges.set([]); this.previewResult.set(null); this.createdProposal.set(null); this.jobStatus.set(null); this.jobError.set(null);
          if (profile) this.loadChoices();
        }
      });
    });
  }

  loadChoices(): void {
    this.choicesError.set(null);
    this.requests.add(this.proposals.choices().subscribe({
      next: choices => { this.choices.set(choices); },
      error: error => this.choicesError.set(message(error)),
    }));
  }

  selectRepository(repository: string): void {
    this.repository.set(repository); this.merges.set([]); this.previewResult.set(null); this.previewError.set(null);
    if (repository) this.loadHistory();
  }

  loadHistory(): void {
    const repository = this.repository(); if (!repository) return;
    this.loading.set(true); this.historyError.set(null);
    this.requests.add(this.api.merges(repository).subscribe({
      next: items => { if (repository === this.repository()) { this.merges.set(items); this.loading.set(false); } },
      error: error => { if (repository === this.repository()) { this.loading.set(false); this.historyError.set(message(error)); } },
    }));
  }

  preview(item: MergeHistoryItem): void {
    this.jobWatch?.unsubscribe(); this.jobWatch = undefined;
    const repository = this.repository(); this.selectedMerge.set(item.merge_commit_sha); this.previewResult.set(null); this.previewError.set(null); this.createdProposal.set(null); this.jobStatus.set(null); this.jobError.set(null); this.createError.set(null);
    this.previewing.set(item.merge_commit_sha);
    this.requests.add(this.api.preview(repository, item.merge_commit_sha).subscribe({
      next: plan => { this.previewing.set(null); if (this.selectedMerge() === item.merge_commit_sha) this.previewResult.set(plan); },
      error: error => { this.previewing.set(null); if (this.selectedMerge() === item.merge_commit_sha) this.previewError.set(message(error)); },
    }));
  }

  createProposal(item: MergeHistoryItem): void {
    const actor = this.session.profile()?.user_id;
    const plan = this.previewResult();
    const repository = this.repository();
    if (!actor || !plan || this.creating() || this.selectedMerge() !== item.merge_commit_sha) return;
    this.creating.set(true); this.createError.set(null);
    this.requests.add(this.api.createProposal(item.merge_commit_sha, repository, plan, actor, crypto.randomUUID()).subscribe({
      next: accepted => { this.creating.set(false); this.createdProposal.set(accepted); this.watchJob(accepted.job_id); },
      error: error => { this.creating.set(false); this.createError.set(message(error)); },
    }));
  }

  watchJob(job: string): void {
    this.jobWatch?.unsubscribe();
    this.jobError.set(null);
    this.jobWatch = timer(0, 2500).pipe(
      switchMap(() => this.api.restorationJob(job).pipe(catchError(error => {
        this.jobError.set(message(error));
        return of(null);
      }))),
      takeWhile(status => !status || !['SUCCEEDED', 'FAILED', 'CANCELLED'].includes(status.state), true),
    ).subscribe(status => {
      if (status && this.createdProposal()?.job_id === job) { this.jobStatus.set(status); this.jobError.set(null); }
    });
    this.requests.add(this.jobWatch);
  }
}

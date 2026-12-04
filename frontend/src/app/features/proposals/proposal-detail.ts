import { DatePipe } from '@angular/common';
import { HttpErrorResponse } from '@angular/common/http';
import { ChangeDetectionStrategy, Component, effect, inject, OnDestroy, signal, untracked } from '@angular/core';
import { ActivatedRoute, RouterLink } from '@angular/router';
import { toSignal } from '@angular/core/rxjs-interop';
import { Subscription } from 'rxjs';
import { ProposalApi, ProposalDetail } from '../../core/api/proposal-api';
import { SessionState } from '../../core/auth/session-state';
import { ProposalDetailState } from './proposal-state';
import { preparationError, stateLabel } from './proposal-labels';
import { RefRefreshState } from './ref-refresh-state';
import { BaseUpdateState } from './base-update-state';

@Component({
  selector: 'app-proposal-detail', imports: [DatePipe, RouterLink], providers: [ProposalDetailState, RefRefreshState, BaseUpdateState],
  changeDetection: ChangeDetectionStrategy.OnPush, templateUrl: './proposal-detail.html', styleUrl: './proposal-detail.css',
})
export class ProposalDetailPage implements OnDestroy {
  readonly session = inject(SessionState);
  readonly state = inject(ProposalDetailState);
  readonly refRefresh = inject(RefRefreshState);
  readonly baseUpdate = inject(BaseUpdateState);
  private readonly proposalApi = inject(ProposalApi);
  private lifecycleRequest?: Subscription;
  readonly closeReason = signal('');
  readonly lifecycleBusy = signal(false);
  readonly lifecycleError = signal<string | null>(null);
  readonly lifecycleMessage = signal<string | null>(null);
  private readonly route = inject(ActivatedRoute);
  private readonly params = toSignal(this.route.paramMap, { initialValue: this.route.snapshot.paramMap });
  readonly stateLabel = stateLabel;
  readonly preparationError = preparationError;
  constructor() {
    effect(() => {
      const profile = this.session.profile(); const id = this.params().get('id');
      untracked(() => {
        if (profile && id) { this.refRefresh.scope(profile.user_id, id); this.baseUpdate.scope(profile.user_id, id); this.state.load(id); }
        else { this.refRefresh.clear(); this.baseUpdate.clear(); this.state.clear(); }
      });
    });
    effect(() => { if (this.refRefresh.completed()) untracked(() => this.refresh()); });
    effect(() => { if (this.refRefresh.authRequired()) untracked(() => this.session.refresh()); });
    effect(() => { if (this.baseUpdate.completed()) untracked(() => this.refresh()); });
    effect(() => { if (this.baseUpdate.authRequired()) untracked(() => this.session.refresh()); });
    effect(() => {
      if (this.refRefresh.denied()) untracked(() => { this.state.clear(); this.state.error.set(this.refRefresh.error()); });
    });
  }
  isAdmin(): boolean { const memberships = this.session.profile()?.memberships; return Array.isArray(memberships) && memberships.some(m => m.role === 'ADMIN'); }
  refresh(): void {
    const id = this.params().get('id'), actor = this.session.profile()?.user_id;
    if (id && actor) { this.refRefresh.scope(actor, id); this.state.load(id); }
  }
  closeProposal(proposal: ProposalDetail): void {
    const actor = this.session.profile()?.user_id, reason = this.closeReason().trim();
    if (!actor || !proposal.capabilities.can_close || !reason || reason.length > 1000 || this.lifecycleBusy()) return;
    this.lifecycleRequest?.unsubscribe(); this.lifecycleBusy.set(true); this.lifecycleError.set(null); this.lifecycleMessage.set(null);
    this.lifecycleRequest = this.proposalApi.closeProposal(proposal.proposal_id, actor, proposal.version, reason).subscribe({
      next: result => {
        this.lifecycleBusy.set(false);
        if (result.proposal_id !== proposal.proposal_id || result.state !== 'CLOSED' || result.version !== proposal.version + 1 || result.head_sha !== proposal.head_sha) {
          this.lifecycleError.set('תוצאת הסגירה אינה תואמת לגרסת ההצעה. יש לבדוק את המצב מחדש.'); return;
        }
        this.closeReason.set(''); this.lifecycleMessage.set('ההצעה נסגרה. הענף, הדיונים והיסטוריית הסקירה נשמרו.'); this.refresh();
      },
      error: error => { this.lifecycleBusy.set(false); this.lifecycleError.set(error instanceof HttpErrorResponse ? error.error?.error?.message_he ?? 'לא ניתן לסגור את ההצעה.' : 'לא ניתן לסגור את ההצעה.'); },
    });
  }
  reopenProposal(proposal: ProposalDetail): void {
    const actor = this.session.profile()?.user_id;
    if (!actor || !proposal.capabilities.can_reopen || !proposal.head_sha || this.lifecycleBusy()) return;
    this.lifecycleRequest?.unsubscribe(); this.lifecycleBusy.set(true); this.lifecycleError.set(null); this.lifecycleMessage.set(null);
    this.lifecycleRequest = this.proposalApi.reopenProposal(proposal.proposal_id, actor, proposal.version, proposal.head_sha).subscribe({
      next: result => {
        if (result.proposal_id !== proposal.proposal_id || !['DRAFT', 'IN_REVIEW'].includes(result.state) || result.version !== proposal.version + 1 || result.head_sha !== proposal.head_sha) {
          this.lifecycleBusy.set(false); this.lifecycleError.set('תוצאת הפתיחה מחדש אינה תואמת לגרסת ההצעה. יש לבדוק את המצב מחדש.'); return;
        }
        this.lifecycleBusy.set(false); this.lifecycleMessage.set('ההצעה נפתחה מחדש לאחר אימות הענף. נדרשת סקירה חדשה.'); this.refresh();
      },
      error: error => { this.lifecycleBusy.set(false); this.lifecycleError.set(error instanceof HttpErrorResponse ? error.error?.error?.message_he ?? 'לא ניתן לפתוח מחדש את ההצעה.' : 'לא ניתן לפתוח מחדש את ההצעה.'); },
    });
  }
  ngOnDestroy(): void { this.lifecycleRequest?.unsubscribe(); this.refRefresh.clear(); this.baseUpdate.clear(); this.state.clear(); }
}

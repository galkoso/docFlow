import { ChangeDetectionStrategy, Component, effect, inject, OnDestroy, untracked } from '@angular/core';
import { DatePipe } from '@angular/common';
import { ActivatedRoute, RouterLink } from '@angular/router';
import { toSignal } from '@angular/core/rxjs-interop';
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
  ngOnDestroy(): void { this.refRefresh.clear(); this.baseUpdate.clear(); this.state.clear(); }
}

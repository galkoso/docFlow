import { signal } from '@angular/core';
import { TestBed } from '@angular/core/testing';
import { provideRouter } from '@angular/router';
import { of } from 'rxjs';
import { SessionState } from '../../core/auth/session-state';
import { ProposalApi } from '../../core/api/proposal-api';
import { HistoryApi } from '../../core/api/history-api';
import { History } from './history';

describe('Merge history restoration preview', () => {
  it('loads only after authentication, displays the inverse plan and tracks the accepted restoration job', async () => {
    const profile = signal<{ user_id: string } | null>({ user_id: 'actor' });
    const choices = vi.fn().mockReturnValue(of({ repositories: [{ repository_id: 'repo', can_create: true, default_branch: 'main' }], teams: [], owners: [] }));
    const merges = vi.fn().mockReturnValue(of([{ proposal_id: 'p', number: 9, title: 'Catalog update', branch: 'change/catalog', merge_commit_sha: 'a'.repeat(40), observed_main_sha: 'b'.repeat(40), merged_at: '2026-12-01T12:00:00Z' }]));
    const plan = { merge_commit_sha: 'a'.repeat(40), before_commit_sha: 'c'.repeat(40), current_main_sha: 'b'.repeat(40), plan_fingerprint: 'f'.repeat(64), restore_bytes: 24, changes: [{ action: 'restore' as const, path: 'catalog/order.json', size: 24 }] };
    const preview = vi.fn().mockReturnValue(of(plan));
    const createProposal = vi.fn().mockReturnValue(of({ proposal_id: 'proposal', number: 10, operation_id: 'operation', job_id: 'job' }));
    const restorationJob = vi.fn().mockReturnValue(of({ job_id: 'job', state: 'SUCCEEDED', attempts: 1, result: {} }));
    TestBed.configureTestingModule({ imports: [History], providers: [provideRouter([]),
      { provide: SessionState, useValue: { profile, status: signal('authenticated'), refresh: vi.fn() } },
      { provide: ProposalApi, useValue: { choices } }, { provide: HistoryApi, useValue: { merges, preview, createProposal, restorationJob } },
    ] });
    const fixture = TestBed.createComponent(History);
    try {
      fixture.detectChanges();
      expect(choices).toHaveBeenCalledOnce();
      const repository = fixture.nativeElement.querySelector('select') as HTMLSelectElement;
      repository.value = 'repo'; repository.dispatchEvent(new Event('change')); fixture.detectChanges();
      expect(merges).toHaveBeenCalledWith('repo'); fixture.detectChanges();
      const button = [...fixture.nativeElement.querySelectorAll('button')].find((item: HTMLButtonElement) => item.textContent?.includes('בדיקת שחזור')) as HTMLButtonElement;
      button.click(); fixture.detectChanges();
      expect(preview).toHaveBeenCalledWith('repo', 'a'.repeat(40));
      expect(fixture.nativeElement.textContent).toContain('catalog/order.json');
      const create = [...fixture.nativeElement.querySelectorAll('button')].find((item: HTMLButtonElement) => item.textContent?.includes('פתיחת הצעת שחזור')) as HTMLButtonElement;
      create.click(); fixture.detectChanges();
      expect(createProposal).toHaveBeenCalledWith('a'.repeat(40), 'repo', plan, 'actor', expect.any(String));
      await new Promise(resolve => setTimeout(resolve, 5)); fixture.detectChanges();
      expect(restorationJob).toHaveBeenCalledWith('job');
      expect(fixture.nativeElement.textContent).toContain('הצעת השחזור מוכנה לבדיקה');
    } finally { fixture.destroy(); }
  });
});

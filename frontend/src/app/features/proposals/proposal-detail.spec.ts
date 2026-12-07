import { signal } from '@angular/core';
import { TestBed } from '@angular/core/testing';
import { provideHttpClient } from '@angular/common/http';
import { HttpTestingController, provideHttpClientTesting } from '@angular/common/http/testing';
import { provideRouter } from '@angular/router';
import { RouterTestingHarness } from '@angular/router/testing';
import { SessionState } from '../../core/auth/session-state';
import { ProposalDetailPage } from './proposal-detail';
import { ProposalDetail } from '../../core/api/proposal-api';
const id = '11111111-1111-4111-8111-111111111111';
const root = '/api/v1/proposals/proposal';
const detail: ProposalDetail = {
  proposal_id: 'proposal', repository_id: 'repo', number: 1, title: 'הצעה לבדיקת רענון', branch: 'change/refresh', state: 'DRAFT',
  owner_id: 'actor', owner_name: 'בעלים', team_id: 'team', team_name: 'צוות', version: 1, target_branch: 'main', updated_at: '2026-12-01T00:00:00Z',
  base_sha: 'a'.repeat(40), head_sha: 'a'.repeat(40), target_sha: 'a'.repeat(40), description: 'תיאור פרטי של הצעת השינוי', author_id: 'actor',
  initial_mode: 'manual', ui_impact: 'undecided', delivery_status: 'PLANNED', links: [], capabilities: { can_edit: true, can_close: false, can_reopen: false, can_attest_development: false, can_attest_product: false },
  synchronization: { state: 'in_sync' },
};
describe('Proposal detail Git refresh', () => {
  afterEach(() => vi.useRealTimers());
  async function create(conflictManifest?: unknown, proposalDetail: ProposalDetail = detail) {
    const profile = signal<{ user_id: string } | null>({ user_id: 'actor' });
    TestBed.configureTestingModule({ providers: [provideHttpClient(), provideHttpClientTesting(),
      provideRouter([{ path: 'changes/:id', component: ProposalDetailPage }]),
      { provide: SessionState, useValue: { profile, status: () => 'authenticated', refresh: vi.fn() } }],
    });
    const harness = await RouterTestingHarness.create();
    const page = await harness.navigateByUrl('/changes/proposal', ProposalDetailPage);
    const http = TestBed.inject(HttpTestingController);
    const summary = http.expectOne(`${root}/conflicts`);
    if (conflictManifest) {
      summary.flush({ proposal_id: 'proposal', recorded_at: '2026-12-04T00:00:00Z', conflict_manifest: conflictManifest });
      http.expectOne(`${root}/conflicts/content?path=docs/a.md`).flush({ path: 'docs/a.md', base: 'base', ours: 'proposal', theirs: 'main' });
    } else summary.flush({}, { status: 404, statusText: 'Not Found' });
    http.expectOne(root).flush(proposalDetail); harness.detectChanges();
    const button = () => [...harness.routeNativeElement!.querySelectorAll('button')].find(b => b.textContent?.trim() === 'רענון מ־Git')!;
    return { profile, harness, page, http, button };
  }
  it('offers explicit reconciliation and reloads metadata only after the observation receipt', async () => {
    const { harness, page, http, button } = await create(); vi.useFakeTimers(); const refresh = button(); refresh.click(); harness.detectChanges();
    expect(refresh.disabled).toBe(true);
    http.expectOne(`${root}/ref-refresh`).flush({ proposal_id: 'proposal', request_id: id, state: 'ACCEPTED' });
    http.expectOne(`${root}/ref-refresh/${id}`).flush({ proposal_id: 'proposal', request_id: id, state: 'QUEUED' });
    harness.detectChanges(); expect(harness.routeNativeElement!.textContent).toContain('ממתינה לבדיקת Git');
    http.expectNone(root); vi.advanceTimersByTime(10000);
    http.expectOne(`${root}/ref-refresh/${id}`).flush({ proposal_id: 'proposal', request_id: id, state: 'OBSERVED' });
    harness.detectChanges(); http.expectOne(root).flush({ ...detail, target_sha: 'b'.repeat(40) }); harness.detectChanges();
    expect(page.state.detail()?.target_sha).toBe('b'.repeat(40)); page.ngOnDestroy(); http.verify();
  });
  it('purges proposal metadata if refresh status reports revoked access', async () => {
    const { harness, page, http, button } = await create(); button().click();
    http.expectOne(`${root}/ref-refresh`).flush({ proposal_id: 'proposal', request_id: id, state: 'ACCEPTED' });
    http.expectOne(`${root}/ref-refresh/${id}`).flush({}, { status: 404, statusText: 'Not Found' }); harness.detectChanges();
    expect(page.state.detail()).toBeNull(); expect(harness.routeNativeElement!.textContent).not.toContain(detail.title);
    page.ngOnDestroy(); http.verify();
  });
  it('closes with a reason and expected version, then reloads the retained proposal', async () => {
    const editable = { ...detail, capabilities: { ...detail.capabilities, can_close: true } };
    const { harness, page, http } = await create(undefined, editable);
    const reason = harness.routeNativeElement!.querySelector<HTMLTextAreaElement>('#proposal-close-reason')!;
    reason.value = 'הצורך בוטל לאחר תיאום'; reason.dispatchEvent(new Event('input')); harness.detectChanges();
    const close = [...harness.routeNativeElement!.querySelectorAll('button')].find(button => button.textContent?.trim() === 'סגירת הצעה')!;
    expect(close.disabled).toBe(false); close.click();
    const request = http.expectOne('/api/v1/proposals/proposal/close');
    expect(request.request.body).toEqual({ expected_version: editable.version, reason: 'הצורך בוטל לאחר תיאום' });
    expect(request.request.headers.get('X-Expected-Actor')).toBe('actor');
    request.flush({ proposal_id: 'proposal', state: 'CLOSED', version: editable.version + 1, head_sha: editable.head_sha });
    const reload = http.expectOne(root); reload.flush({ ...editable, state: 'CLOSED', version: editable.version + 1,
      capabilities: { ...editable.capabilities, can_close: false } });
    harness.detectChanges(); expect(harness.routeNativeElement!.textContent).toContain('ההצעה נסגרה');
    page.ngOnDestroy(); http.verify();
  });
  it('records a product release reference and reloads the delivery status', async () => {
    const implemented = { ...detail, state: 'MERGED', delivery_status: 'IMPLEMENTED', capabilities: { ...detail.capabilities, can_attest_product: true } };
    const { harness, page, http } = await create(undefined, implemented);
    const input = harness.routeNativeElement!.querySelector<HTMLInputElement>('#delivery-release-evidence')!;
    input.value = 'https://releases.example.test/1.2.3'; input.dispatchEvent(new Event('input')); harness.detectChanges();
    const button = [...harness.routeNativeElement!.querySelectorAll('button')].find(item => item.textContent?.trim() === 'סימון כשוחרר')!;
    expect(button.disabled).toBe(false); button.click();
    const request = http.expectOne('/api/v1/proposals/proposal/delivery');
    expect(request.request.body).toMatchObject({ expected_version: implemented.version, status: 'RELEASED', evidence_reference: input.value });
    request.flush({ proposal_id: 'proposal', request_id: request.request.body.request_id, status: 'RELEASED', version: implemented.version + 1, changed: true, replayed: false });
    http.expectOne(root).flush({ ...implemented, delivery_status: 'RELEASED', version: implemented.version + 1 });
    harness.detectChanges(); expect(harness.routeNativeElement!.textContent).toContain('RELEASED');
    page.ngOnDestroy(); http.verify();
  });
  it('keeps pinned conflict stages visible while opening the proposal editor in another tab', async () => {
    const { harness, page, http } = await create({ state: 'CONFLICT', base_sha: 'b'.repeat(40),
      ours_sha: 'a'.repeat(40), theirs_sha: 'c'.repeat(40), files: [{ path: 'docs/a.md',
        base_blob_sha: 'd'.repeat(40), ours_blob_sha: 'e'.repeat(40), theirs_blob_sha: 'f'.repeat(40) }] });
    harness.detectChanges();
    const text = harness.routeNativeElement!.textContent;
    expect(text).toContain('base'); expect(text).toContain('proposal'); expect(text).toContain('main');
    expect(text).toContain('ערכו את הקובץ המתנגש');
    const edit = harness.routeNativeElement!.querySelector<HTMLAnchorElement>('a.button[target="_blank"]');
    expect(edit?.textContent).toContain('פתיחת ענף ההצעה לעריכה');
    expect(edit?.getAttribute('target')).toBe('_blank');
    expect(edit?.getAttribute('rel')).toContain('noopener');
    page.ngOnDestroy(); http.verify();
  });
  it('reloads superseded refresh context and displays external merge provenance', async () => {
    const { harness, page, http, button } = await create(); button().click();
    http.expectOne(`${root}/ref-refresh`).flush({ proposal_id: 'proposal', request_id: id, state: 'ACCEPTED' });
    http.expectOne(`${root}/ref-refresh/${id}`).flush({ proposal_id: 'proposal', request_id: id, state: 'SUPERSEDED' });
    harness.detectChanges(); http.expectOne(root).flush({ ...detail, state: 'MERGED', provider_workflow: { blocked: true,
      last_transition: { transition_id: id, observation_id: id, kind: 'MERGED', applied_state: 'MERGED', pr_number: '9',
        url: 'https://github.com/synthetic/specs/pull/9', head_sha: 'a'.repeat(40), merge_commit_sha: 'b'.repeat(40),
        main_sha: 'b'.repeat(40), recorded_at: '2026-12-02T00:00:00Z' } } });
    harness.detectChanges(); const text = harness.routeNativeElement!.textContent;
    expect(text).toContain('מיזוג מחוץ לאתר'); expect(text).toContain('אינו אישור שחרור');
    expect(harness.routeNativeElement!.querySelector('bdi')?.textContent).toBe(detail.branch);
    expect(button()).toBeUndefined(); expect(page.state.detail()?.state).toBe('MERGED');
    page.ngOnDestroy(); http.verify();
  });
  it('shows a durable import repair report without offering apply', async () => {
    const { harness, page, http } = await create();
    page.loadImportPreview('proposal', 'actor', id);
    http.expectOne(`${root}/imports/${id}`).flush({
      import_session_id: id, bundle_id: id, expected_head_sha: 'a'.repeat(40), preview_digest: '',
      state: 'NEEDS_REPAIR', summary: 'Declared files are missing.', actions: [], conflicts: [],
      findings: [{ code: 'IMPORT_FILE_MISSING', path: 'files/docs/a.md' }], imported_questions: [],
    });
    harness.detectChanges();
    const text = harness.routeNativeElement!.textContent;
    expect(text).toContain('נדרש תיקון לפני תצוגה מקדימה');
    expect(text).toContain('files/docs/a.md');
    expect(text).toContain('לא בוצע Commit');
    expect(text).not.toContain('החלת הבחירות ב־Commit אחד');
    page.ngOnDestroy(); http.verify();
  });
  it('shows safe path and code details for selected import validation blockers', async () => {
    const { harness, page, http } = await create();
    page.importSessionId.set(id);
    page.importPreview.set({ import_session_id: id, bundle_id: id, expected_head_sha: 'a'.repeat(40),
      preview_digest: 'b'.repeat(64), state: 'READY', summary: 'Updated two documents',
      actions: [{ action_id: '0', action: 'update', path: 'docs/b.md', document_id: 'DOC-B',
        before: 'before', after: 'after', requires_delete_confirmation: false }],
      conflicts: [], findings: [], imported_questions: [] });
    page.importSelection.set({ '0': true });
    page.applyImport(detail);
    const request = http.expectOne(`${root}/imports/${id}/apply`);
    expect(request.request.body.action_ids).toEqual(['0']);
    request.flush({ error: { code: 'IMPORT_VALIDATION_FAILED', message_he: 'נמצאו חסמים.', retryable: false,
      trace_id: id, field_errors: {}, details: { findings: [{ code: 'DOCUMENT_REFERENCE_MISSING',
        path: 'docs/b.md', severity: 'blocker' }], findings_total: 1, blockers_total: 1, findings_truncated: false } } },
    { status: 422, statusText: 'Unprocessable Entity' });
    harness.detectChanges();
    const element: HTMLElement = harness.routeNativeElement!;
    expect(element.textContent).toContain('הפעולות שנבחרו עדיין לא תקינות');
    expect(element.textContent).toContain('DOCUMENT_REFERENCE_MISSING');
    expect(element.textContent).toContain('docs/b.md');
    expect(element.textContent).toContain('לא בוצע Commit');
    const checkbox = element.querySelector<HTMLInputElement>('.import-change input[type="checkbox"]')!;
    checkbox.checked = false; checkbox.dispatchEvent(new Event('change')); harness.detectChanges();
    expect(element.textContent).not.toContain('הפעולות שנבחרו עדיין לא תקינות');
    page.ngOnDestroy(); http.verify();
  });
});

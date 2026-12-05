import { TestBed } from '@angular/core/testing';
import { provideHttpClient } from '@angular/common/http';
import { provideHttpClientTesting, HttpTestingController } from '@angular/common/http/testing';
import { provideRouter } from '@angular/router';
import { signal } from '@angular/core';
import { SessionState } from '../../core/auth/session-state';
import { Settings } from './settings';

describe('Settings native enforcement report', () => {
  let http: HttpTestingController;
  const session = {
    status: signal('authenticated'),
    profile: signal({ user_id: 'admin-1', memberships: [{ role: 'ADMIN', organization_id: 'org-1', review_domains: [] }] }),
    logoutEpoch: signal(0),
  };

  beforeEach(() => {
    session.status.set('authenticated');
    session.profile.set({ user_id: 'admin-1', memberships: [{ role: 'ADMIN', organization_id: 'org-1', review_domains: [] }] });
    TestBed.configureTestingModule({
      imports: [Settings],
      providers: [provideHttpClient(), provideHttpClientTesting(), provideRouter([]), { provide: SessionState, useValue: session }],
    });
    http = TestBed.inject(HttpTestingController);
  });

  afterEach(() => http.verify());

  function loadPolicy() {
    const request = http.expectOne('/api/v1/organizations/org-1/external-ai-export-policy');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('admin-1');
    request.flush({ enabled: true });
  }

  it('loads repositories and renders only the server report evidence', () => {
    const fixture = TestBed.createComponent(Settings);
    fixture.detectChanges();
    loadPolicy();
    http.expectOne('/api/v1/repositories').flush({ repositories: [{ repository_id: 'repo-1', can_create: false, default_branch: 'main' }] });
    fixture.detectChanges();
    const button = [...fixture.nativeElement.querySelectorAll('button')].find((item: HTMLButtonElement) => item.textContent?.includes('בדיקת מדיניות')) as HTMLButtonElement;
    button.click();
    fixture.detectChanges();
    const request = http.expectOne('/api/v1/admin/repositories/repo-1/enforcement');
    expect(request.request.method).toBe('GET');
    request.flush({
      repository_id: 'repo-1', repository_version: 3, app_id: '7', checked_at_unix: 123,
      fully_enforced: false, squash_enabled: true, hidden_bypass_lists: true,
      assessment: { required_pull_request: true, app_bound_policy_check: false, up_to_date_target: true,
        app_only_updates: false, force_push_blocked: true, deletion_blocked: true, squash_configured: true, hidden_bypass_lists: true },
    });
    fixture.detectChanges();
    expect(fixture.nativeElement.textContent).toContain('לא הוכחו כל דרישות ההגנה');
    expect(fixture.nativeElement.textContent).toContain('בדיקת מדיניות קשורה ל־App הנכון');
    expect(fixture.nativeElement.textContent).toContain('כללי הענף מאפשרים squash');
    expect(fixture.nativeElement.textContent).toContain('חלק מרשימות העקיפה אינן גלויות');
    fixture.destroy();
  });

  it('clears the report when Admin membership is lost', () => {
    const fixture = TestBed.createComponent(Settings);
    fixture.detectChanges();
    loadPolicy();
    http.expectOne('/api/v1/repositories').flush({ repositories: [{ repository_id: 'repo-1', can_create: false, default_branch: 'main' }] });
    fixture.detectChanges();
    session.profile.set({ user_id: 'admin-1', memberships: [{ role: 'CONTRIBUTOR', organization_id: 'org-1', review_domains: [] }] });
    fixture.detectChanges();
    expect(fixture.nativeElement.textContent).toContain('זמינה למנהלי סביבת העבודה בלבד');
    expect(fixture.nativeElement.textContent).not.toContain('בדיקת מדיניות עכשיו');
    fixture.destroy();
  });

  it('registers a GitHub repository from the Admin settings form', () => {
    const fixture = TestBed.createComponent(Settings);
    fixture.detectChanges();
    loadPolicy();
    http.expectOne('/api/v1/repositories').flush({ repositories: [] });
    const fill = (id: string, value: string) => {
      const input: HTMLInputElement = fixture.nativeElement.querySelector(`#${id}`);
      input.value = value;
      input.dispatchEvent(new Event('input'));
    };
    fill('github-repository-id', '43');
    fill('github-installation-id', '7');
    fill('github-full-name', 'example/service');
    fixture.detectChanges();
    const button = [...fixture.nativeElement.querySelectorAll('button')].find((item: HTMLButtonElement) => item.textContent?.includes('אימות ורישום')) as HTMLButtonElement;
    expect(button.disabled).toBe(false);
    button.click();
    const request = http.expectOne('/api/v1/organizations/org-1/development-repositories');
    expect(request.request.method).toBe('POST');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('admin-1');
    expect(request.request.body).toEqual({ remote_id: 43, installation_id: 7, github_full_name: 'example/service' });
    request.flush({ id: 'registered-1', github_full_name: 'example/service', remote_id: 43, installation_id: 7 });
    fixture.detectChanges();
    expect(fixture.nativeElement.textContent).toContain('אומת ונרשם');
    fixture.destroy();
  });

  it('updates external export policy from the Admin control', () => {
    const fixture = TestBed.createComponent(Settings);
    fixture.detectChanges();
    loadPolicy();
    http.expectOne('/api/v1/repositories').flush({ repositories: [] });
    const checkbox: HTMLInputElement = fixture.nativeElement.querySelector('#export-policy-title + p + label input');
    checkbox.checked = false;
    checkbox.dispatchEvent(new Event('change'));
    const request = http.expectOne('/api/v1/organizations/org-1/external-ai-export-policy');
    expect(request.request.method).toBe('PUT');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('admin-1');
    expect(request.request.body).toEqual({ enabled: false });
    request.flush({ enabled: false });
    fixture.detectChanges();
    expect(fixture.nativeElement.textContent).toContain('המדיניות נשמרה');
    fixture.destroy();
  });

  it('cancels a policy read when the selected organization changes', () => {
    session.profile.set({ user_id: 'admin-1', memberships: [
      { role: 'ADMIN', organization_id: 'org-1', review_domains: [] },
      { role: 'ADMIN', organization_id: 'org-2', review_domains: [] },
    ] });
    const fixture = TestBed.createComponent(Settings);
    fixture.detectChanges();
    const first = http.expectOne('/api/v1/organizations/org-1/external-ai-export-policy');
    http.expectOne('/api/v1/repositories').flush({ repositories: [] });
    const select: HTMLSelectElement = fixture.nativeElement.querySelector('#registration-organization');
    select.value = 'org-2';
    select.dispatchEvent(new Event('change'));
    expect(first.cancelled).toBe(true);
    http.expectOne('/api/v1/organizations/org-2/external-ai-export-policy').flush({ enabled: false });
    fixture.detectChanges();
    const checkbox: HTMLInputElement = fixture.nativeElement.querySelector('#export-policy-title + p + label input');
    expect(checkbox.checked).toBe(false);
    fixture.destroy();
  });
});

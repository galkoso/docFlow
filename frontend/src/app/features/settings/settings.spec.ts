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
    profile: signal({ memberships: [{ role: 'ADMIN', organization_id: 'org-1', review_domains: [] }] }),
    logoutEpoch: signal(0),
  };

  beforeEach(() => {
    session.status.set('authenticated');
    session.profile.set({ memberships: [{ role: 'ADMIN', organization_id: 'org-1', review_domains: [] }] });
    TestBed.configureTestingModule({
      imports: [Settings],
      providers: [provideHttpClient(), provideHttpClientTesting(), provideRouter([]), { provide: SessionState, useValue: session }],
    });
    http = TestBed.inject(HttpTestingController);
  });

  afterEach(() => http.verify());

  it('loads repositories and renders only the server report evidence', () => {
    const fixture = TestBed.createComponent(Settings);
    fixture.detectChanges();
    http.expectOne('/api/v1/repositories').flush({ repositories: [{ repository_id: 'repo-1', can_create: false, default_branch: 'main' }] });
    fixture.detectChanges();
    const button: HTMLButtonElement = fixture.nativeElement.querySelector('button');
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
    http.expectOne('/api/v1/repositories').flush({ repositories: [{ repository_id: 'repo-1', can_create: false, default_branch: 'main' }] });
    fixture.detectChanges();
    session.profile.set({ memberships: [{ role: 'CONTRIBUTOR', organization_id: 'org-1', review_domains: [] }] });
    fixture.detectChanges();
    expect(fixture.nativeElement.textContent).toContain('זמינה למנהלי סביבת העבודה בלבד');
    expect(fixture.nativeElement.textContent).not.toContain('בדיקת מדיניות עכשיו');
    fixture.destroy();
  });
});

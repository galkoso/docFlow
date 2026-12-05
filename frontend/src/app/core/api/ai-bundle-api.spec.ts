import { TestBed } from '@angular/core/testing';
import { provideHttpClient } from '@angular/common/http';
import { HttpTestingController, provideHttpClientTesting } from '@angular/common/http/testing';
import { AiBundleApi, type ExportRequest } from './ai-bundle-api';

describe('AI bundle export API', () => {
  beforeEach(() => TestBed.configureTestingModule({ providers: [provideHttpClient(), provideHttpClientTesting()] }));

  it('reads current export status for the encoded proposal and bundle', () => {
    const api = TestBed.inject(AiBundleApi);
    const http = TestBed.inject(HttpTestingController);
    api.status('actor-1', 'proposal/one', 'bundle/one').subscribe();
    const request = http.expectOne('/api/v1/proposals/proposal%2Fone/exports/bundle%2Fone');
    expect(request.request.method).toBe('GET');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('actor-1');
    request.flush({ bundle_id: 'bundle', proposal_id: 'proposal', state: 'READY', file_count: 1, archive_bytes: 100, character_count: 50, error_code: null, expires_at: '2026-12-05T00:00:00Z' });
    http.verify();
  });

  it('requests a short-lived download URL with the current actor and CSRF token', () => {
    document.cookie = 'XSRF-TOKEN=csrf%2Btoken';
    const api = TestBed.inject(AiBundleApi);
    const http = TestBed.inject(HttpTestingController);
    api.download('actor-1', 'proposal/one', 'bundle/one').subscribe();
    const request = http.expectOne('/api/v1/proposals/proposal%2Fone/exports/bundle%2Fone/download');
    expect(request.request.method).toBe('POST');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('actor-1');
    expect(request.request.headers.get('X-XSRF-TOKEN')).toBe('csrf+token');
    request.flush({ url: 'https://storage.example/signed', expires_in_seconds: 900 });
    http.verify();
  });

  it('sends the captured actor, idempotency key, CSRF token, and typed request', () => {
    document.cookie = 'XSRF-TOKEN=csrf%2Btoken';
    const api = TestBed.inject(AiBundleApi);
    const http = TestBed.inject(HttpTestingController);
    const body: ExportRequest = { expected_head_sha: 'a'.repeat(40), scope: 'full', related_document_ids: ['DOC-ONE'] };

    api.reserve('actor-1', 'proposal/one', 'export-key', body).subscribe();
    const request = http.expectOne('/api/v1/proposals/proposal%2Fone/exports');
    expect(request.request.method).toBe('POST');
    expect(request.request.body).toEqual(body);
    expect(request.request.headers.get('X-Expected-Actor')).toBe('actor-1');
    expect(request.request.headers.get('Idempotency-Key')).toBe('export-key');
    expect(request.request.headers.get('X-XSRF-TOKEN')).toBe('csrf+token');
    request.flush({ bundle_id: 'bundle', job_id: 'job', proposal_id: 'proposal', replayed: false, state: 'PREPARING' });
    http.verify();
  });
});

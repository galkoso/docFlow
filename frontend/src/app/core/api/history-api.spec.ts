import { TestBed } from '@angular/core/testing';
import { provideHttpClient } from '@angular/common/http';
import { HttpTestingController, provideHttpClientTesting } from '@angular/common/http/testing';
import { HistoryApi } from './history-api';

describe('History API', () => {
  it('loads merge history and requests a read-only preview for an encoded repository and commit', () => {
    TestBed.configureTestingModule({ providers: [provideHttpClient(), provideHttpClientTesting()] });
    const api = TestBed.inject(HistoryApi), http = TestBed.inject(HttpTestingController);
    api.merges('repo/one').subscribe();
    const list = http.expectOne(req => req.url === '/api/v1/history' && req.params.get('repository_id') === 'repo/one');
    expect(list.request.method).toBe('GET'); list.flush([]);
    api.preview('repo/one', 'sha/with?reserved').subscribe();
    const preview = http.expectOne('/api/v1/repositories/repo%2Fone/restorations/preview');
    expect(preview.request.method).toBe('POST');
    expect(preview.request.body).toEqual({ merge_commit_sha: 'sha/with?reserved' });
    preview.flush({ merge_commit_sha: 'sha', before_commit_sha: 'base', current_main_sha: 'main', plan_fingerprint: 'f'.repeat(64), restore_bytes: 0, changes: [] });
    api.restorationJob('job/one').subscribe();
    const status = http.expectOne('/api/v1/jobs/job%2Fone/restoration');
    expect(status.request.method).toBe('GET');
    status.flush({ job_id: 'job', state: 'SUCCEEDED', attempts: 1, result: { proposal_id: 'proposal' } });
    http.verify();
  });
});

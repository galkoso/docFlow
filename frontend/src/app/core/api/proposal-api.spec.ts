import { TestBed } from '@angular/core/testing';
import { provideHttpClient } from '@angular/common/http';
import { HttpTestingController, provideHttpClientTesting } from '@angular/common/http/testing';
import { ProposalApi } from './proposal-api';

describe('Proposal base update API', () => {
  it('sends captured proposal refs with actor and idempotency authority', () => {
    TestBed.configureTestingModule({ providers: [provideHttpClient(), provideHttpClientTesting()] });
    const api = TestBed.inject(ProposalApi), http = TestBed.inject(HttpTestingController);
    api.refreshBase('proposal/one', 'actor-one', 'base-update-key', 'a'.repeat(40), 'b'.repeat(40)).subscribe();
    const request = http.expectOne('/api/v1/proposals/proposal%2Fone/refresh-base');
    expect(request.request.method).toBe('POST');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('actor-one');
    expect(request.request.headers.get('Idempotency-Key')).toBe('base-update-key');
    expect(request.request.body).toEqual({ expected_head_sha: 'a'.repeat(40), expected_target_sha: 'b'.repeat(40) });
    request.flush({ job_id: 'job', operation_id: 'operation', proposal_id: 'proposal', replayed: false });
    http.verify();
  });

  it('reads conflict stages by canonical path under the expected actor', () => {
    TestBed.configureTestingModule({ providers: [provideHttpClient(), provideHttpClientTesting()] });
    const api = TestBed.inject(ProposalApi), http = TestBed.inject(HttpTestingController);
    api.conflictContent('proposal-one', 'actor-one', 'docs/overview.md').subscribe();
    const request = http.expectOne('/api/v1/proposals/proposal-one/conflicts/content?path=docs/overview.md');
    expect(request.request.method).toBe('GET');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('actor-one');
    request.flush({ path: 'docs/overview.md', base: 'base', ours: 'ours', theirs: 'theirs' });
    http.verify();
  });

  it('reloads the latest conflict manifest for an authorized proposal member', () => {
    TestBed.configureTestingModule({ providers: [provideHttpClient(), provideHttpClientTesting()] });
    const api = TestBed.inject(ProposalApi), http = TestBed.inject(HttpTestingController);
    api.conflictSummary('proposal-one', 'actor-one').subscribe();
    const request = http.expectOne('/api/v1/proposals/proposal-one/conflicts');
    expect(request.request.method).toBe('GET');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('actor-one');
    request.flush({ proposal_id: 'proposal-one', recorded_at: '2026-12-04T00:00:00Z', conflict_manifest: { state: 'CONFLICT' } });
    http.verify();
  });
});

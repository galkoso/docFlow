import { TestBed } from '@angular/core/testing';
import { provideHttpClient } from '@angular/common/http';
import { HttpTestingController, provideHttpClientTesting } from '@angular/common/http/testing';
import { RefRefreshState } from './ref-refresh-state';
const id = '11111111-1111-4111-8111-111111111111';
const nextId = '22222222-2222-4222-8222-222222222222';
const url = '/api/v1/proposals/proposal/ref-refresh';
const status = `${url}/${id}`;
function result(state: string, request = id) { return { proposal_id: 'proposal', request_id: request, state }; }
describe('Explicit Git ref refresh', () => {
  let state: RefRefreshState;
  let http: HttpTestingController;
  beforeEach(() => {
    vi.useFakeTimers();
    TestBed.configureTestingModule({ providers: [provideHttpClient(), provideHttpClientTesting(), RefRefreshState] });
    state = TestBed.inject(RefRefreshState); http = TestBed.inject(HttpTestingController); state.scope('actor', 'proposal');
  });
  afterEach(() => { state.clear(); http.verify(); vi.useRealTimers(); });
  function accept() { state.refresh(); http.expectOne(url).flush(result('ACCEPTED')); }
  it('queues one actor-bound empty request and reports completion only after observation', () => {
    state.refresh(); state.refresh(); const post = http.expectOne(url);
    expect(post.request.method).toBe('POST'); expect(post.request.body).toEqual({});
    expect(post.request.headers.get('X-Expected-Actor')).toBe('actor'); expect(post.request.headers.get('Idempotency-Key')).toBeTruthy();
    post.flush(result('ACCEPTED')); expect(state.completed()).toBeNull();
    http.expectOne(status).flush(result('QUEUED')); expect(state.busy()).toBe(true);
    vi.advanceTimersByTime(2000); http.expectOne(status).flush(result('RUNNING')); expect(state.completed()).toBeNull();
    vi.advanceTimersByTime(2000); http.expectOne(status).flush(result('OBSERVED'));
    expect(state.completed()).toBe(id); expect(state.busy()).toBe(false);
    state.refresh(); http.expectOne(url).flush(result('ACCEPTED', nextId));
    http.expectOne(`${url}/${nextId}`).flush(result('SUPERSEDED', nextId)); expect(state.phase()).toBe('SUPERSEDED'); expect(state.completed()).toBe(nextId);
  });
  it('preserves the original idempotency key after a lost acceptance response', () => {
    state.refresh(); const first = http.expectOne(url); const key = first.request.headers.get('Idempotency-Key');
    first.flush({}, { status: 503, statusText: 'Unavailable' }); expect(state.phase()).toBe('UNCERTAIN');
    state.refresh(); const retry = http.expectOne(url); expect(retry.request.headers.get('Idempotency-Key')).toBe(key);
    retry.flush(result('ACCEPTED')); http.expectOne(status).flush(result('OBSERVED')); expect(state.completed()).toBe(id);
  });
  it('retries an accepted request with GET only, including provider deferral', () => {
    accept(); http.expectOne(status).flush(result('DEFERRED'));
    vi.advanceTimersByTime(2000); http.expectOne(status).flush({}, { status: 503, statusText: 'Unavailable' });
    expect(state.busy()).toBe(false); state.refresh(); http.expectNone(req => req.method === 'POST');
    http.expectOne(status).flush(result('OBSERVED')); expect(state.completed()).toBe(id);
  });
  it('cancels active status reads and timers on account or proposal change without submitting as a new actor', () => {
    accept(); const old = http.expectOne(status); state.scope('other-actor', 'other-proposal');
    expect(old.cancelled).toBe(true); expect(state.phase()).toBe(''); expect(state.completed()).toBeNull();
    vi.advanceTimersByTime(20000); http.expectNone(() => true);
    state.refresh(); const post = http.expectOne('/api/v1/proposals/other-proposal/ref-refresh');
    expect(post.request.headers.get('X-Expected-Actor')).toBe('other-actor'); state.clear(); expect(post.cancelled).toBe(true);
  });
  it('rejects mismatched or invented responses without adopting another request', () => {
    state.refresh(); const post = http.expectOne(url); const key = post.request.headers.get('Idempotency-Key');
    post.flush({ ...result('ACCEPTED'), proposal_id: 'other' }); expect(state.completed()).toBeNull(); expect(state.error()).toBeTruthy();
    state.refresh(); const retry = http.expectOne(url); expect(retry.request.headers.get('Idempotency-Key')).toBe(key);
    retry.flush(result('ACCEPTED')); http.expectOne(status).flush(result('OBSERVED', nextId));
    expect(state.completed()).toBeNull(); state.refresh(); http.expectNone(req => req.method === 'POST');
    http.expectOne(status).flush(result('INVENTED')); expect(state.completed()).toBeNull();
  });
  it('bounds automatic polling and keeps the accepted receipt for manual status checks', () => {
    accept(); http.expectOne(status).flush(result('QUEUED'));
    for (let i = 0; i < 90; i++) { vi.advanceTimersByTime(10000); http.expectOne(status).flush(result('QUEUED')); }
    expect(state.busy()).toBe(false); vi.advanceTimersByTime(20000); http.expectNone(() => true);
    state.refresh(); http.expectOne(status).flush(result('OBSERVED')); http.expectNone(req => req.method === 'POST');
  });
  it('drops private receipt state on denied access and asks to recheck changed identity', () => {
    accept(); http.expectOne(status).flush({ error: { code: 'SESSION_IDENTITY_CHANGED' } }, { status: 409, statusText: 'Conflict' });
    expect(state.authRequired()).toBe(true); expect(state.completed()).toBeNull(); expect(state.phase()).toBe('');
    state.refresh(); http.expectNone(() => true);
  });
});

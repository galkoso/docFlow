import { provideHttpClient } from '@angular/common/http';
import { provideHttpClientTesting, HttpTestingController } from '@angular/common/http/testing';
import { TestBed } from '@angular/core/testing';
import { DevelopmentRepositoryApi } from './development-repository-api';

describe('DevelopmentRepositoryApi', () => {
  let http: HttpTestingController;
  let api: DevelopmentRepositoryApi;

  beforeEach(() => {
    TestBed.configureTestingModule({ providers: [provideHttpClient(), provideHttpClientTesting()] });
    http = TestBed.inject(HttpTestingController);
    api = TestBed.inject(DevelopmentRepositoryApi);
  });

  afterEach(() => http.verify());

  it('posts the provider identifiers and actor to the selected organization', () => {
    api.register('org-1', { remote_id: 43, installation_id: 7, github_full_name: 'example/service' }, 'user-1').subscribe();
    const request = http.expectOne('/api/v1/organizations/org-1/development-repositories');
    expect(request.request.method).toBe('POST');
    expect(request.request.headers.get('X-Expected-Actor')).toBe('user-1');
    expect(request.request.body).toEqual({ remote_id: 43, installation_id: 7, github_full_name: 'example/service' });
    request.flush({ id: 'repo-id', github_full_name: 'example/service', remote_id: 43, installation_id: 7 });
  });
});

import { inject, Injectable } from '@angular/core';
import { HttpClient } from '@angular/common/http';
import type { paths } from './generated/schema';

export type RegisterDevelopmentRepository = paths['/api/v1/organizations/{organization}/development-repositories']['post']['requestBody']['content']['application/json'];
export type RegisteredDevelopmentRepository = paths['/api/v1/organizations/{organization}/development-repositories']['post']['responses'][201]['content']['application/json'];
export type ExternalExportPolicy = paths['/api/v1/organizations/{organization}/external-ai-export-policy']['get']['responses'][200]['content']['application/json'];

@Injectable({ providedIn: 'root' })
export class DevelopmentRepositoryApi {
  private readonly http = inject(HttpClient);

  externalExportPolicy(organization: string, actor: string) {
    return this.http.get<ExternalExportPolicy>(`/api/v1/organizations/${encodeURIComponent(organization)}/external-ai-export-policy`, { headers: { 'X-Expected-Actor': actor } });
  }

  updateExternalExportPolicy(organization: string, enabled: boolean, actor: string) {
    const csrf = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return this.http.put<ExternalExportPolicy>(`/api/v1/organizations/${encodeURIComponent(organization)}/external-ai-export-policy`, { enabled }, { headers: { 'X-Expected-Actor': actor, ...(csrf ? { 'X-XSRF-TOKEN': decodeURIComponent(csrf) } : {}) } });
  }

  register(organization: string, body: RegisterDevelopmentRepository, actor: string) {
    const csrf = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return this.http.post<RegisteredDevelopmentRepository>(
      `/api/v1/organizations/${encodeURIComponent(organization)}/development-repositories`, body,
      { headers: { 'X-Expected-Actor': actor, ...(csrf ? { 'X-XSRF-TOKEN': decodeURIComponent(csrf) } : {}) } },
    );
  }

}

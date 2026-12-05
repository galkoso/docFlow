import { inject, Injectable } from '@angular/core';
import { HttpClient } from '@angular/common/http';
import type { components } from './generated/schema';

export type ImportStaged = components['schemas']['Staged'];
export type ImportPreview = components['schemas']['Preview'];
export type ImportApplyRequest = components['schemas']['ApplyRequest'];
export type ImportApplyResult = { import_session_id: string; proposal_id: string; head_sha: string; state: 'APPLIED'; requires_product_review: boolean };
export type ImportFolderUpload = { result_json: string; changes_json: string; files: Record<string, string> };

@Injectable({ providedIn: 'root' })
export class AiImportApi {
  private readonly http = inject(HttpClient);

  stageZip(actor: string, proposal: string, bundle: string, file: File) {
    const headers: Record<string, string> = { 'Content-Type': 'application/zip', 'X-Expected-Actor': actor, ...this.csrf() };
    return this.http.post<ImportStaged>(`${this.bundle(proposal, bundle)}/imports`, file, { headers });
  }

  stageFiles(actor: string, proposal: string, bundle: string, body: ImportFolderUpload) {
    const headers: Record<string, string> = { 'X-Expected-Actor': actor, ...this.csrf() };
    return this.http.post<ImportStaged>(`${this.bundle(proposal, bundle)}/imports/files`, body, { headers });
  }

  preview(actor: string, proposal: string, session: string) {
    return this.http.get<ImportPreview>(`/api/v1/proposals/${encodeURIComponent(proposal)}/imports/${encodeURIComponent(session)}`, { headers: { 'X-Expected-Actor': actor } });
  }

  apply(actor: string, proposal: string, session: string, body: ImportApplyRequest) {
    const headers: Record<string, string> = { 'X-Expected-Actor': actor, ...this.csrf() };
    return this.http.post<ImportApplyResult>(`/api/v1/proposals/${encodeURIComponent(proposal)}/imports/${encodeURIComponent(session)}/apply`, body, { headers });
  }

  private bundle(proposal: string, bundle: string) { return `/api/v1/proposals/${encodeURIComponent(proposal)}/exports/${encodeURIComponent(bundle)}`; }
  private csrf(): Record<string, string> {
    const token = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return token ? { 'X-XSRF-TOKEN': decodeURIComponent(token) } : {};
  }
}

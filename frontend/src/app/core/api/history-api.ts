import { inject, Injectable } from '@angular/core';
import { HttpClient } from '@angular/common/http';
import type { components } from './generated/schema';

export type MergeHistoryItem = components['schemas']['MergeHistoryItem'];
export type RestorationPreview = components['schemas']['RestorationPreview'];
export type CreationAccepted = components['schemas']['CreationAccepted'];
export type RestorationJobStatus = components['schemas']['RestorationJobStatus'];
export type RestorationRecoveryAccepted = components['schemas']['RestorationRecoveryAccepted'];

@Injectable({ providedIn: 'root' })
export class HistoryApi {
  private readonly http = inject(HttpClient);
  merges(repository: string) {
    return this.http.get<MergeHistoryItem[]>('/api/v1/history', { params: { repository_id: repository } });
  }
  preview(repository: string, mergeCommitSha: string) {
    return this.http.post<RestorationPreview>(`/api/v1/repositories/${encodeURIComponent(repository)}/restorations/preview`, { merge_commit_sha: mergeCommitSha });
  }
  createProposal(mergeCommitSha: string, repository: string, preview: RestorationPreview, actor: string, key: string) {
    const csrf = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return this.http.post<CreationAccepted>(`/api/v1/history/${encodeURIComponent(mergeCommitSha)}/revert-proposal`, {
      repository_id: repository, expected_main_sha: preview.current_main_sha, plan_fingerprint: preview.plan_fingerprint,
    }, { headers: { 'X-Expected-Actor': actor, 'Idempotency-Key': key,
      ...(csrf ? { 'X-XSRF-TOKEN': decodeURIComponent(csrf) } : {}) } });
  }
  restorationJob(job: string) {
    return this.http.get<RestorationJobStatus>(`/api/v1/jobs/${encodeURIComponent(job)}/restoration`);
  }
  recoverRestoration(proposal: string, actor: string, requestId: string) {
    const csrf = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return this.http.post<RestorationRecoveryAccepted>(`/api/v1/proposals/${encodeURIComponent(proposal)}/restoration/recover`,
      { request_id: requestId }, { headers: { 'X-Expected-Actor': actor,
        ...(csrf ? { 'X-XSRF-TOKEN': decodeURIComponent(csrf) } : {}) } });
  }
}

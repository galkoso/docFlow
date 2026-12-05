import { inject, Injectable } from '@angular/core';
import { HttpClient } from '@angular/common/http';
import type { components } from './generated/schema';

export type MergeHistoryItem = components['schemas']['MergeHistoryItem'];
export type RestorationPreview = components['schemas']['RestorationPreview'];

@Injectable({ providedIn: 'root' })
export class HistoryApi {
  private readonly http = inject(HttpClient);
  merges(repository: string) {
    return this.http.get<MergeHistoryItem[]>(`/api/v1/repositories/${encodeURIComponent(repository)}/merge-history`);
  }
  preview(repository: string, mergeCommitSha: string) {
    return this.http.post<RestorationPreview>(`/api/v1/repositories/${encodeURIComponent(repository)}/restorations/preview`, { merge_commit_sha: mergeCommitSha });
  }
}

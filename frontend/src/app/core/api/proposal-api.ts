import { inject, Injectable } from '@angular/core';
import { HttpClient, HttpParams } from '@angular/common/http';
import type { components } from './generated/schema';

export type ProposalSummary = components['schemas']['ProposalSummary'];
export type ProposalPage = components['schemas']['ProposalPage'];
export type ProposalDetail = components['schemas']['ProposalDetail'];
export type ProposalChoices = components['schemas']['ProposalChoices'];
export type JobStatus = components['schemas']['JobStatus'];
export type PreparedCreation = components['schemas']['PreparedCreation'];
export type CreateProposal = components['schemas']['CreateProposal'];
export type CreationAccepted = components['schemas']['CreationAccepted'];
export type RefRefreshResult = components['schemas']['RefRefreshResult'];
export type RefreshBaseAccepted = components['schemas']['RefreshBaseAccepted'];
export type BaseUpdateJobStatus = JobStatus;
export type ConflictContent = components['schemas']['ConflictContent'];
export type ConflictSummary = components['schemas']['ConflictSummary'];
export type DeliveryTransitionRequest = components['schemas']['DeliveryTransitionRequest'];
export type DeliveryTransitionResult = components['schemas']['DeliveryTransitionResult'];
export interface ProposalLifecycleResult { proposal_id: string; state: string; version: number; head_sha: string; }
export interface ProposalFilters { repository_id?: string; state?: string; owner_id?: string; team_id?: string; q?: string; cursor?: string; }

@Injectable({ providedIn: 'root' })
export class ProposalApi {
  private readonly http = inject(HttpClient);
  list(filters: ProposalFilters) {
    let params = new HttpParams().set('limit', '50');
    for (const [name, value] of Object.entries(filters)) if (value) params = params.set(name, value);
    return this.http.get<ProposalPage>('/api/v1/proposals', { params });
  }
  choices() { return this.http.get<ProposalChoices>('/api/v1/proposals/options'); }
  prepare(repository: string, key: string) {
    return this.http.post<PreparedCreation>('/api/v1/proposals/context', { repository_id: repository }, { headers: { 'Idempotency-Key': key } });
  }
  create(body: CreateProposal, key: string) {
    return this.http.post<CreationAccepted>('/api/v1/proposals', body, { headers: { 'Idempotency-Key': key } });
  }
  detail(id: string) { return this.http.get<ProposalDetail>(`/api/v1/proposals/${encodeURIComponent(id)}`); }
  requestRefRefresh(id: string, actor: string, key: string) {
    return this.http.post<RefRefreshResult>(`/api/v1/proposals/${encodeURIComponent(id)}/ref-refresh`, {},
      { headers: { 'X-Expected-Actor': actor, 'Idempotency-Key': key } });
  }
  refRefreshStatus(id: string, actor: string, request: string) {
    return this.http.get<RefRefreshResult>(`/api/v1/proposals/${encodeURIComponent(id)}/ref-refresh/${encodeURIComponent(request)}`,
      { headers: { 'X-Expected-Actor': actor } });
  }
  refreshBase(id: string, actor: string, key: string, expectedHead: string, expectedTarget: string) {
    return this.http.post<RefreshBaseAccepted>(`/api/v1/proposals/${encodeURIComponent(id)}/refresh-base`,
      { expected_head_sha: expectedHead, expected_target_sha: expectedTarget },
      { headers: { 'X-Expected-Actor': actor, 'Idempotency-Key': key } });
  }
  baseUpdateJob(id: string) {
    return this.http.get<BaseUpdateJobStatus>(`/api/v1/jobs/${encodeURIComponent(id)}`);
  }
  conflictContent(id: string, actor: string, path: string) {
    const params = new HttpParams().set('path', path);
    return this.http.get<ConflictContent>(`/api/v1/proposals/${encodeURIComponent(id)}/conflicts/content`,
      { params, headers: { 'X-Expected-Actor': actor } });
  }
  conflictSummary(id: string, actor: string) {
    return this.http.get<ConflictSummary>(`/api/v1/proposals/${encodeURIComponent(id)}/conflicts`,
      { headers: { 'X-Expected-Actor': actor } });
  }
  closeProposal(id: string, actor: string, expectedVersion: number, reason: string) {
    return this.http.post<ProposalLifecycleResult>(`/api/v1/proposals/${encodeURIComponent(id)}/close`,
      { expected_version: expectedVersion, reason }, { headers: { 'X-Expected-Actor': actor } });
  }
  reopenProposal(id: string, actor: string, expectedVersion: number, expectedHead: string) {
    return this.http.post<ProposalLifecycleResult>(`/api/v1/proposals/${encodeURIComponent(id)}/reopen`,
      { expected_version: expectedVersion, expected_head_sha: expectedHead }, { headers: { 'X-Expected-Actor': actor } });
  }
  transitionDelivery(id: string, actor: string, expectedVersion: number, status: DeliveryTransitionRequest['status'], evidenceReference?: string) {
    return this.http.post<DeliveryTransitionResult>(`/api/v1/proposals/${encodeURIComponent(id)}/delivery`, {
      request_id: crypto.randomUUID(), expected_version: expectedVersion, status,
      ...(evidenceReference ? { evidence_reference: evidenceReference } : {}),
      ...(status === 'PLANNED' ? { planned_explicit: true } : {}),
    }, { headers: { 'X-Expected-Actor': actor } });
  }
  job(id: string) { return this.http.get<JobStatus>(`/api/v1/jobs/${encodeURIComponent(id)}`); }
}

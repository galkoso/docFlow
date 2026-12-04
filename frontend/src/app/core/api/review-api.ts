import { inject, Injectable } from '@angular/core';
import { HttpClient } from '@angular/common/http';
import type { components } from './generated/schema';

export type ReviewCoverage = components['schemas']['ReviewCoverage'];
export type ReviewCoverageRequest = components['schemas']['ReviewCoverageRequest'];
export type UnitApprovalRequest = components['schemas']['UnitApprovalRequest'];
export type UnitApprovalRecorded = components['schemas']['UnitApprovalRecorded'];
export type UnitApprovalPageRequest = components['schemas']['UnitApprovalPageRequest'];
export type UnitApprovalPage = components['schemas']['UnitApprovalPage'];
export type UnitApprovalStatus = components['schemas']['UnitApprovalStatus'];
export type ReviewUnitCoverage = components['schemas']['ReviewUnitCoverage'];
export type ReviewSourceRequest = components['schemas']['ReviewSourceRequest'];
export type ReviewSourceWindow = components['schemas']['ReviewSourceWindow'];
export type ReviewVisitRequest = components['schemas']['ReviewVisitRequest'];
export type ReviewVisitRecorded = components['schemas']['ReviewVisitRecorded'];
export type ReviewRequest = components['schemas']['ReviewSubmissionRequest'];
export type ReviewAccepted = components['schemas']['ReviewSubmissionAccepted'];
export type ReviewPublication = components['schemas']['ReviewPublication'];
export type ReviewJob = components['schemas']['JobStatus'];
export type ReviewSnapshot = components['schemas']['ReviewSnapshot'];
export type ReviewHistory = components['schemas']['ReviewSnapshotHistory'];
export type ReviewFiles = components['schemas']['ReviewSnapshotFiles'];
export type ReviewMedia = components['schemas']['ReviewSnapshotMedia'];
export type ReviewUnits = components['schemas']['ReviewSnapshotUnits'];
export type ReviewDocuments = components['schemas']['ReviewSnapshotDocuments'];
export type ReviewBookDocument = components['schemas']['ReviewBookDocument'];
export type ReviewPrStatus = components['schemas']['ReviewPrStatus'];
export type PrRecoveryRequest = components['schemas']['PrRecoveryRequest'];
export type PrRecoveryAccepted = components['schemas']['PrRecoveryAccepted'];
export type ReviewDetail = components['schemas']['ProposalDetail'];
export type OfficialHistory = components['schemas']['OfficialReviewHistory'];
export type OfficialRequest = components['schemas']['OfficialReviewRequest'];
export type OfficialRecorded = components['schemas']['OfficialReviewRecorded'];
export type StoredReviewReadiness = components['schemas']['ReviewReadiness'];
export type MergeBody = components['schemas']['MergeBody'];
export type MergeAccepted = components['schemas']['MergeAccepted'];

@Injectable({ providedIn: 'root' })
export class ReviewApi {
  private readonly http = inject(HttpClient);
  submit(actor: string, proposal: string, key: string, body: Readonly<ReviewRequest>) {
    return this.http.post<ReviewAccepted>(`${this.proposal(proposal)}/submit`, body,
      { headers: { 'X-Expected-Actor': actor, 'Idempotency-Key': key } });
  }
  detail(actor: string, proposal: string) {
    return this.http.get<ReviewDetail>(this.proposal(proposal), { headers: this.actor(actor) });
  }
  job(actor: string, job: string) { return this.http.get<ReviewJob>(`/api/v1/jobs/${encodeURIComponent(job)}`, { headers: this.actor(actor) }); }
  history(actor: string, proposal: string, after?: string) {
    return this.http.get<ReviewHistory>(this.snapshots(proposal), { headers: this.actor(actor), params: { limit: 20, ...(after ? { after } : {}) } });
  }
  snapshot(actor: string, proposal: string, snapshot: string) {
    return this.http.get<ReviewSnapshot>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}`, { headers: this.actor(actor) });
  }
  files(actor: string, proposal: string, snapshot: string, offset = 0) {
    return this.http.get<ReviewFiles>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/files`, {
      headers: this.actor(actor), params: { offset, limit: 50 },
    });
  }
  documents(actor: string, proposal: string, snapshot: string, offset = 0) {
    return this.http.get<ReviewDocuments>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/documents`, {
      headers: this.actor(actor), params: { offset, limit: 20 },
    });
  }
  units(actor: string, proposal: string, snapshot: string, offset = 0) {
    return this.http.get<ReviewUnits>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/units`, {
      headers: this.actor(actor), params: { offset, limit: 20 },
    });
  }
  coverage(actor: string, proposal: string, snapshot: string, request: Readonly<ReviewCoverageRequest>) {
    return this.http.get<ReviewCoverage>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/coverage`, {
      headers: this.actor(actor), params: { expected_fingerprint: request.expected_fingerprint, domain: request.domain, offset: request.offset, limit: request.limit },
    });
  }
  source(actor: string, proposal: string, snapshot: string, request: Readonly<ReviewSourceRequest>) {
    return this.http.get<ReviewSourceWindow>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/units/${encodeURIComponent(request.unit_id)}/source`, {
      headers: this.actor(actor), params: { expected_fingerprint: request.expected_fingerprint, domain: request.domain, side: request.side, offset: request.offset },
    });
  }
  acknowledge(actor: string, proposal: string, snapshot: string, body: Readonly<ReviewVisitRequest>) {
    return this.http.post<ReviewVisitRecorded>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/visits`, body, { headers: this.actor(actor) });
  }
  unitApprovals(actor: string, proposal: string, snapshot: string, request: Readonly<UnitApprovalPageRequest>) {
    return this.http.get<UnitApprovalPage>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/unit-approvals`, {
      headers: this.actor(actor), params: { expected_fingerprint: request.expected_fingerprint, domain: request.domain, offset: request.offset, limit: request.limit },
    });
  }
  approveUnit(actor: string, proposal: string, snapshot: string, body: Readonly<UnitApprovalRequest>) {
    return this.http.post<UnitApprovalRecorded>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/unit-approvals`, body, { headers: this.actor(actor) });
  }
  prStatus(actor: string, proposal: string, snapshot: string) {
    return this.http.get<ReviewPrStatus>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/pr-sync`, { headers: this.actor(actor) });
  }
  recoverPr(actor: string, proposal: string, snapshot: string, body: Readonly<PrRecoveryRequest>) {
    return this.http.post<PrRecoveryAccepted>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/pr-sync/recover`, body,
      { headers: this.actor(actor) });
  }
  media(actor: string, proposal: string, snapshot: string, offset = 0) {
    return this.http.get<ReviewMedia>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/media`, {
      headers: this.actor(actor), params: { offset, limit: 50 },
    });
  }
  decisions(actor: string, proposal: string, snapshot: string, after?: string) {
    return this.http.get<OfficialHistory>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/decisions`, {
      headers: this.actor(actor), params: after ? { after } : {},
    });
  }
  recordDecision(actor: string, proposal: string, snapshot: string, body: Readonly<OfficialRequest>) {
    return this.http.post<OfficialRecorded>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/decisions`, body, { headers: this.actor(actor) });
  }
  readiness(actor: string, proposal: string, snapshot: string) {
    return this.http.get<StoredReviewReadiness>(`${this.snapshots(proposal)}/${encodeURIComponent(snapshot)}/readiness`, { headers: this.actor(actor) });
  }
  merge(actor: string, proposal: string, snapshot: string, key: string, body: Readonly<Omit<MergeBody, 'snapshot_id'>>) {
    return this.http.post<MergeAccepted>(`${this.proposal(proposal)}/merge`, { ...body, snapshot_id: snapshot },
      { headers: { ...this.actor(actor), 'Idempotency-Key': key } });
  }
  private actor(actor: string) { return { 'X-Expected-Actor': actor }; }
  private proposal(id: string) { return `/api/v1/proposals/${encodeURIComponent(id)}`; }
  private snapshots(id: string) { return `${this.proposal(id)}/review/snapshots`; }
}

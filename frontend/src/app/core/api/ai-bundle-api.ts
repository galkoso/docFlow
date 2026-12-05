import { inject, Injectable } from '@angular/core';
import { HttpClient } from '@angular/common/http';
import type { components } from './generated/schema';

export type ExportRequest = components['schemas']['ExportRequest'];
export type ExportAccepted = components['schemas']['ExportAccepted'];
export type ExportPreview = components['schemas']['ExportPreview'];
export type ExportStatus = components['schemas']['ExportStatus'];
export type ExportDownload = components['schemas']['ExportDownload'];

@Injectable({ providedIn: 'root' })
export class AiBundleApi {
  private readonly http = inject(HttpClient);

  preview(actor: string, proposal: string, body: ExportRequest) {
    const csrf = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return this.http.post<ExportPreview>(`/api/v1/proposals/${encodeURIComponent(proposal)}/exports/preview`, body, {
      headers: { 'X-Expected-Actor': actor, ...(csrf ? { 'X-XSRF-TOKEN': decodeURIComponent(csrf) } : {}) },
    });
  }

  status(actor: string, proposal: string, bundle: string) {
    return this.http.get<ExportStatus>(this.bundle(proposal, bundle), { headers: { 'X-Expected-Actor': actor } });
  }

  download(actor: string, proposal: string, bundle: string) {
    const csrf = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return this.http.post<ExportDownload>(`${this.bundle(proposal, bundle)}/download`, null, { headers: {
      'X-Expected-Actor': actor,
      ...(csrf ? { 'X-XSRF-TOKEN': decodeURIComponent(csrf) } : {}),
    } });
  }

  reserve(actor: string, proposal: string, key: string, body: ExportRequest) {
    const csrf = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return this.http.post<ExportAccepted>(`/api/v1/proposals/${encodeURIComponent(proposal)}/exports`, body, {
      headers: {
        'X-Expected-Actor': actor,
        'Idempotency-Key': key,
        ...(csrf ? { 'X-XSRF-TOKEN': decodeURIComponent(csrf) } : {}),
      },
    });
  }

  renew(actor: string, proposal: string, bundle: string, key: string) {
    const csrf = document.cookie.split('; ').find(cookie => cookie.startsWith('XSRF-TOKEN='))?.slice('XSRF-TOKEN='.length);
    return this.http.post<ExportAccepted>(`${this.bundle(proposal, bundle)}/renew`, null, { headers: {
      'X-Expected-Actor': actor,
      'Idempotency-Key': key,
      ...(csrf ? { 'X-XSRF-TOKEN': decodeURIComponent(csrf) } : {}),
    } });
  }

  private bundle(proposal: string, bundle: string) {
    return `/api/v1/proposals/${encodeURIComponent(proposal)}/exports/${encodeURIComponent(bundle)}`;
  }
}

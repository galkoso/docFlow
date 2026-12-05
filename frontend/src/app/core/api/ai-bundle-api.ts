import { inject, Injectable } from '@angular/core';
import { HttpClient } from '@angular/common/http';
import type { components } from './generated/schema';

export type ExportRequest = components['schemas']['ExportRequest'];
export type ExportAccepted = components['schemas']['ExportAccepted'];

@Injectable({ providedIn: 'root' })
export class AiBundleApi {
  private readonly http = inject(HttpClient);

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
}

import { DatePipe, DecimalPipe } from '@angular/common';
import { HttpErrorResponse } from '@angular/common/http';
import { ChangeDetectionStrategy, Component, computed, effect, inject, OnDestroy, signal, untracked } from '@angular/core';
import { ActivatedRoute, RouterLink } from '@angular/router';
import { toSignal } from '@angular/core/rxjs-interop';
import { Subscription } from 'rxjs';
import { ProposalApi, ProposalDetail } from '../../core/api/proposal-api';
import { SessionState } from '../../core/auth/session-state';
import { ProposalDetailState } from './proposal-state';
import { preparationError, stateLabel } from './proposal-labels';
import { RefRefreshState } from './ref-refresh-state';
import { BaseUpdateState } from './base-update-state';
import { AiImportApi, type ImportFolderUpload, type ImportPreview } from '../../core/api/ai-import-api';
import { AiBundleApi, type ExportAccepted, type ExportPreview, type ExportRequest, type ExportStatus } from '../../core/api/ai-bundle-api';

@Component({
  selector: 'app-proposal-detail', imports: [DatePipe, DecimalPipe, RouterLink], providers: [ProposalDetailState, RefRefreshState, BaseUpdateState],
  changeDetection: ChangeDetectionStrategy.OnPush, templateUrl: './proposal-detail.html', styleUrl: './proposal-detail.css',
})
export class ProposalDetailPage implements OnDestroy {
  readonly session = inject(SessionState);
  readonly state = inject(ProposalDetailState);
  readonly refRefresh = inject(RefRefreshState);
  readonly baseUpdate = inject(BaseUpdateState);
  private readonly proposalApi = inject(ProposalApi);
  private readonly aiImportApi = inject(AiImportApi);
  private readonly aiBundleApi = inject(AiBundleApi);
  private lifecycleRequest?: Subscription;
  private deliveryRequest?: Subscription;
  readonly closeReason = signal('');
  readonly lifecycleBusy = signal(false);
  readonly lifecycleError = signal<string | null>(null);
  readonly lifecycleMessage = signal<string | null>(null);
  readonly deliveryEvidence = signal('');
  readonly deliveryBusy = signal(false);
  readonly deliveryError = signal<string | null>(null);
  readonly deliveryMessage = signal<string | null>(null);
  readonly importBundleId = signal('');
  readonly importFile = signal<File | null>(null);
  readonly importFolder = signal<File[]>([]);
  readonly importSessionId = signal<string | null>(null);
  readonly importPreview = signal<ImportPreview | null>(null);
  readonly importFindings = signal<ImportPreview['findings']>([]);
  readonly importedQuestionSuggestions = computed(() => this.importPreview()?.imported_questions ?? []);
  readonly importQuestionSelection = signal<Record<string, boolean>>({});
  readonly importSelection = signal<Record<string, boolean>>({});
  readonly importDeleteConfirmed = signal<Record<string, boolean>>({});
  readonly importApplyFindings = signal<Array<{ code: string; path: string; severity: string }>>([]);
  readonly importBusy = signal(false);
  readonly importError = signal<string | null>(null);
  readonly importMessage = signal<string | null>(null);
  readonly exportScope = signal<'full' | 'related'>('full');
  readonly exportRelatedIds = signal('');
  readonly exportCoverageIndex = signal<ExportRequest['coverage_index']>(undefined);
  readonly exportPreview = signal<ExportPreview | null>(null);
  readonly exportTicket = signal<ExportAccepted | null>(null);
  readonly exportStatus = signal<ExportStatus | null>(null);
  readonly exportBusy = signal(false);
  readonly exportError = signal<string | null>(null);
  readonly exportMessage = signal<string | null>(null);
  private readonly route = inject(ActivatedRoute);
  private readonly params = toSignal(this.route.paramMap, { initialValue: this.route.snapshot.paramMap });
  readonly stateLabel = stateLabel;
  readonly preparationError = preparationError;
  constructor() {
    effect(() => {
      const profile = this.session.profile(); const id = this.params().get('id');
      untracked(() => {
        if (profile && id) { this.refRefresh.scope(profile.user_id, id); this.baseUpdate.scope(profile.user_id, id); this.state.load(id); }
        else { this.refRefresh.clear(); this.baseUpdate.clear(); this.state.clear(); }
      });
    });
    effect(() => { if (this.refRefresh.completed()) untracked(() => this.refresh()); });
    effect(() => { if (this.refRefresh.authRequired()) untracked(() => this.session.refresh()); });
    effect(() => { if (this.baseUpdate.completed()) untracked(() => this.refresh()); });
    effect(() => { if (this.baseUpdate.authRequired()) untracked(() => this.session.refresh()); });
    effect(() => {
      if (this.refRefresh.denied()) untracked(() => { this.state.clear(); this.state.error.set(this.refRefresh.error()); });
    });
  }
  isAdmin(): boolean { const memberships = this.session.profile()?.memberships; return Array.isArray(memberships) && memberships.some(m => m.role === 'ADMIN'); }
  refresh(): void {
    const id = this.params().get('id'), actor = this.session.profile()?.user_id;
    if (id && actor) { this.refRefresh.scope(actor, id); this.state.load(id); }
  }
  selectImportFile(event: Event): void { const input = event.target as HTMLInputElement; this.importFile.set(input.files?.[0] ?? null); }
  selectImportFolder(event: Event): void { const input = event.target as HTMLInputElement; this.importFolder.set(Array.from(input.files ?? [])); }
  stageImport(proposal: ProposalDetail): void {
    const actor = this.session.profile()?.user_id, bundle = this.importBundleId().trim(), file = this.importFile();
    if (!actor || !proposal.capabilities.can_edit || !bundle || !file || file.size > 50 * 1024 * 1024 || this.importBusy()) return;
    this.importBusy.set(true); this.importError.set(null); this.importMessage.set(null); this.importPreview.set(null); this.importFindings.set([]); this.importSessionId.set(null);
    this.aiImportApi.stageZip(actor, proposal.proposal_id, bundle, file).subscribe({
      next: staged => { this.importSessionId.set(staged.import_session_id); this.importFindings.set(staged.findings); this.loadImportPreview(proposal.proposal_id, actor, staged.import_session_id); },
      error: error => { this.importBusy.set(false); this.importError.set(error?.error?.error?.message_he ?? 'לא ניתן לבדוק את קובץ הייבוא.'); },
    });
  }
  async stageImportFolder(proposal: ProposalDetail): Promise<void> {
    const actor=this.session.profile()?.user_id,bundle=this.importBundleId().trim(),files=this.importFolder();if(!actor||!proposal.capabilities.can_edit||!bundle||!files.length||this.importBusy())return;
    this.importBusy.set(true);this.importError.set(null);this.importMessage.set(null);this.importPreview.set(null);this.importFindings.set([]);this.importSessionId.set(null);
    try {
      const mapped: Record<string,string>={};let resultJson:string|undefined,changesJson:string|undefined;
      for(const file of files){const path=(file as File & {webkitRelativePath?:string}).webkitRelativePath??file.name;const clean=path.split('/').slice(1).join('/');const bytes=new Uint8Array(await file.arrayBuffer());const base64=this.toBase64(bytes);if(clean==='result.json')resultJson=base64;else if(clean==='changes.json')changesJson=base64;else if(clean)mapped[clean]=base64;}
      if(!resultJson||!changesJson)throw new Error('התיקייה חייבת לכלול result.json ו־changes.json.');
      const body:ImportFolderUpload={result_json:resultJson,changes_json:changesJson,files:mapped};
      this.aiImportApi.stageFiles(actor,proposal.proposal_id,bundle,body).subscribe({next:staged=>{this.importSessionId.set(staged.import_session_id);this.importFindings.set(staged.findings);this.loadImportPreview(proposal.proposal_id,actor,staged.import_session_id);},error:error=>{this.importBusy.set(false);this.importError.set(error?.error?.error?.message_he??'לא ניתן לבדוק את תיקיית התוצאה.');}});
    } catch(error) {this.importBusy.set(false);this.importError.set(error instanceof Error?error.message:'לא ניתן לקרוא את תיקיית התוצאה.');}
  }
  private toBase64(bytes: Uint8Array): string { let binary='';for(let i=0;i<bytes.length;i+=0x8000)binary+=String.fromCharCode(...bytes.subarray(i,i+0x8000));return btoa(binary); }
  setExportScope(value: 'full' | 'related'): void { this.exportScope.set(value); this.exportCoverageIndex.set(undefined); this.exportPreview.set(null); this.exportTicket.set(null); this.exportStatus.set(null); }
  setExportRelatedIds(value: string): void { this.exportRelatedIds.set(value); this.exportCoverageIndex.set(undefined); this.exportPreview.set(null); this.exportTicket.set(null); this.exportStatus.set(null); }
  previewExportGroup(proposal: ProposalDetail, group: string[], groups: string[][], groupNumber: number): void {
    this.setExportScope('related');
    this.setExportRelatedIds(group.join(', '));
    this.exportCoverageIndex.set({ groups, group_number: groupNumber });
    this.previewExport(proposal);
  }
  downloadCoverageIndex(proposal: ProposalDetail, groups: string[][]): void {
    const lines = [
      '# Shared AI review coverage index',
      '',
      `Proposal: ${proposal.proposal_id}`,
      `Export head: ${proposal.head_sha ?? 'unknown'}`,
      `Coverage set: ${proposal.proposal_id}@${proposal.head_sha ?? 'unknown'}`,
      '',
      'This index defines the complete set of review groups for this proposal snapshot.',
      'Each group covers only the document IDs listed under it. Do not claim full-book review until every group has been reviewed.',
      'Include the group number and its covered document IDs in every returned result.',
      '',
      ...groups.flatMap((group, index) => [`## Group ${index + 1}`, '', ...group.map(id => `- ${id}`), '']),
      '## Completion ledger',
      '',
      ...groups.map((_, index) => `- [ ] Group ${index + 1} reviewed`),
      '',
      'Groups share one proposal snapshot. If the proposal head changes, create a new index and review set.',
    ];
    const blob = new Blob([lines.join('\n')], { type: 'text/markdown;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const link = document.createElement('a');
    link.href = url;
    link.download = `specspace-coverage-${proposal.proposal_id}.md`;
    link.click();
    URL.revokeObjectURL(url);
  }
  previewExport(proposal: ProposalDetail): void {
    const actor=this.session.profile()?.user_id;if(!actor||!proposal.capabilities.can_edit||!proposal.head_sha||this.exportBusy())return;
    const related=this.exportRelatedIds().split(/[\s,]+/).map(id=>id.trim()).filter(Boolean);
    const body: ExportRequest={expected_head_sha:proposal.head_sha,scope:this.exportScope(),related_document_ids:this.exportScope()==='related'?related:[],...(this.exportCoverageIndex()?{coverage_index:this.exportCoverageIndex()}: {})};
    if(body.scope==='related'&&!related.length){this.exportError.set('יש להזין לפחות מזהה מסמך אחד עבור היקף קשור.');return;}
    this.exportBusy.set(true);this.exportError.set(null);this.exportMessage.set(null);this.exportPreview.set(null);this.exportTicket.set(null);this.exportStatus.set(null);
    this.aiBundleApi.preview(actor,proposal.proposal_id,body).subscribe({next:preview=>{this.exportPreview.set(preview);this.exportBusy.set(false);},error:error=>{this.exportBusy.set(false);this.exportError.set(error?.error?.error?.message_he??'לא ניתן לחשב תצוגה מקדימה. יש לרענן את ההצעה ולנסות שוב.');}});
  }
  reserveExport(proposal: ProposalDetail): void {
    const actor=this.session.profile()?.user_id,preview=this.exportPreview();if(!actor||!preview||!proposal.head_sha||!proposal.capabilities.can_edit||this.exportBusy())return;
    const related=this.exportRelatedIds().split(/[\s,]+/).map(id=>id.trim()).filter(Boolean);
    const body: ExportRequest={expected_head_sha:proposal.head_sha,scope:this.exportScope(),related_document_ids:this.exportScope()==='related'?related:[],...(this.exportCoverageIndex()?{coverage_index:this.exportCoverageIndex()}: {})};
    this.exportBusy.set(true);this.exportError.set(null);this.exportMessage.set(null);
    this.aiBundleApi.reserve(actor,proposal.proposal_id,crypto.randomUUID(),body).subscribe({next:ticket=>{this.exportTicket.set(ticket);this.exportStatus.set(null);this.exportBusy.set(false);this.exportMessage.set('הייצוא נשמר. בדקו את מצב ההכנה לקבלת החבילה.');},error:error=>{this.exportBusy.set(false);this.exportError.set(error?.error?.error?.message_he??'לא ניתן להתחיל את הייצוא. יש ליצור תצוגה מקדימה חדשה.');}});
  }
  checkExport(proposal: ProposalDetail): void {
    const actor=this.session.profile()?.user_id,ticket=this.exportTicket();if(!actor||!ticket||!proposal.capabilities.can_edit||this.exportBusy())return;
    this.exportBusy.set(true);this.exportError.set(null);
    this.aiBundleApi.status(actor,proposal.proposal_id,ticket.bundle_id).subscribe({next:status=>{this.exportStatus.set(status);this.exportBusy.set(false);},error:error=>{this.exportBusy.set(false);this.exportError.set(error?.error?.error?.message_he??'לא ניתן לקרוא את מצב הייצוא.');}});
  }
  renewExport(proposal: ProposalDetail): void {
    const actor=this.session.profile()?.user_id,source=this.exportTicket();if(!actor||!source||!proposal.capabilities.can_edit||this.exportBusy())return;
    this.exportBusy.set(true);this.exportError.set(null);this.exportMessage.set(null);
    this.aiBundleApi.renew(actor,proposal.proposal_id,source.bundle_id,crypto.randomUUID()).subscribe({next:ticket=>{this.exportTicket.set(ticket);this.exportStatus.set(null);this.exportBusy.set(false);this.exportMessage.set('נוצר ייצוא חדש מאותו snapshot.');},error:error=>{this.exportBusy.set(false);this.exportError.set(error?.error?.error?.message_he??'לא ניתן ליצור מחדש את החבילה. ייתכן שגרסת הענף או מדיניות הייצוא השתנו.');}});
  }
  downloadExport(proposal: ProposalDetail): void {
    const actor=this.session.profile()?.user_id,ticket=this.exportTicket();if(!actor||!ticket||!proposal.capabilities.can_edit||this.exportBusy())return;
    this.exportBusy.set(true);this.exportError.set(null);
    this.aiBundleApi.download(actor,proposal.proposal_id,ticket.bundle_id).subscribe({next:result=>{this.exportBusy.set(false);window.location.assign(result.url);},error:error=>{this.exportBusy.set(false);this.exportError.set(error?.error?.error?.message_he??'לא ניתן ליצור קישור להורדה.');}});
  }
  loadImportPreview(proposal: string, actor: string, session: string): void {
    this.aiImportApi.preview(actor, proposal, session).subscribe({
      next: preview => { this.importPreview.set(preview); this.importFindings.set(preview.findings); this.importSelection.set(Object.fromEntries(preview.actions.map(action => [action.action_id, true]))); this.importQuestionSelection.set(Object.fromEntries(preview.imported_questions.map(question => [question.id, true]))); this.importDeleteConfirmed.set({}); this.importBusy.set(false); },
      error: error => { this.importBusy.set(false); this.importError.set(error?.error?.error?.message_he ?? 'לא ניתן ליצור תצוגה מקדימה. ייתכן שהענף השתנה.'); },
    });
  }
  toggleImportAction(id: string, checked: boolean): void { this.importApplyFindings.set([]); this.importSelection.update(value => ({ ...value, [id]: checked })); }
  toggleImportQuestion(id: string, checked: boolean): void { this.importQuestionSelection.update(value => ({ ...value, [id]: checked })); }
  confirmImportDelete(id: string, checked: boolean): void { this.importDeleteConfirmed.update(value => ({ ...value, [id]: checked })); }
  applyImport(proposal: ProposalDetail): void {
    const actor=this.session.profile()?.user_id, preview=this.importPreview(), session=this.importSessionId(); if(!actor||!preview||!session||!proposal.capabilities.can_edit||this.importBusy())return;
    const ids=preview.actions.filter(action=>this.importSelection()[action.action_id]).map(action=>action.action_id); const deletes=preview.actions.filter(action=>ids.includes(action.action_id)&&action.requires_delete_confirmation);
    if(!ids.length||deletes.some(action=>!this.importDeleteConfirmed()[action.action_id])){this.importError.set('יש לבחור שינוי אחד לפחות ולאשר כל מחיקה בנפרד.');return;}
    this.importBusy.set(true);this.importError.set(null);this.importMessage.set(null);this.importApplyFindings.set([]);
    const questionIds=(this.importedQuestionSuggestions() ?? []).filter(question=>this.importQuestionSelection()[question.id]).map(question=>question.id);
    this.aiImportApi.apply(actor,proposal.proposal_id,session,{expected_head_sha:preview.expected_head_sha,preview_digest:preview.preview_digest,action_ids:ids,delete_confirmations:deletes.map(action=>action.document_id),question_ids:questionIds}).subscribe({
      next: result=>{this.importBusy.set(false);if(result.state!=='APPLIED'||result.head_sha===preview.expected_head_sha){this.importError.set('תוצאת הייבוא לא עברה אימות. יש לרענן את ההצעה.');return;}this.importMessage.set('השינויים נשמרו ב־Commit אחד בענף ההצעה. השאלות שנבחרו נרשמו כהצעות ממתינות; החלטות דורשות אישור מוצר והסקירה נדרשת מחדש.');this.importPreview.set(null);this.refresh();},
      error:error=>{this.importBusy.set(false);const findings=error?.error?.error?.details?.findings;if(Array.isArray(findings))this.importApplyFindings.set(findings.filter((finding: unknown): finding is {code:string;path:string;severity:string}=>!!finding&&typeof finding==='object'&&typeof (finding as {code?:unknown}).code==='string'&&typeof (finding as {path?:unknown}).path==='string'&&typeof (finding as {severity?:unknown}).severity==='string'));this.importError.set(error?.error?.error?.message_he??'הענף השתנה או שלא ניתן להחיל את הייבוא. יש ליצור תצוגה מקדימה חדשה.');},
    });
  }
  closeProposal(proposal: ProposalDetail): void {
    const actor = this.session.profile()?.user_id, reason = this.closeReason().trim();
    if (!actor || !proposal.capabilities.can_close || !reason || reason.length > 1000 || this.lifecycleBusy()) return;
    this.lifecycleRequest?.unsubscribe(); this.lifecycleBusy.set(true); this.lifecycleError.set(null); this.lifecycleMessage.set(null);
    this.lifecycleRequest = this.proposalApi.closeProposal(proposal.proposal_id, actor, proposal.version, reason).subscribe({
      next: result => {
        this.lifecycleBusy.set(false);
        if (result.proposal_id !== proposal.proposal_id || result.state !== 'CLOSED' || result.version !== proposal.version + 1 || result.head_sha !== proposal.head_sha) {
          this.lifecycleError.set('תוצאת הסגירה אינה תואמת לגרסת ההצעה. יש לבדוק את המצב מחדש.'); return;
        }
        this.closeReason.set(''); this.lifecycleMessage.set('ההצעה נסגרה. הענף, הדיונים והיסטוריית הסקירה נשמרו.'); this.refresh();
      },
      error: error => { this.lifecycleBusy.set(false); this.lifecycleError.set(error instanceof HttpErrorResponse ? error.error?.error?.message_he ?? 'לא ניתן לסגור את ההצעה.' : 'לא ניתן לסגור את ההצעה.'); },
    });
  }
  reopenProposal(proposal: ProposalDetail): void {
    const actor = this.session.profile()?.user_id;
    if (!actor || !proposal.capabilities.can_reopen || !proposal.head_sha || this.lifecycleBusy()) return;
    this.lifecycleRequest?.unsubscribe(); this.lifecycleBusy.set(true); this.lifecycleError.set(null); this.lifecycleMessage.set(null);
    this.lifecycleRequest = this.proposalApi.reopenProposal(proposal.proposal_id, actor, proposal.version, proposal.head_sha).subscribe({
      next: result => {
        if (result.proposal_id !== proposal.proposal_id || !['DRAFT', 'IN_REVIEW'].includes(result.state) || result.version !== proposal.version + 1 || result.head_sha !== proposal.head_sha) {
          this.lifecycleBusy.set(false); this.lifecycleError.set('תוצאת הפתיחה מחדש אינה תואמת לגרסת ההצעה. יש לבדוק את המצב מחדש.'); return;
        }
        this.lifecycleBusy.set(false); this.lifecycleMessage.set('ההצעה נפתחה מחדש לאחר אימות הענף. נדרשת סקירה חדשה.'); this.refresh();
      },
      error: error => { this.lifecycleBusy.set(false); this.lifecycleError.set(error instanceof HttpErrorResponse ? error.error?.error?.message_he ?? 'לא ניתן לפתוח מחדש את ההצעה.' : 'לא ניתן לפתוח מחדש את ההצעה.'); },
    });
  }
  transitionDelivery(proposal: ProposalDetail, status: 'PLANNED' | 'IMPLEMENTED' | 'RELEASED'): void {
    const actor = this.session.profile()?.user_id;
    const evidence = this.deliveryEvidence().trim();
    const canAttest = status === 'IMPLEMENTED' ? proposal.capabilities.can_attest_development : proposal.capabilities.can_attest_product;
    if (!actor || !canAttest || this.deliveryBusy() || (status !== 'PLANNED' && !evidence)) return;
    this.deliveryRequest?.unsubscribe(); this.deliveryBusy.set(true); this.deliveryError.set(null); this.deliveryMessage.set(null);
    this.deliveryRequest = this.proposalApi.transitionDelivery(proposal.proposal_id, actor, proposal.version, status, status === 'PLANNED' ? undefined : evidence).subscribe({
      next: result => {
        this.deliveryBusy.set(false);
        const expectedVersion = proposal.version + (proposal.delivery_status === status ? 0 : 1);
        if (result.proposal_id !== proposal.proposal_id || result.status !== status || result.version !== expectedVersion || result.changed !== (proposal.delivery_status !== status)) {
          this.deliveryError.set('תוצאת שינוי המסירה אינה תואמת לגרסת ההצעה. יש לבדוק את המצב מחדש.'); return;
        }
        this.deliveryEvidence.set(''); this.deliveryMessage.set('החלטת המסירה נשמרה עם ראייתה. אישור סקירה קודם בוטל אם היה פעיל.'); this.refresh();
      },
      error: error => { this.deliveryBusy.set(false); this.deliveryError.set(error instanceof HttpErrorResponse ? error.error?.error?.message_he ?? 'לא ניתן לשנות את מצב המסירה.' : 'לא ניתן לשנות את מצב המסירה.'); },
    });
  }
  ngOnDestroy(): void { this.lifecycleRequest?.unsubscribe(); this.deliveryRequest?.unsubscribe(); this.refRefresh.clear(); this.baseUpdate.clear(); this.state.clear(); }
}

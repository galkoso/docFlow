import { ChangeDetectionStrategy, Component, computed, effect, inject, OnDestroy, signal } from '@angular/core';
import { HttpErrorResponse } from '@angular/common/http';
import { Subscription } from 'rxjs';
import { BookApi, NativeEnforcementReport, RepositoryList } from '../../core/api/book-api';
import { DevelopmentRepositoryApi, RegisteredDevelopmentRepository } from '../../core/api/development-repository-api';
import { SessionState } from '../../core/auth/session-state';

@Component({
  selector: 'app-settings',
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h1>ניהול סביבת העבודה</h1>
    <p class="page-description">חיבור מקור הידע, זהויות ומדיניות עבודה.</p>
    @if (session.status() === 'unconfigured') {
      <div class="notice" role="status">להפעלת ההתחברות הארגונית נדרשת הגדרה ראשונית של סביבת העבודה.</div>
    }
    @if (session.status() === 'authenticated' && !isAdmin()) {
      <div class="notice" role="status">בדיקת הגנת המאגר זמינה למנהלי סביבת העבודה בלבד.</div>
    }
    @if (isAdmin()) {
      <section class="registration" aria-labelledby="registration-title">
        <h2 id="registration-title">רישום מאגר פיתוח</h2>
        <p>מזינים את מזהי GitHub ואת השם המלא. השרת מאמת את כולם מול GitHub לפני הרישום.</p>
        <label for="registration-organization">ארגון</label>
        <select id="registration-organization" [value]="registrationOrganization()" (change)="organizationChanged($event)">
          @for (membership of adminMemberships(); track membership.organization_id) {
            <option [value]="membership.organization_id">{{ membership.organization_id }}</option>
          }
        </select>
        <label for="github-repository-id">מזהה מאגר מספרי</label>
        <input id="github-repository-id" inputmode="numeric" autocomplete="off" [value]="remoteId()" (input)="remoteId.set(inputValue($event))">
        <label for="github-installation-id">מזהה התקנת GitHub App</label>
        <input id="github-installation-id" inputmode="numeric" autocomplete="off" [value]="installationId()" (input)="installationId.set(inputValue($event))">
        <label for="github-full-name">שם מלא (owner/repository)</label>
        <input id="github-full-name" dir="ltr" autocomplete="off" [value]="fullName()" (input)="fullName.set(inputValue($event))">
        <button type="button" (click)="registerDevelopmentRepository()" [disabled]="!canRegister() || registrationLoading()">
          {{ registrationLoading() ? 'מאמתים ורושמים…' : 'אימות ורישום מאגר' }}
        </button>
        @if (registrationError()) { <p role="alert">{{ registrationError() }}</p> }
        @if (registered(); as repository) { <p role="status">המאגר {{ repository.github_full_name }} אומת ונרשם. <bdi>{{ repository.id }}</bdi></p> }
      </section>
      <section class="registration" aria-labelledby="export-policy-title">
        <h2 id="export-policy-title">מדיניות ייצוא למודל חיצוני</h2>
        <p>המדיניות חלה על ייצוא חבילות וייבוא מתוכן חיצוני. שינוי המדיניות מבטל חבילות קיימות ומבטל תצוגות ייבוא פתוחות.</p>
        <label><input type="checkbox" [checked]="externalExportEnabled()" [disabled]="exportPolicyLoading() || exportPolicySaving()" (change)="setExternalExportPolicy($event)"> לאפשר ייצוא מידע למודל חיצוני</label>
        @if (exportPolicyLoading()) { <p role="status">טוענים מדיניות…</p> }
        @if (exportPolicyError()) { <p role="alert">{{ exportPolicyError() }}</p> }
        @if (exportPolicySaved()) { <p role="status">המדיניות נשמרה.</p> }
      </section>
      <section class="enforcement" aria-labelledby="enforcement-title">
        <h2 id="enforcement-title">אימות הגנת המאגר</h2>
        <p>קוראים את כללי GitHub פעמיים ומשווים את התוצאות. הבדיקה אינה משנה הגדרות ואינה מאשרת הצעה או מיזוג.</p>
        @if (repositoriesLoading()) { <p role="status">טוענים מאגרים…</p> }
        @if (repositoriesError()) { <p role="alert">{{ repositoriesError() }}</p> }
        @if (!repositoriesLoading() && repositories().length === 0 && !repositoriesError()) {
          <p role="status">לא נמצא מאגר זמין לחשבון.</p>
        }
        @if (repositories().length > 0) {
          <label for="enforcement-repository">מאגר אפיון</label>
          <select id="enforcement-repository" [value]="selectedRepository()" (change)="selectRepository($event)">
            @for (repository of repositories(); track repository.repository_id) {
              <option [value]="repository.repository_id">{{ repository.repository_id }}</option>
            }
          </select>
          <button type="button" (click)="checkEnforcement()" [disabled]="!selectedRepository() || checkLoading()">
            {{ checkLoading() ? 'בודקים…' : 'בדיקת מדיניות עכשיו' }}
          </button>
        }
        @if (checkError()) { <p class="notice" role="alert">{{ checkError() }}</p> }
        @if (report(); as result) {
          <div class="result" role="status" aria-live="polite">
            <h3>{{ result.fully_enforced ? 'כל דרישות ההגנה הוכחו' : 'לא הוכחו כל דרישות ההגנה' }}</h3>
            <p>נבדק ב־<bdi>{{ checkedAt(result) }}</bdi> · גרסת הגדרת מאגר: <bdi>{{ result.repository_version }}</bdi> · GitHub App: <bdi>{{ result.app_id }}</bdi></p>
            <ul class="checks">
              <li>{{ result.assessment.required_pull_request ? 'הוכח' : 'לא הוכח' }} — נדרשת בקשת מיזוג</li>
              <li>{{ result.assessment.app_bound_policy_check ? 'הוכח' : 'לא הוכח' }} — בדיקת מדיניות קשורה ל־App הנכון</li>
              <li>{{ result.assessment.up_to_date_target ? 'הוכח' : 'לא הוכח' }} — נדרשת גרסת יעד עדכנית</li>
              <li>{{ result.assessment.app_only_updates ? 'הוכח' : 'לא הוכח' }} — רק ה־App המוגדר רשאי לעדכן את main</li>
              <li>{{ result.assessment.force_push_blocked ? 'הוכח' : 'לא הוכח' }} — חסימת force push</li>
              <li>{{ result.assessment.deletion_blocked ? 'הוכח' : 'לא הוכח' }} — חסימת מחיקת main</li>
              <li>{{ result.squash_enabled ? 'מופעל בהגדרות המאגר' : 'כבוי בהגדרות המאגר' }} — שימוש ב־squash</li>
              <li>{{ result.assessment.squash_configured ? 'הוכח' : 'לא הוכח' }} — כללי הענף מאפשרים squash</li>
            </ul>
            @if (result.hidden_bypass_lists) {
              <p class="notice">חלק מרשימות העקיפה אינן גלויות לחיבור. הן לא נחשבו כהוכחת הגנה.</p>
            }
            <p>הבדיקה מציגה ראיות להגדרות GitHub בלבד. אישורים באתר, תוצאות Required Check ומוכנות למיזוג נבדקים בנפרד.</p>
          </div>
        }
      </section>
    }
  `,
  styles: [`
    :host { display: block; }
    .enforcement, .registration { max-width: 58rem; margin-block: 1rem; padding: 1.25rem; border: 1px solid #d9e0ee; border-radius: .6rem; background: #fff; }
    .enforcement p { line-height: 1.55; }
    label, select { display: block; margin-block: .5rem; }
    select, button { min-height: 2.75rem; padding: .55rem .8rem; font: inherit; }
    button { margin-block: .75rem; cursor: pointer; }
    button:disabled { cursor: default; opacity: .6; }
    .result { margin-block-start: 1rem; border-block-start: 1px solid #d9e0ee; padding-block-start: .5rem; }
    .checks { padding-inline-start: 1.5rem; line-height: 1.9; }
    bdi { direction: ltr; unicode-bidi: isolate; overflow-wrap: anywhere; }
    @media (max-width: 480px) { .enforcement { padding: .8rem; } select, button { width: 100%; } }
  `],
})
export class Settings implements OnDestroy {
  protected readonly session = inject(SessionState);
  private readonly api = inject(BookApi);
  private readonly developmentRepositoryApi = inject(DevelopmentRepositoryApi);
  protected readonly adminMemberships = computed(() => this.session.profile()?.memberships.filter(member => member.role === 'ADMIN') ?? []);
  protected readonly registrationOrganization = signal('');
  protected readonly remoteId = signal('');
  protected readonly installationId = signal('');
  protected readonly fullName = signal('');
  protected readonly registrationLoading = signal(false);
  protected readonly registrationError = signal('');
  protected readonly registered = signal<RegisteredDevelopmentRepository | null>(null);
  protected readonly externalExportEnabled = signal(true);
  protected readonly exportPolicyLoading = signal(false);
  protected readonly exportPolicySaving = signal(false);
  protected readonly exportPolicyError = signal('');
  protected readonly exportPolicySaved = signal(false);
  protected readonly canRegister = computed(() => !!this.registrationOrganization() && /^\d{1,16}$/.test(this.remoteId()) && Number.isSafeInteger(Number(this.remoteId())) && /^\d{1,16}$/.test(this.installationId()) && Number.isSafeInteger(Number(this.installationId())) && /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(this.fullName().trim()));
  protected readonly isAdmin = computed(() => this.session.profile()?.memberships.some(member => member.role === 'ADMIN') ?? false);
  protected readonly repositories = signal<RepositoryList['repositories']>([]);
  protected readonly selectedRepository = signal('');
  protected readonly repositoriesLoading = signal(false);
  protected readonly repositoriesError = signal('');
  protected readonly checkLoading = signal(false);
  protected readonly checkError = signal('');
  protected readonly report = signal<NativeEnforcementReport | null>(null);
  private request = new Subscription();
  private exportPolicyRequest = new Subscription();
  private exportPolicyGeneration = 0;
  private generation = 0;
  private readonly sessionEffect = effect(() => {
    const authenticated = this.session.status() === 'authenticated' && this.isAdmin();
    this.session.logoutEpoch();
    this.reset();
    if (authenticated) {
      const memberships = this.adminMemberships();
      this.registrationOrganization.set(memberships[0]?.organization_id ?? '');
      if (memberships[0]) this.loadExternalExportPolicy(memberships[0].organization_id);
      this.loadRepositories();
    }
  });

  inputValue(event: Event): string { return event.target instanceof HTMLInputElement ? event.target.value : ''; }
  organizationChanged(event: Event): void { if (event.target instanceof HTMLSelectElement) { this.registrationOrganization.set(event.target.value); this.loadExternalExportPolicy(event.target.value); } }

  private loadExternalExportPolicy(organization: string): void {
    const actor = this.session.profile()?.user_id;
    if (!actor) return;
    const generation = ++this.exportPolicyGeneration;
    this.exportPolicyRequest.unsubscribe();
    this.exportPolicyRequest = new Subscription();
    this.exportPolicyLoading.set(true); this.exportPolicySaving.set(false); this.exportPolicyError.set(''); this.exportPolicySaved.set(false);
    this.exportPolicyRequest = this.developmentRepositoryApi.externalExportPolicy(organization, actor).subscribe({
      next: policy => {
        if (generation !== this.exportPolicyGeneration || organization !== this.registrationOrganization()) return;
        this.externalExportEnabled.set(policy.enabled); this.exportPolicyLoading.set(false);
      },
      error: () => {
        if (generation !== this.exportPolicyGeneration) return;
        this.exportPolicyError.set('טעינת מדיניות הייצוא נכשלה.'); this.exportPolicyLoading.set(false);
      },
    });
  }

  setExternalExportPolicy(event: Event): void {
    const input = event.target;
    const actor = this.session.profile()?.user_id;
    const organization = this.registrationOrganization();
    if (!(input instanceof HTMLInputElement) || !actor || !organization || !this.isAdmin() || this.exportPolicySaving()) return;
    const generation = this.exportPolicyGeneration;
    const enabled = input.checked;
    this.exportPolicySaving.set(true); this.exportPolicySaved.set(false); this.exportPolicyError.set('');
    this.developmentRepositoryApi.updateExternalExportPolicy(organization, enabled, actor).subscribe({
      next: policy => {
        if (generation !== this.exportPolicyGeneration || organization !== this.registrationOrganization()) return;
        this.externalExportEnabled.set(policy.enabled); this.exportPolicySaving.set(false); this.exportPolicySaved.set(true);
      },
      error: (error: HttpErrorResponse) => {
        if (generation !== this.exportPolicyGeneration || organization !== this.registrationOrganization()) return;
        this.exportPolicyError.set(error.status === 403 ? 'נדרשת הרשאת מנהל עדכנית בארגון שנבחר.' : 'שמירת מדיניות הייצוא נכשלה.'); this.exportPolicySaving.set(false); input.checked = this.externalExportEnabled();
      },
    });
  }

  registerDevelopmentRepository(): void {
    const actor = this.session.profile()?.user_id;
    if (!this.canRegister() || !this.isAdmin() || !actor || this.registrationLoading()) return;
    this.registrationLoading.set(true); this.registrationError.set(''); this.registered.set(null);
    this.developmentRepositoryApi.register(this.registrationOrganization(), {
      remote_id: Number(this.remoteId()), installation_id: Number(this.installationId()), github_full_name: this.fullName().trim(),
    }, actor).subscribe({
      next: repository => { this.registrationLoading.set(false); this.registered.set(repository); },
      error: (error: HttpErrorResponse) => {
        this.registrationLoading.set(false);
        this.registrationError.set(error.status === 403 ? 'נדרשת הרשאת מנהל עדכנית בארגון שנבחר.'
          : error.status === 409 ? 'המאגר כבר רשום בארגון.'
            : error.error?.error?.code === 'GITHUB_REPOSITORY_MISMATCH' ? 'מזהה המאגר והשם המלא אינם תואמים לפרטי GitHub.'
              : error.status === 422 ? 'GitHub לא אישר את מזהי המאגר או ההתקנה.'
                : 'רישום המאגר נכשל. אפשר לנסות שוב לאחר בדיקת הפרטים.');
      },
    });
  }

  selectRepository(event: Event): void {
    const select = event.target;
    if (!(select instanceof HTMLSelectElement)) return;
    this.selectedRepository.set(select.value);
    this.report.set(null);
    this.checkError.set('');
  }

  checkedAt(report: NativeEnforcementReport): string {
    return new Date(report.checked_at_unix * 1000).toISOString();
  }

  checkEnforcement(): void {
    const repository = this.selectedRepository();
    if (!this.isAdmin() || !repository || this.checkLoading()) return;
    const generation = ++this.generation;
    this.request.unsubscribe();
    this.report.set(null);
    this.checkError.set('');
    this.checkLoading.set(true);
    this.request = this.api.nativeEnforcement(repository).subscribe({
      next: report => {
        if (generation !== this.generation || !this.isAdmin()) return;
        if (report.repository_id !== repository) { this.checkError.set('התקבלה תשובה למאגר אחר. יש לרענן ולבדוק שוב.'); this.checkLoading.set(false); return; }
        this.report.set(report);
        this.checkLoading.set(false);
      },
      error: (error: HttpErrorResponse) => {
        if (generation !== this.generation) return;
        this.checkLoading.set(false);
        this.checkError.set(error.status === 403 ? 'נדרשת הרשאת Admin עדכנית.'
          : error.status === 404 ? 'המאגר אינו זמין לחשבון זה.'
            : error.status === 409 ? 'הגדרת המאגר השתנתה או אינה תואמת ל־GitHub. יש לבדוק את החיבור ולנסות שוב.'
              : error.status === 429 ? 'GitHub מבקש להמתין לפני בדיקה נוספת.'
                : 'בדיקת ההגנה נכשלה. אפשר לנסות שוב מאוחר יותר.');
      },
    });
  }

  private loadRepositories(): void {
    const generation = ++this.generation;
    this.repositoriesLoading.set(true);
    this.request = this.api.repositories().subscribe({
      next: result => {
        if (generation !== this.generation || !this.isAdmin()) return;
        this.repositories.set(result.repositories);
        this.selectedRepository.set(result.repositories[0]?.repository_id ?? '');
        this.repositoriesLoading.set(false);
      },
      error: () => {
        if (generation !== this.generation) return;
        this.repositoriesLoading.set(false);
        this.repositoriesError.set('רשימת המאגרים לא נטענה. אפשר לרענן את הדף ולנסות שוב.');
      },
    });
  }

  private reset(): void {
    ++this.generation;
    ++this.exportPolicyGeneration;
    this.request.unsubscribe();
    this.request = new Subscription();
    this.exportPolicyRequest.unsubscribe();
    this.exportPolicyRequest = new Subscription();
    this.repositories.set([]);
    this.selectedRepository.set('');
    this.repositoriesLoading.set(false);
    this.repositoriesError.set('');
    this.checkLoading.set(false);
    this.checkError.set('');
    this.report.set(null);
    this.registrationLoading.set(false);
    this.registrationError.set('');
    this.registered.set(null);
    this.externalExportEnabled.set(true);
    this.exportPolicyLoading.set(false);
    this.exportPolicySaving.set(false);
    this.exportPolicyError.set('');
    this.exportPolicySaved.set(false);
  }

  ngOnDestroy(): void {
    this.sessionEffect.destroy();
    this.request.unsubscribe();
    this.exportPolicyRequest.unsubscribe();
  }
}

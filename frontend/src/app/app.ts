import { ChangeDetectionStrategy, Component, HostListener, inject, signal, type OnInit } from '@angular/core';
import { RouterLink, RouterLinkActive, RouterOutlet } from '@angular/router';
import { SessionState } from './core/auth/session-state';

@Component({
  selector: 'app-root',
  imports: [RouterLink, RouterLinkActive, RouterOutlet],
  templateUrl: './app.html',
  styleUrl: './app.css',
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class App implements OnInit {
  protected readonly session = inject(SessionState);
  protected readonly online = signal(typeof navigator === 'undefined' || navigator.onLine);

  @HostListener('window:offline')
  protected markOffline(): void { this.online.set(false); }

  @HostListener('window:online')
  protected markOnline(): void { this.online.set(true); }

  ngOnInit(): void { this.session.refresh(); }
}

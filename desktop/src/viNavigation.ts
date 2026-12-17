export type Motion = { kind: 'vertical' | 'half-page'; delta: number } | { kind: 'first' | 'last' | 'left' | 'right' };

/** A short-lived count and g prefix, scoped to the currently focused pane. */
export class ViNavigation {
  private prefix = '';
  private expires = 0;
  private scope = '';

  reset() { this.prefix = ''; this.expires = 0; this.scope = ''; }

  key(key: string, ctrl: boolean, scope: string, now = Date.now()): Motion | 'pending' | undefined {
    if (this.scope !== scope || now >= this.expires) this.reset();
    const prefix = this.prefix;
    if (!ctrl && (/^[1-9]$/.test(key) || key === '0' && /^\d+$/.test(prefix) || key === 'g' && !prefix.endsWith('g'))) {
      this.prefix = `${prefix}${key}`.slice(0, 6);
      this.scope = scope;
      this.expires = now + 1400;
      return 'pending';
    }
    this.reset();
    const count = Math.min(1000, Number.parseInt(prefix, 10) || 1);
    if (ctrl) return key === 'd' || key === 'u' ? { kind: 'half-page', delta: key === 'd' ? count : -count } : undefined;
    if (key === 'j' || key === 'k') return { kind: 'vertical', delta: key === 'j' ? count : -count };
    if (key === 'g' && prefix.endsWith('g')) return { kind: 'first' };
    if (key === 'G') return { kind: 'last' };
    if (key === 'h') return { kind: 'left' };
    if (key === 'l') return { kind: 'right' };
  }
}

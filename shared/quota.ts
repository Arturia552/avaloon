export type QuotaProviderId = 'codex' | 'antigravity';

export type QuotaStatus =
  | 'ready'
  | 'not_installed'
  | 'unauthenticated'
  | 'api_key'
  | 'error';

export type QuotaSource = 'live' | 'cache';

export type QuotaWindow = {
  id: string;
  label: string;
  group?: string;
  remainingPercent: number;
  resetsAt: number | null;
  windowSeconds?: number;
};

export type ProviderQuota = {
  provider: QuotaProviderId;
  status: QuotaStatus;
  accountReady?: boolean;
  source?: QuotaSource;
  stale?: boolean;
  fetchedAt: number;
  windows: QuotaWindow[];
  message?: string;
};

export type QuotaSnapshot = {
  updatedAt: number;
  validUntil?: number;
  providers: ProviderQuota[];
};

export type QuotaSeverity = 'success' | 'warning' | 'danger';

const VALID_QUOTA_STATUSES = new Set<QuotaStatus>([
  'ready',
  'not_installed',
  'unauthenticated',
  'api_key',
  'error'
]);

export function quotaProviderLabel(provider: QuotaProviderId): string {
  switch (provider) {
    case 'codex': return 'Codex';
    case 'antigravity': return 'AGY';
    default: return String(provider);
  }
}

export function quotaProviderFullLabel(provider: QuotaProviderId): string {
  switch (provider) {
    case 'codex': return 'Codex CLI';
    case 'antigravity': return 'Antigravity';
    default: return String(provider);
  }
}

/** Maps remaining quota percentage to a semantic status severity. */
export function quotaSeverity(remainingPercent: number): QuotaSeverity {
  if (remainingPercent <= 5) return 'danger';
  if (remainingPercent <= 20) return 'warning';
  return 'success';
}

/** Returns the quota window with the lowest remaining percentage for a provider. */
export function tightestWindow(provider: ProviderQuota): QuotaWindow | null {
  if (provider.status !== 'ready' || !provider.windows.length) return null;
  let best = provider.windows[0];
  for (let i = 1; i < provider.windows.length; i++) {
    const cur = provider.windows[i];
    if (cur.remainingPercent < best.remainingPercent) {
      best = cur;
    } else if (
      cur.remainingPercent === best.remainingPercent &&
      (cur.windowSeconds ?? Number.MAX_SAFE_INTEGER) < (best.windowSeconds ?? Number.MAX_SAFE_INTEGER)
    ) {
      best = cur;
    }
  }
  return best;
}

export function worstQuotaSeverity(providers: readonly ProviderQuota[]): QuotaSeverity | 'muted' {
  let worst: QuotaSeverity | 'muted' = 'muted';
  for (const item of providers) {
    const win = tightestWindow(item);
    if (!win) continue;
    const tone = quotaSeverity(win.remainingPercent);
    if (tone === 'danger') return 'danger';
    if (tone === 'warning') worst = 'warning';
    else if (worst === 'muted') worst = 'success';
  }
  return worst;
}

export function groupQuotaWindows(
  windows: readonly QuotaWindow[]
): Array<{ group: string | null; windows: QuotaWindow[] }> {
  const groups: Array<{ group: string | null; windows: QuotaWindow[] }> = [];
  for (const win of windows) {
    const key = win.group?.trim() || null;
    const existing = groups.find(g => g.group === key);
    if (existing) existing.windows.push(win);
    else groups.push({ group: key, windows: [win] });
  }
  return groups;
}

export function formatResetCountdown(resetsAt: number | null, nowMs = Date.now()): string {
  if (resetsAt === null || resetsAt <= 0) return '暂无重置时间';
  const diffMs = resetsAt - nowMs;
  if (diffMs <= 0) return '已到重置时间';
  const totalMinutes = Math.max(1, Math.ceil(diffMs / 60_000));
  if (totalMinutes < 60) return `${totalMinutes}分钟后重置`;
  const totalHours = Math.floor(totalMinutes / 60);
  const mins = totalMinutes % 60;
  if (totalHours < 24) {
    return mins > 0 ? `${totalHours}小时${mins}分后重置` : `${totalHours}小时后重置`;
  }
  const days = Math.floor(totalHours / 24);
  const hours = totalHours % 24;
  return hours > 0 ? `${days}天${hours}小时后重置` : `${days}天后重置`;
}

export function formatRelativeAge(timestampMs: number, nowMs = Date.now()): string {
  if (!timestampMs || timestampMs <= 0) return '';
  const diffMs = Math.max(0, nowMs - timestampMs);
  if (diffMs < 60_000) return '刚刚';
  const mins = Math.floor(diffMs / 60_000);
  if (mins < 60) return `${mins} 分钟前`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours} 小时前`;
  const days = Math.floor(hours / 24);
  return `${days} 天前`;
}

export function quotaStatusLabel(status: QuotaStatus): string {
  switch (status) {
    case 'ready': return '已就绪';
    case 'not_installed': return '未安装';
    case 'unauthenticated': return '需登录';
    case 'api_key': return 'API Key';
    case 'error': return '无法获取额度，请刷新重试';
    default: return String(status || '未知状态');
  }
}

export function normalizeQuotaSnapshot(raw: unknown): QuotaSnapshot | null {
  if (!raw || typeof raw !== 'object') return null;
  const obj = raw as Partial<QuotaSnapshot>;
  if (!Array.isArray(obj.providers)) return null;
  const providers: ProviderQuota[] = [];
  for (const item of obj.providers) {
    if (!item || typeof item !== 'object') continue;
    if (item.provider !== 'codex' && item.provider !== 'antigravity') continue;
    if (item.source != null && item.source !== 'live' && item.source !== 'cache') continue;
    const windows: QuotaWindow[] = item.status === 'ready' && Array.isArray(item.windows)
      ? item.windows
          .filter((w): w is QuotaWindow => !!w && typeof w === 'object' && Number.isFinite(w.remainingPercent))
          .map(w => ({
            id: String(w.id || ''),
            label: String(w.label || '限额'),
            ...(w.group ? { group: String(w.group) } : {}),
            remainingPercent: Math.max(0, Math.min(100, Math.round(w.remainingPercent))),
            resetsAt: typeof w.resetsAt === 'number' && w.resetsAt > 0 ? w.resetsAt : null,
            ...(typeof w.windowSeconds === 'number' && w.windowSeconds > 0 ? { windowSeconds: w.windowSeconds } : {})
          }))
      : [];
    const rawStatus = VALID_QUOTA_STATUSES.has(item.status as QuotaStatus) ? (item.status as QuotaStatus) : 'error';
    const noValues = item.provider === 'antigravity' && rawStatus === 'ready' &&
      Array.isArray(item.windows) && item.windows.length === 0;
    const message = (typeof item.message === 'string' && item.message.trim()) || (noValues ? '当前套餐未提供剩余额度数值' : '');
    providers.push({
      provider: item.provider,
      status: rawStatus === 'ready' && !windows.length && !noValues ? 'error' : rawStatus,
      ...(typeof item.accountReady === 'boolean' ? { accountReady: item.accountReady } : {}),
      ...(item.source ? { source: item.source } : {}),
      ...(item.stale || item.source === 'cache' ? { stale: true } : {}),
      fetchedAt: Number.isFinite(item.fetchedAt) ? item.fetchedAt : 0,
      windows,
      ...(message ? { message } : {})
    });
  }
  return {
    updatedAt: typeof obj.updatedAt === 'number' ? obj.updatedAt : 0,
    ...(typeof obj.validUntil === 'number' ? { validUntil: obj.validUntil } : {}),
    providers
  };
}

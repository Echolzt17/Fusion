import type { Account, WindowQuota } from './PoolTelemetry';

export const QUOTA_REFRESH_SECONDS = 600;

export function quotaIsStale(updatedAt: number, now = Date.now()): boolean {
  const age = Math.floor(now / 1000) - updatedAt;
  return !Number.isFinite(age) || age < 0 || age > QUOTA_REFRESH_SECONDS;
}

export function quotaUpdatedLabel(updatedAt: number, now = Date.now()): string {
  const age = now / 1000 - updatedAt;
  if (!Number.isFinite(age) || age < 0) return '更新时间待核实';
  if (age < 60) return '刚刚更新';
  if (age < 3600) return `${Math.floor(age / 60)} 分钟前更新`;
  if (age < 86400) return `${Math.floor(age / 3600)} 小时前更新`;
  return `${Math.floor(age / 86400)} 天前更新`;
}

export function quotaWindowStale(account: Account, window?: WindowQuota, now = Date.now()) {
  const business = window?.fusionObservedAt != null && window.fusionSource !== 'query';
  const at = window?.fusionObservedAt ?? account.quota?.updatedAt;
  return (!business && !!account.quotaError) || at == null || quotaIsStale(at, now)
    || (window?.reset_at != null && window.reset_at <= now / 1000);
}

export function remainingQuota(window?: WindowQuota): number | null {
  const used = window?.used_percent;
  return typeof used === 'number' && used >= 0 && used <= 100 ? 100 - used : null;
}

// A successful query can omit a window or race a newer business sample.
// Prefer the actual observation time over the last account lookup.
export function quotaObservation(account: Account) {
  const quota = account.quota;
  if (!quota) return null;
  const windows = [quota.rateLimit?.primary_window, quota.rateLimit?.secondary_window]
    .filter((window): window is WindowQuota => remainingQuota(window) != null);
  const times = windows.map(window => window.fusionObservedAt ?? quota.updatedAt)
    .filter(at => Number.isFinite(at) && at > 0 && at <= Date.now() / 1000);
  if (!times.length) return null;
  return {
    updatedAt: Math.max(...times),
    stale: windows.every(window => quotaWindowStale(account, window)),
  };
}

export function quotaPercent(value: number, compact = false): string {
  if (value > 0 && value < 1) return compact ? '<1%' : '不足 1%';
  if (value > 5 && value < 5.05) return '>5%';
  return (value > 0 && value <= 10 && !Number.isInteger(value) ? value.toFixed(1) : Math.round(value)) + '%';
}

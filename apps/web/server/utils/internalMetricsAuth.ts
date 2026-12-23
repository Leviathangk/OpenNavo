import { isTrustedProxy } from './client-ip';
import { authorized } from './pageCache';

export interface MetricsAuthConfig {
  internalSecret: string;
  metricsSecret?: string;
  metricsAllowlist?: string;
}

export function isLoopbackAddress(remoteAddress: string | undefined): boolean {
  const normalized = remoteAddress?.replace(/^::ffff:/, '') ?? '';
  return normalized === '127.0.0.1' || normalized === '::1';
}

/**
 * Gate GET /metrics on the internal server:
 * 1) If NUXT_METRICS_SECRET is configured, require Bearer match unconditionally (fail-closed).
 * 2) Otherwise allow valid Bearer NUXT_INTERNAL_SECRET, container-local loopback (drain probes),
 *    or an explicit peer IP listed in NUXT_METRICS_ALLOWLIST (e.g. Prometheus's fixed monitoring IP).
 * 3) All other peers on shared Docker networks are rejected with 401.
 */
export function metricsAuthorized(
  remoteAddress: string | undefined,
  authorizationHeader: string | undefined,
  config: MetricsAuthConfig
): boolean {
  const dedicated = (config.metricsSecret ?? '').trim();
  if (dedicated) {
    return authorized(authorizationHeader, dedicated);
  }
  if (authorized(authorizationHeader, config.internalSecret)) {
    return true;
  }
  if (isLoopbackAddress(remoteAddress)) {
    return true;
  }
  const allowlist = (config.metricsAllowlist ?? '').trim();
  if (allowlist && isTrustedProxy(remoteAddress, allowlist)) {
    return true;
  }
  return false;
}

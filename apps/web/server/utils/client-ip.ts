import { isIP } from 'node:net';

function isExplicitProxyIP(value: string): boolean {
  const normalized = value.replace(/^::ffff:/, '');
  if (!normalized || normalized.includes('/') || normalized.includes('*') || !isIP(normalized)) {
    return false;
  }
  return normalized !== '0.0.0.0' && normalized !== '::' && normalized !== '0:0:0:0:0:0:0:0';
}

/** Only the socket peer can establish the proxy hop; forwarded headers never establish trust. */
export function isTrustedProxy(peer: string | undefined, trustedProxies: string): boolean {
  const address = peer?.replace(/^::ffff:/, '');
  if (!address || !isExplicitProxyIP(address)) return false;
  return trustedProxies
    .split(',')
    .map(value => value.trim())
    .some(value => isExplicitProxyIP(value) && value.replace(/^::ffff:/, '') === address);
}

// Accept forwarded addresses only from explicitly trusted connections; use the rightmost value to ignore forged client prefixes.
export function clientIP(
  peer: string | undefined,
  forwarded: string | undefined,
  trustedProxies: string
): string | undefined {
  const address = peer?.replace(/^::ffff:/, '');
  if (!address || !isIP(address)) return undefined;
  if (!isTrustedProxy(peer, trustedProxies)) return address;
  const forwardedIP = forwarded?.split(',').at(-1)?.trim();
  return forwardedIP && isIP(forwardedIP) ? forwardedIP : address;
}

import { localStg } from '@/utils/storage';

/**
 * Auth credentials live exclusively in server-managed HttpOnly SameSite cookies.
 * Purge any legacy localStorage token entries left by older builds.
 */
export function clearAuthStorage() {
  localStg.remove('token');
  localStg.remove('refreshToken');
}

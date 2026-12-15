import { IpcError } from '@/ipc/client';

type TranslateFn = (key: string, params?: Record<string, unknown>) => string;
type ExistsFn = (key: string) => boolean;

/**
 * Format iPhone Manager IPC errors accurately without leaking Homebrew-specific messages
 * from generic `errors.E_NOT_FOUND` / `errors.E_CONFLICT` / `errors.E_FULL_DISK_ACCESS`.
 */
export function formatIphoneError(
  error: unknown,
  t: TranslateFn,
  te: ExistsFn,
  fallback: (err: unknown) => string
): string {
  if (error instanceof IpcError) {
    if (error.code === 'E_NOT_FOUND') {
      if (error.message.startsWith('tool_missing:')) {
        const tool = error.message.slice('tool_missing:'.length) || 'libimobiledevice';
        return t('iphone.errors.toolMissing', { tool });
      }
      return t('iphone.errors.notFound');
    }
    if (error.code === 'E_CONFLICT') {
      if (error.message === 'backup_already_in_progress') {
        return t('iphone.errors.backupInProgress');
      }
      return t('iphone.errors.targetConflict');
    }
    if (error.code === 'E_FULL_DISK_ACCESS') {
      return t('iphone.errors.fullDiskAccess');
    }
    if (error.code === 'E_CHECKSUM') {
      return t('iphone.errors.checksumMismatch');
    }
    if (error.code === 'E_IPHONE_BACKUP_PASSWORD') {
      if (error.message === 'backup_encryption_not_enabled') {
        return t('iphone.errors.encryptionNotEnabled');
      }
      if (error.message === 'device_backup_encryption_active') {
        return t('iphone.errors.encryptionActive');
      }
    }
    const codeKey = `errors.${error.code}`;
    if (te(codeKey)) return t(codeKey);
  }
  return fallback(error);
}

<script setup lang="ts">
import { useI18n } from 'vue-i18n';
import { OnButton, OnCard, OnToggle } from '@opennavo/ui';
import SettingRow from './SettingRow.vue';
import type { AppSettings } from '@/ipc/client';
import { useSettingsStore } from '@/stores';
import { usePackageState } from '@/composables/usePackageState';
import { useToasts } from '@/composables/useToasts';
import { displayPath } from '@/utils/paths';
import { pickFolder } from '@/utils/files';
import { formatIphoneError } from '@/utils/iphoneErrors';

const { t, te } = useI18n();
const settings = useSettingsStore();
const toasts = useToasts();
const { errorText } = usePackageState();

async function save<K extends keyof AppSettings>(key: K, value: AppSettings[K]) {
  try {
    await settings.update(key, value);
    toasts.push({ tone: 'success', title: t('settings.saved') });
  } catch (error) {
    toasts.push({
      tone: 'danger',
      title: t('errors.actionFailed'),
      description: formatIphoneError(error, t, te, errorText)
    });
  }
}

async function chooseDir(key: 'iphoneBackupRoot' | 'iphonePhotoExportDir' | 'iphoneRecoveryDir') {
  const path = await pickFolder();
  if (path) await save(key, path);
}
</script>

<template>
  <OnCard v-if="settings.value" padding="none">
    <SettingRow
      :label="t('iphone.settings.backupRoot')"
      :hint="
        settings.value.iphoneBackupRoot
          ? displayPath(settings.value.iphoneBackupRoot)
          : t('iphone.settings.backupRootDefault')
      "
      label-id="setting-iphoneBackupRoot"
    >
      <OnButton
        v-if="settings.value.iphoneBackupRoot"
        variant="ghost"
        size="xs"
        @click="save('iphoneBackupRoot', null)"
      >
        {{ t('iphone.settings.resetDefault') }}
      </OnButton>
      <OnButton variant="secondary" size="sm" icon="folder" @click="chooseDir('iphoneBackupRoot')">
        {{ t('iphone.settings.chooseFolder') }}
      </OnButton>
    </SettingRow>

    <SettingRow
      :label="t('iphone.settings.photoExportDir')"
      :hint="
        settings.value.iphonePhotoExportDir
          ? displayPath(settings.value.iphonePhotoExportDir)
          : t('iphone.settings.photoExportDirDefault')
      "
      label-id="setting-iphonePhotoExportDir"
    >
      <OnButton
        v-if="settings.value.iphonePhotoExportDir"
        variant="ghost"
        size="xs"
        @click="save('iphonePhotoExportDir', null)"
      >
        {{ t('iphone.settings.resetDefault') }}
      </OnButton>
      <OnButton variant="secondary" size="sm" icon="folder" @click="chooseDir('iphonePhotoExportDir')">
        {{ t('iphone.settings.chooseFolder') }}
      </OnButton>
    </SettingRow>

    <SettingRow
      :label="t('iphone.settings.recoveryDir')"
      :hint="
        settings.value.iphoneRecoveryDir
          ? displayPath(settings.value.iphoneRecoveryDir)
          : t('iphone.settings.recoveryDirDefault')
      "
      label-id="setting-iphoneRecoveryDir"
    >
      <OnButton
        v-if="settings.value.iphoneRecoveryDir"
        variant="ghost"
        size="xs"
        @click="save('iphoneRecoveryDir', null)"
      >
        {{ t('iphone.settings.resetDefault') }}
      </OnButton>
      <OnButton variant="secondary" size="sm" icon="folder" @click="chooseDir('iphoneRecoveryDir')">
        {{ t('iphone.settings.chooseFolder') }}
      </OnButton>
    </SettingRow>

    <SettingRow
      :label="t('iphone.settings.encryptedBackup')"
      :hint="t('iphone.settings.encryptedBackupHint')"
      label-id="setting-iphoneBackupEncrypted"
    >
      <OnToggle
        :model-value="settings.value.iphoneBackupEncrypted"
        aria-labelledby="setting-iphoneBackupEncrypted"
        @update:model-value="value => save('iphoneBackupEncrypted', value)"
      />
    </SettingRow>
  </OnCard>
</template>

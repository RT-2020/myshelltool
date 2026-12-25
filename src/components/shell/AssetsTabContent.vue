<script setup lang="ts">
/**
 * AssetsTabContent — 设置·资产 tab（v0.20，SSH P0-1）。
 *
 * 当前内容：OpenSSH config 导入入口（预览/勾选/导入流程在 SshImportDialog
 * 的 AppModal 里，App.vue 根级挂载——不走 GlobalModals）。后续批量执行等
 * 资产域设置在此追加。
 */
import { HardDriveDownload, Server } from 'lucide-vue-next';
import { useAssetsStore } from '@/stores/assets';
import AppButton from '@/components/ui/AppButton.vue';

const assetsStore = useAssetsStore();
</script>

<template>
  <div class="stack">
    <section class="block">
      <header class="block-head"><HardDriveDownload :size="12" />从 OpenSSH config 或 CSV 导入</header>
      <p class="muted">
        预览主机、端口、用户名和目标分组。重复项默认跳过，改名后可另存为新连接。
        只导入连接元数据，密码和私钥内容不会导入。
      </p>
      <AppButton variant="primary" size="sm" @click="assetsStore.openImportDialog()">
        <Server :size="12" />打开导入向导…
      </AppButton>
    </section>
  </div>
</template>

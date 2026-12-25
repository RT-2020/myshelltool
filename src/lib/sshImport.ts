/** 同一份预览支持 OpenSSH 与 CSV。只传递连接元数据，不接收凭据或现有资产 ID。 */
import type {
  SshImportCandidate,
  SshImportPreview
} from '@/types/domain';
import { invokeBackend } from '@/services/backend';

/** 拉取预览（path 缺省 = 后端解析 ~/.ssh/config）。 */
export async function previewSshConfig(path?: string): Promise<SshImportPreview> {
  return invokeBackend<SshImportPreview>('import_ssh_config_preview', path ? { path } : {});
}

/**
 * proxyJump 导入净化：逗号链（OpenSSH 的 `ProxyJump j1,j2`）与 `user@host`
 * 形态不支持直接导入（链的每一跳必须是资产库成员、跳板用户取匹配资产）——
 * 丢弃该字段并返回警告，资产本体照常导入。链式需拆为多个资产逐跳配置
 * （target.jump_host=j1，j1 资产.jump_host=j2，上限 4 跳）。
 */
export function sanitizeProxyJump(proxyJump: string | null | undefined): {
  jumpHost: string | undefined;
  warning: string | null;
} {
  const value = proxyJump?.trim();
  if (!value) return { jumpHost: undefined, warning: null };
  if (value.includes(',')) {
    return {
      jumpHost: undefined,
      warning: `ProxyJump '${value}' 为链式形态（逗号分隔）——不支持直接导入，已跳过该字段；链式跳板需拆为多个资产逐跳配置（上限 4 跳）`
    };
  }
  if (value.includes('@') || value.includes('/')) {
    return {
      jumpHost: undefined,
      warning: `ProxyJump '${value}' 含用户名/路径形态——不支持，已跳过该字段；跳板标识请用 host 或 host:port（登录用户取资产库中该主机的资产）`
    };
  }
  return { jumpHost: value, warning: null };
}

export function metadataRow(candidate: SshImportCandidate, name: string, fallbackGroup: string) {
  const { jumpHost } = sanitizeProxyJump(candidate.proxyJump);
  return {
    originalName: candidate.alias,
    name: name.trim(),
    host: candidate.host,
    port: candidate.port,
    username: candidate.username || '',
    identityFile: candidate.identityFile || null,
    jumpHost: jumpHost ?? null,
    group: candidate.group?.trim() || fallbackGroup.trim() || '导入'
  };
}

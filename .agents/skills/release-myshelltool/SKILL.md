---
name: release-myshelltool
description: 发布 myshelltool Windows x64 原生版。适用于版本 bump、native-v 标签、安装包打包、更新签名和发布验证。
---

# 发布 Windows 原生版

版本源为 `crates/myshelltool-desktop/Cargo.toml` 和同目录 `Cargo.lock` 中的 `myshelltool-desktop` 包。标签使用 `native-vX.Y.Z`。公开发布、推标签及设为 latest 前须有用户授权。

1. 查看工作区、上一原生标签和目标版本。更新原生 manifest 版本，让 Cargo 更新对应锁文件条目。检查 diff，避免引入无关的依赖版本变动。同步下载页和随包更新说明。
2. 使用 Windows 构建环境执行原生测试与打包。按[原生使用说明](../../../crates/myshelltool-desktop/使用说明.md#从源码构建)生成同版本便携包和 NSIS 安装包。正式构建按[更新渠道验证](../../../crates/myshelltool-desktop/原生更新渠道验证.md#构建配置)注入公开的清单 URL 与公钥。构建不需要签名私钥。
3. 对便携包与安装包生成 `myshelltool-native-X.Y.Z-SHA256SUMS.txt`。每行使用 `<64 位 SHA-256><两个空格><文件名>`。离线核对版本、安装器身份、包成员与哈希。保存有意义的发布正文，签名任务会将正文写入更新清单。
4. 确认目标提交后按授权创建并推送标签。用对应标签创建公开的稳定 GitHub Release，初次上传选择 `--latest=false`，上传下表前三个文件，以便完成签名后再切换渠道。
5. 对该标签运行 `sign-native-release.yml`，先保持 `make_latest=false`。任务需要仓库 Secret `MYSHELLTOOL_NATIVE_UPDATE_PRIVATE_KEY`。等待任务完成，核对该标签的四个产物和签名日志中的公钥。日志中的公钥应与原生构建使用的公钥一致。生成的 `native-latest.json` 需可验签，URL、长度、SHA-256 及正文均与已上传产物匹配。
6. 保持当前 latest，运行 `verify-native-upgrade.yml`，以当前稳定版为 `previous`、候选标签为 `candidate`。GitHub 托管 Windows 环境会安装上一版，验证签名清单和下载安装包，执行升级，再核对原生安装登记、快捷方式与原有配置。测试失败时先修复再切换渠道。
7. 完成验收后按授权将该 Release 设为 latest。确认 `releases/latest/download/native-latest.json` 能获取到刚验证的文件，并核对应用的更新检查结果。

| 产物 | 文件名 |
| --- | --- |
| Windows x64 安装包 | `myshelltool-native-X.Y.Z-windows-x86_64-setup.exe` |
| Windows x64 便携包 | `myshelltool-native-X.Y.Z-windows-x86_64-portable.zip` |
| 安装包与便携包 SHA-256 | `myshelltool-native-X.Y.Z-SHA256SUMS.txt` |
| 签名更新清单 | `native-latest.json` |

在 Windows PowerShell 可用 `gh workflow run sign-native-release.yml --ref master -f tag=native-vX.Y.Z -f make_latest=false` 启动签名，再用 `gh run watch <运行 ID> --exit-status` 等待。发布状态用 `gh release view native-vX.Y.Z` 查看。relay 镜像走独立的 `docker-relay.yml`。

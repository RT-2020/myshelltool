# myshelltool 产品页

`site/` 是独立的静态站点，介绍 Windows 原生客户端并链接到 GitHub Release。当前的下载文件对应 `native-v1.0.11`。工作台实拍取自原生客户端的隔离 SSH 回环测试，本机目录字段已遮盖。

## 预览

```powershell
node site/serve.mjs
```

在浏览器访问 `http://127.0.0.1:41730/`。静态托管时使用 `site/` 作为站点目录，无需构建。

`audit.mjs` 是可选的页面检查脚本，使用 Playwright。需要运行时可执行 `npm install --prefix site --no-save --package-lock=false playwright@1.60.0` 和 `npx --prefix site playwright install chromium`，再运行 `node site/audit.mjs`。发布站点只需要页面、样式、站点元信息与 `assets/`，无需部署本地审计依赖。

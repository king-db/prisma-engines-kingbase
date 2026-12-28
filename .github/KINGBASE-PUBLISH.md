# Prisma 5 KES 原生引擎自动分发配置

源码仓库：[king-db/prisma-engines-kingbase](https://github.com/king-db/prisma-engines-kingbase/tree/5.22.0_kingbase)，版本分支：`5.22.0_kingbase`。
分发仓库：[king-db/prisma-engine-release](https://github.com/king-db/prisma-engine-release)，上传分支：`main`。

本流程构建 Prisma 5 的三个原生产物：Schema Engine、Query Engine 和 Query Engine Node-API 库，支持 Linux x64（OpenSSL 3）和 Windows x64。Wasm 与框架 npm 包仍按 README 中的流程另行发布。

两个仓库的名称及触发分支已写在 `.github/workflows/build-engines-kingbase.yml` 中：`resolve` 任务限定源码仓库，`on.push.branches` 指定版本分支，`Checkout engine mirror` 步骤指定分发仓库及上传分支。

## 由维护者完成的一次性设置

1. 在源码仓库的 **Settings → Actions → General** 中启用 Actions，允许工作流引用 `actions/*` 和 `actions-rust-lang/setup-rust-toolchain`。工作流自身的 `GITHUB_TOKEN` 只申请源码读取权限。
2. 为分发仓库准备写入凭据。可以使用组织允许的 fine-grained personal access token：Resource owner 选择 `king-db`，Repository access 只选择 `prisma-engine-release`，Repository permissions 中授予 **Contents: Read and write**。令牌所属账号也必须有目标仓库的写入权限；如组织要求审批，先由组织批准。目标仓库的分支规则须允许该账号向 `main` 推送。
3. 在源码仓库的 **Settings → Secrets and variables → Actions → New repository secret** 添加 `ENGINES_BINARIES_TOKEN`，值为上一步的令牌。凭据只保存在 GitHub Secrets 中。源仓库自动生成的 `GITHUB_TOKEN` 不能代替另一个仓库的写入凭据。
4. 在分发仓库的 **Settings → Pages** 配置静态文件发布。使用分支发布时选择 **Deploy from a branch → main → /(root)**；已有可发布相同目录的 Pages 工作流时保留现有配置。确认以下下载根地址可用：

   ```text
   https://king-db.github.io/prisma-engine-release/
   ```

V5 与 V7 合并到上述同一个源码仓库后，可以使用同一个 `ENGINES_BINARIES_TOKEN`。这些设置不会随 Fork 或 PR 自动迁移，需要目标仓库维护者配置。Secret 缺失时，主工作流会在编译前提示错误。

参考 GitHub 官方说明：[Actions Secret](https://docs.github.com/en/actions/how-tos/write-workflows/choose-what-workflows-do/use-secrets)、[工作流身份验证](https://docs.github.com/en/actions/tutorials/authenticate-with-github_token)、[GitHub Pages 发布来源](https://docs.github.com/en/pages/getting-started-with-github-pages/configuring-a-publishing-source-for-your-github-pages-site)。

## 触发方式

- 自动：代码合并或推送至 `5.22.0_kingbase`，且变更匹配工作流的 `paths`。仅修改 README 等文档不会触发构建。Fork 和外部 PR 不触发上传。
- 手动：在 **Actions → Build and publish Prisma 5 Kingbase Engines → Run workflow** 中选择 `5.22.0_kingbase` 分支，`enginesRef` 填写要构建的源码提交号或分支，默认 `5.22.0_kingbase`。该入口只在工作流文件也存在于源码仓库默认分支时可用；仅在版本分支添加工作流不影响上述 push 触发方式。
- 单平台工作流也可以手动运行，只生成供下载的 Actions artifact，不会单独上传到分发仓库。

主流程解析一个完整提交号，两个平台均检出该提交。构建命令显式启用 `query-engine/sql`，并只清理三个引擎入口的旧缓存，避免二进制携带旧提交号。打包脚本核对两个可执行文件的版本和 Node-API 库的提交号；Linux 还检查三个产物的 OpenSSL 3 动态依赖。

两个平台全部构建成功、版本与校验和验证通过后，才执行上传。发布前会在临时的本地 Git 仓库中运行发布脚本测试，验证校验失败、重复发布、旧产物保护及并发写入处理。

## 分发结果

每个源码提交号使用独立目录，文件名与 V5 框架的下载规则一致：

```text
all_commits/<40位源码提交号>/debian-openssl-3.0.x/schema-engine.gz
all_commits/<40位源码提交号>/debian-openssl-3.0.x/query-engine.gz
all_commits/<40位源码提交号>/debian-openssl-3.0.x/libquery_engine.so.node.gz
all_commits/<40位源码提交号>/windows/schema-engine.exe.gz
all_commits/<40位源码提交号>/windows/query-engine.exe.gz
all_commits/<40位源码提交号>/windows/query_engine.dll.node.gz
```

每个 gzip 包配套 `<原文件名>.gz.sha256` 和 `<原文件名>.sha256`，分别校验压缩包和解压内容；两个平台共 18 个文件。下载地址中不添加 `main`：

```text
https://king-db.github.io/prisma-engine-release/all_commits/<源码提交号>/<平台>/<文件名>
```

已有文件与本次产物不一致时拒绝覆盖。V5、V7 按各自源码提交号存放，不会覆盖彼此的目录；主工作流共用同一个发布并发组，V5 发布脚本也会处理目标分支被其他发布更新的情况。

上传完成后需等待 Pages 部署完成，并核对引擎包和两种校验文件均可下载。随后由框架维护者更新 V5 框架固定的引擎提交号，验证安装、查询和迁移，再发布框架 npm 包。

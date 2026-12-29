# GitHub Release 发布与恢复

本流程向 [GitHub Releases](https://github.com/doiito/ascent-interpreter/releases) 交付 Linux 命令行程序。库的 crates.io 发布、生产性能审批和生产部署各自独立。ARM64 仅做 QEMU 功能验证。正式部署还需按[生产门禁](release.md)审批。

## 文档站部署

[在线文档](https://doiito.github.io/ascent-interpreter/) 使用 GitHub Pages，站点路径为 `/ascent-interpreter/`。推送到 master 的变更涉及 `docs/**` 或 `.github/workflows/deploy-docs.yml` 时，[Deploy Docs](https://github.com/doiito/ascent-interpreter/actions/workflows/deploy-docs.yml) 自动构建并部署。仅修改仓库根目录 README 不会触发站点更新。文档部署不会发布新版本。

需要重建当前站点时，在工作流页选择 Run workflow 和 master。构建通过后还需检查 deploy 任务及站点的 HTTPS 地址。部署被跳过时，检查 [Pages 设置](https://github.com/doiito/ascent-interpreter/settings/pages) 中的发布源是否为 GitHub Actions，确认启用后重新触发工作流。工作流已有构建和上传步骤。恢复旧内容时，将已验证的文档修正提交到 master 并检查首页、静态资源、指南和验收记录。

## 日常 CI 自动生成发布包

推送到 master、向 master 提交 PR 或手动运行 [CI](https://github.com/doiito/ascent-interpreter/actions/workflows/ci.yml) 都会触发构建。三个检查任务通过后，assemble 自动生成 `release-assets`。在运行摘要点击 Download release-assets，或从 Artifacts 区域下载。解压 ZIP 后核对两包摘要。也可选择具体运行编号下载。

```bash
gh run list --repo doiito/ascent-interpreter --workflow ci.yml --status success --limit 5
gh run download RUN_ID --repo doiito/ascent-interpreter --name release-assets --dir dist
(cd dist && sha256sum --check SHA256SUMS)
```

将 RUN_ID 换为目标提交的运行编号，使用空目录接收。每个成功运行独立保存附件，过期时间取决于仓库设置。相同清单版本可能对应多个提交，用各包的 `BUILD.json` 与运行页 SHA 核对。PR 构建对应被测试的合并提交。两个 `package-*` 附件用于传递单个平台的归档，完整交付取 `release-assets`。普通 CI 不创建 Git 标签或公开版本。

CI 在原生检查作业内还会生成独立的 `wasm32-wasip1` 附件，包含 WASI 命令模块、Node 运行器、两份示例、README、两份许可、BUILD.json 和 SHA256SUMS。下载后运行 `sha256sum --check SHA256SUMS` 及 `node run-wasi.mjs ascent-interpreter.wasm --expand-macros examples/macros.dl`。两条正向结果为 (1,3) 和 (2,4)。该附件单独保存，Linux 发布清单和标签发布流程保持不变。

## 维护者操作

1. 修改 `Cargo.toml` 中的版本，按相同版本更新 `Cargo.lock` 和 `fuzz/Cargo.lock` 的本包条目，运行 `scripts/check.sh feature F11` 核对独立工程。核对 `cargo metadata --locked --offline --no-deps --format-version 1`，将本次变更从 `CHANGELOG.md` 的 Unreleased 移到对应版本，复核 README 和兼容性记录。合入目标提交后再演练。
2. 在 [Release 工作流](https://github.com/doiito/ascent-interpreter/actions/workflows/release.yml) 的 Run workflow 中选分支，或运行下方命令。等待 version 和 quality 下的各项检查及 assemble 通过，确认 publish 为 skipped。在同一次运行的 Artifacts 中下载 `release-assets` 并核对提交、两个压缩包和校验和。演练只产生 Actions 临时附件。
3. 对同一已复核提交推送版本标签。标签名以小写 `v` 开头，严格匹配包版本。下例从当前已检出的清单取值，仅在决定对外发布后执行第二组命令。不要重复使用标签。

```bash
gh workflow run release.yml --ref master
gh run list --workflow release.yml --event workflow_dispatch --limit 3
```

```bash
git fetch origin master --tags
test -z "$(git status --porcelain)" &&
  test "$(git rev-parse HEAD)" = "$(git rev-parse origin/master)" &&
  tag=$(python3 -c 'import tomllib; print("v" + tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])') &&
  git tag -a "$tag" -m "Release $tag" HEAD &&
  git push origin "refs/tags/$tag"
```

4. 核对远端版本的标签、提交、预发布状态、说明、两个平台的附件与 `SHA256SUMS`。对脚本或他人已在网页发布的版本，[published 事件](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#release)会尝试补齐缺包。公开在先会留下缺少附件的时间窗口。[不可修改的版本](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases)必须优先使用标签方式，让附件在公开前到位。

## 下载与校验

从同一发布页将目标架构压缩包与 `SHA256SUMS` 保存到空目录。x86-64 包面向 Linux GNU 环境，按 Ubuntu 24.04 构建，旧版 glibc 需另行验证。ARM64 包面向 Linux musl。只下载其中一个包时可运行 README 的单包命令。下载两包后务必在同一目录执行 `sha256sum --check SHA256SUMS`，要求两项均为 OK。校验和用于核对文件完整性，另需核对发布来源与标签。

每个 Linux 归档含独立目录和九个文件，包括 LICENSE-MIT、LICENSE-APACHE 以及 paths.dl、macros.dl 和 shared.dl 三份示例。核对 `BUILD.json` 的 commit、target、tag 和 binary_sha256，运行解压目录中的 `./ascent-interpreter --jit-stats --profile examples/paths.dl` 应输出 3 条边、6 条可达路径，报告两层机器码接管和零次回退。两端再执行 `./ascent-interpreter --profile --layer-workers 4 examples/shared.dl`，与 `--no-compact-joins` 的完整 stdout 对照。应有四层并行、一次邻接表构建、三次复用、六次快照复用和 4084 次探测排除。未命中、出现容量回退或结果不同都会阻断打包验收。

## DESIGN

| 需求 | 消费者与边界 | 失败语义及恢复 |
| --- | --- | --- |
| F09-01 | 维护者使用三段数字版本，可加预发布后缀，最多 80 个字符，不允许构建元数据。保留普通分支 CI 和拉取请求门禁 | 标签、清单、锁文件、事件提交不一致时停止。修订后换用正确版本 |
| F09-02 | 两种 Linux CLI 的用户。仅交付默认功能的 Release 构建，每包和解压后的 tar 各限 64 MiB，单次运行示例上限 60 秒 | 任一构建、清单、权限位、结果、JIT 接管或摘要检查失败均阻止上传。临时产物只用于排查 |
| F09-03 | 标签发布者。普通任务只读仓库，发布任务单独申请 contents 写入权。同一引用串行，远端标签最多解引用八层。发布任务上限 10 分钟 | 手动运行、标签删除、移动或身份无法确认时不写。遇到现有草稿交由维护者审阅 |
| F09-04 | 从网页发版及重跑的维护者。最多处理两包和一个摘要文件。不改说明和其他附件 | 所有已有同名文件需先匹配远端 SHA-256。缺摘要、冲突或不可修改时停止，保留原文件 |
| F09-05 | 日常 CI 使用者。单个运行自动生成一个包含两包和摘要的 ZIP，组装限 10 分钟 | 所有质量任务成功后才组装。下载使用同一次运行的附件 |
| F09-06 | 仓库维护者。CI 只有读取仓库权限，发布入口额外检查事件类型和标签引用 | 分支推送、PR 和手动执行只出包，不创建或修改公开版本 |

## BUILT

[Release](https://github.com/doiito/ascent-interpreter/blob/master/.github/workflows/release.yml) 通过[可复用工作流](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows)调用同一提交的 CI。x86-64 执行源策略、格式、四种 Clippy 配置、测试清单、文档和快速性能检查。ARM64 执行交叉 Clippy、全功能及最小功能清单。单独的 nightly ASan 作业执行泄漏检查。每个原生或交叉构建任务限 60 分钟，诊断任务限 45 分钟。Rust 1.98.1、两项编译并发、GCC 与 G++ 14.2.0，依赖按锁文件预取后离线构建。托管 ARM64 使用 Ubuntu 交叉编译驱动和 Rust 自带的 musl 库，本地严格交叉门禁使用 musl GCC。

两个构建任务各自检查归档内的 ELF 和可执行权限，运行解释器、JIT 并对照完整输出。还会临时生成 128 条互递归规则，对比单入口和两线程编译四段的完整输出，核验同一层的实际接管与零回退。组装任务只读归档成员，核对两包的提交、文档、示例和构建记录并生成校验和。写入任务重新验证整套附件，不执行下载的二进制。版本标签触发的首次发布使用 [gh release create](https://cli.github.com/manual/gh_release_create) 的已有标签检查和自动说明，先创建草稿、上传文件再公开。带预发布后缀的版本自动标为 prerelease，排除 Latest。已有公开版本只使用[无覆盖上传](https://cli.github.com/manual/gh_release_upload)，结束时核对远端三个摘要。工作流只用仓库临时令牌，不需要个人令牌。

## 失败恢复与回滚

- 若 GitHub Actions 未运行，确认工作流已存在于目标提交，仓库允许 Actions 使用本流程引用的官方动作，标签匹配，并检查组织是否限制发布任务写入。普通 master 推送的包在 CI 运行摘要中，只有标签或已公开版本事件才进入公开发布任务。
- 若质量或打包失败，保留最初的日志和样本。先定位失败的独立门禁。外部依赖恢复时可重跑原提交。需要修改代码时重新审阅并发布新版本。
- 若上传中断，先确认是否留下草稿。维护者核对草稿提交和文件后手动处理，工作流不会接管草稿。公开版本缺少文件可重跑原任务，摘要冲突或不可修改时以新版本纠正。
- 需要回滚时停止分发问题版本，回到此前已验证的版本和校验和，从输入重建引擎。可单独禁用 Release，保留 CI 自动打包。若组装逻辑异常，可回滚到 `84d9ca8` 的手动演练与标签工作流。禁止移动已发布标签或替换同名文件掩盖失败。

## CHECKED

本地配置好[交叉工具链和 QEMU](release.md#qemu-复现配置)后运行 `scripts/check.sh feature F09`。该命令在临时目录完成双架构构建、实包核验与摘要复核，使用合成数据模拟远端写入。它不会创建标签、草稿或正式版本。具体执行记录见[发布自动化](history.md#发布自动化-checked)和[日常 CI 打包](history.md#日常-ci-打包-checked)。

# ascent-interpreter 开发约定

本仓库独立维护。构建只引用本工作树、锁文件和已安装的工具链。保留派生历史、许可和署名。上游 Ascent 用于语言对照。版本更新须核对公开发布包、变更日志和真实输出。

## 交付流程

1. 先读[需求](docs/requirements/requirements.md)、[兼容矩阵](docs/requirements/ascent-compatibility.md)、[历史](docs/requirements/history.md)和[门禁](docs/requirements/release.md)。变更 JIT 前阅读[双架构设计](proposal/双架构JIT优化方案.md)。
2. 给新增行为分配需求编号并说明消费者、资源上限、失败语义、正反例、兼容性和回滚方案。按 DESIGN、BUILT、CHECKED 记录范围和证据。保留失败记录。
3. 自有 Rust 源文件最多 2999 行。测试放在 tests，夹具放在 tests/support。更新测试清单及对应门禁。源代码、注释、脚本、测试和 README 使用英文，设计、需求与验收记录使用中文。
4. 新增业务逻辑使用安全 Rust。已有机器码和底层存储的 unsafe 边界见门禁清单，改动需要记录 ABI、生命周期、对齐及别名约束。计划层禁止 unsafe。新优化必须同时验证结果和实际 JIT 接管，覆盖回退路径。
5. 固定 Rust 1.98.1、edition 2024、resolver 3、原生与交叉 GCC/G++ 14.2.0，使用工作树独立 target、持久盘临时目录、两项编译并发。准备缓存后离线执行锁定构建。
6. 先跑最小反例与相关 feature，再跑 local、verified 和 ARM64 门禁。生产验收单列，保留原始结果，不通过降低样本量、并发或放宽阈值消除失败。
7. 仅提交合成数据。提交前核对暂存清单，排除本地路径、原始方案、凭据、工作日志、二进制及编译中间产物。

## 代码入口与行为约定

- 仓库只发行 `ascent-interpreter`。前端从 `src/syntax/` 解析、脱糖，经 `src/ir.rs` 降低到中间表示，再由 `src/eval/` 分层求值。排查规则时从最小程序开始，逐步核对 IR、规则编译、依赖分层和执行路径。否定会降为 `not` 聚合，分析读集合时也要覆盖否定和聚合。
- CLI 与 REPL 入口在 `src/main.rs`。关系和查询数据写入 stdout，提示、错误、性能与 JIT 诊断写入 stderr。修改命令时用 `tests/cli.rs` 分别核对输出流和退出码。嵌入 API 的例子同时核对 [README](README.md) 和[嵌入指南](docs/guide/embedding.md)。
- 增量变更对照从输入重新运行的结果，检查重复写入、撤销后重新插入、多生产者、无关分支和空差量。紧凑路径与通用解释器比较输出顺序。并行任务只读借用输入并持有各自的输出，全部结束并验证成功后才按顺序写回。
- 注册自定义类型时核对注册时机、空关系升级和通用存储回退。驻留值的编号按插入顺序产生，大小比较必须使用对应表的排序语义。使用逆序注册的字符串验证，另测共享编译器跨引擎复用。

## JIT 排查与测量

- 先画出一轮最内层扫描、探测、过滤与写入的调用链，记录 Rust 回调位置。已完全绑定的存在性探测和提前退出路径也要执行子句条件。核对生成代码、索引选择和实际命中层数，再判断哪里值得优化。
- x86-64 写入 `edi` 会清零 `rdi` 高位，装入 `rdi` 也会覆盖 `edi`。先取出指针字段，再布置可能重叠的参数寄存器。两个后端均须在扩容或轮次切换后重新取得可能失效的地址，复核栈对齐及寄存器保存约定。
- 用 `benches/stages.rs` 区分冷编译准备、索引及环境初始化、执行时间。用 `benches/joins.rs` 观察均匀、倾斜和过滤负载。比较同机实际耗时与离散程度，记录并发、候选数量、缓存命中和容量回退。指令数与缓存未命中仅作归因依据。宏基准是参考值。
- 将可复现的失败、测量范围和未验证项写入[验收历史](docs/requirements/history.md)。出现异常先保留现场并复现，不能用重试中的最佳结果替换首次记录。不得把前代代码的测量或设想当作当前实现的证据。
- 修改分段缓存或发射器时先运行 `scripts/check.sh feature F05`，再用 `python3 -B scripts/segments.py` 比较整层和分段的冷启动、单点更新、热命中。保留原始 CSV，分别核对执行层数、段数、指令字节与可执行缓冲容量。段内不推进轮次，缓存淘汰不得释放执行中的代码。

## 日常操作

- 从仓库根目录执行 `cargo fetch --locked` 准备缓存。独立解析测试工程另运行 `cargo fetch --locked --manifest-path fuzz/Cargo.toml`，更新版本时同步两份锁文件，并执行 `scripts/check.sh feature F11`。按需指定 `ASCENT_GCC_BIN`、`ASCENT_ARM64_PREFIX` 和 `ASCENT_ARM64_RUNNER`。由 `scripts/env.sh` 设置当前工作树的构建目录，禁止向跟踪的配置写入机器路径或引用其他检出目录。
- 先运行 `scripts/check.sh feature FNN` 对应的专项，再运行 `scripts/check.sh local`、`scripts/check.sh verified` 和 `scripts/check.sh feature F06`。内存检查使用 `ASCENT_ASAN_LEAKS=1 scripts/check-asan.sh`。文档变更从 `docs` 目录运行 `bun run build`，并核验正文链接和命令示例。
- 使用非交互 Git 命令，只暂存本次变更。提交前检查 `git diff --cached --check` 和实际补丁，保留已有的未暂存改动。使用仓库门禁检查格式和质量，避免自动重写或暂存整份工作区。
- 发布改动按[发布与恢复](docs/requirements/release-automation.md)执行。推送 master、向 master 提交 PR 和手动 CI 都会自动组装 `release-assets`。从运行摘要下载，核对提交和 SHA-256。手动 Release 演练也只构建和校验附件。推送版本标签会触发公开发布，只有明确要求发版时才操作。

## 扩展功能验收

- 变更规则宏时同时检查默认拒绝和显式展开，覆盖头、体、注册片段、词法参数、析取乘积与递归上限。新增种子放入 `fuzz/seeds`，通过 F11 核对两个入口。
- 跨层调度与层内分区分别计数。只允许独立读写集合同时执行，不嵌套线程。用 `cargo bench --locked --offline --bench scaling` 同时观察大层机器码字节、缓存和完整求值耗时。读取紧凑输出前调用 `materialize()`。
- 安装 `rustup target add wasm32-wasip1` 并准备支持 WASI Preview 1 的 Node.js。运行 `scripts/check.sh feature F13` 复查扩展和模块的实际输出。CI 的 `wasm32-wasip1` 附件独立于 Linux 发布包。

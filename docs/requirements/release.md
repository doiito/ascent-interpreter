# 验收与生产门禁

当前交付为候选版本。发布审批按提交、架构和硬件分别保存证据。任何未跑、异常退出、过滤或遗漏的必测项都阻止相应结论。结果与已知阻断见[跟踪记录](history.md)。

当前数量以 `scripts/targets.tsv` 和 ASan 套件选择为准。README 必须匹配全功能、纯解释器和诊断三种清单。互斥的测试按构建配置分别统计。旧轮次的实跑数字保留在历史中。

## 环境与可重复性

使用 Linux x86-64 或 AArch64、Rust 与 Cargo 1.98.1、edition 2024、resolver 3、GCC 和 G++ 14.2.0、Python 3.11 及以上。每工作树独立 target，编译并发为 2，持久盘临时目录至少留 20 GiB。原生工具链从 PATH 或 `ASCENT_GCC_BIN` 确定。交叉工具链从 `ASCENT_ARM64_PREFIX` 或 PATH 确定，要求 GCC 与 G++ 14.2.0，目标为 aarch64-linux-musl。

F13 先执行 `rustup target add wasm32-wasip1` 并安装支持 Preview 1 的 Node.js。交付模块关闭默认特性，在 Node 执行九个正反例。CI 默认执行相同检查。

首次准备依赖运行 `cargo fetch --locked`。F11 另运行 `cargo fetch --locked --manifest-path fuzz/Cargo.toml` 准备独立工程缓存。正式检查使用锁文件及本地缓存。交叉构建另需 Rust 的 `aarch64-unknown-linux-musl` 目标。GitHub 托管 CI 检查原生和交叉 GCC 与 G++ 14.2.0，使用 Ubuntu 的 AArch64 交叉驱动与 Rust 自带的 musl 启动文件、静态库，在 QEMU 上测试 ARM64。工作树交叉门禁使用专用 musl 工具链。本轮 ARM64 验收以 QEMU 的功能结果为限。

| 命令 | 拒绝条件 |
| --- | --- |
| `scripts/check.sh local` | 需求或版本漂移、超长文件、未登记 unsafe 例外、源码内测试、忽略测试、格式和 Clippy 警告、全量或纯解释器用例数不符 |
| `scripts/check.sh feature F01` | JIT、存储、内部操作或 ABI 回归 |
| `scripts/check.sh feature F02` | CLI、撤销和增量回归 |
| `scripts/check.sh feature F03` | 并发缓存、输出边界、撤销循环和确定性差分失败 |
| `scripts/check.sh feature F04` | 上游版本不符、覆盖矩阵缺行、证据函数在对应模式未运行或未通过 |
| `scripts/check.sh feature F05` | runtime、optimization、cli、segments、incremental、production 清单或执行证据缺失，聚合、计时、局部命中、淘汰、差量、并发和回退回归 |
| `scripts/check.sh feature F06` | 缺少 QEMU、执行器版本不符、严格交叉检查失败，或 ARM64 功能清单不完整 |
| `scripts/check.sh feature F07` | 稳定性判定、单入口计数、投影失效、互递归传播、分区合并顺序或容量回退失败 |
| `scripts/check.sh feature F08` | 最近行失效、多生产者差量、独立分支隔离、缓存计数、容量回退或同核预检失败 |
| `scripts/check.sh feature F09` | [GitHub Release 演练](release-automation.md)的脚本测试、两种默认构建的归档、解释与 JIT 对照或摘要检查失败 |
| `scripts/check.sh feature F10` | 定额误拒、倾斜时漏行或乱序、借用已失效的输入、原生接管与解释回退计数不符 |
| `scripts/check.sh feature F11` | 独立解析测试工程的本地依赖或版本与主包不符、两个入口无法锁定离线检查 |
| `scripts/check.sh feature F12` | [外部评审](review.md)中的宏错误、列类型、溢出、配额、清单、许可与底层审计回归 |
| `scripts/check.sh feature F13` | [扩展方案](extension-design.md)中的跨层并行、宏展开、大层代码量和 WASI 实包执行任一缺失或失败 |
| `scripts/check.sh feature F14` | [按需索引与递归扫描](optimization.md#f14)出现列视图错位、循环不终止、宽行扩容读取错误、碰撞丢失或互递归变体缺失 |
| `scripts/check.sh feature F15` | [批内共享和原生投影](optimization.md#f15)出现跨列误用、错误过滤、候选溢出后部分提交、只读近期副本或漏检保留键 |
| `scripts/check.sh verified` | local 未通过，或默认发布构建、全功能 Release 测试、严格 Rust 文档构建失败 |
| `scripts/check-arm64-cross.sh` | ARM64 musl 编译或 Clippy 失败。指定 `ASCENT_ARM64_RUNNER` 后还要求两个模式的集成测试全过 |
| `scripts/check-asan.sh` | 诊断构建检测到越界、释放后访问、泄漏、进程异常退出或八套测试清单不符 |
| `scripts/check.sh perf` | 缺少新样本、值非法、热 JIT 中位数不低于解释器、提供基线时任一受控项超过预算 |
| `scripts/check.sh production` | 未指定逻辑 CPU 或审核基线或本机 verified、含泄漏检查的 ASan、同核空闲检查、基线对比任一失败 |

F01 至 F03 的专项命令用于定位，不能替代全量清单。实际执行数量来自测试进程摘要。F04 至 F08、F10、F12 至 F15 还校验具体函数名与测试进程输出。全功能要求原生计时器用例，纯解释器构建保留同套件中的其他测试。F05-05 与 01 至 08 子项均要求实跑证据。

## 性能与资源

F05-05 的 `python3 -B scripts/segments.py` 使用锁定离线构建，核验 2400 个样本、实际接管、回退、缓存状态和输出。CI 在 `checks-x86_64` 中保存 `segments.csv` 和 `segments.json`，共享机器上的时间指标只作诊断。缺行、重复、未接管、错误结果和统计不符均阻断 CI。环境配置见[扩展方案](extension-design.md#f05-05)。

生产门禁完成既有基线比较后，以同一 CPU 重新验证空闲状态，再限制分段基准的亲和性。整层对照与默认策略各 100 次，要求 32 条的热运行中位耗时增幅不超过 3%，128、512 条不超过 5%。128 条改一条常量命中至少四段中的三段，准备时间中位数最多为对照的一半。以上时间项双方相对中位绝对偏差均不超过 10%。四线程只检查功能和采样完整性，固定单核上的数据不用于判断多核收益。保留每次的 `target/measurements` 子目录。


格式版本 2 共十项，旧基线必须重新采集。两个图工作负载分别测量解释器、冷 JIT、热 JIT 和参考宏。闭包输入为 100 节点链，三角形为 20 节点有序完全图。快速检查每项预热 1 秒，目标测量时间 2 秒。稳定性检查分别为 2 秒和 5 秒，均取 20 个样本，以每次运行纳秒中位数对比。解释、冷启动、热启动均含新引擎和事实插入，输入已解析。热路径预先编译并共享编译器。预热时核对机器码接管层数与输出行数。另用 64 条独立规则测量同一引擎全量重跑和单输入撤销替换后的增量重算。后两项在计时前构建引擎，计时后检查变更和未变更输出。

1. 在独占、固定 CPU 配置的原生机器上，针对已审核版本运行 `scripts/check.sh perf --cpu "$ASCENT_PERF_CPU" --require-stable --require-quiet --output target/reference.json`。保存提交、工具链、CPU、频率策略及原始样本。将基线归档到只读位置。
2. 在相同环境运行 `scripts/check.sh perf --cpu "$ASCENT_PERF_CPU" --require-stable --require-quiet --baseline "$ASCENT_PERF_BASELINE"`。架构、CPU 标识、固定的单个逻辑 CPU、采样配置和报告格式必须匹配。两个版本的十项归一化样本均须满足相对中位绝对偏差不超过 10%。解释、冷 JIT、热 JIT、全量重跑和增量重算的中位数均不得超过基线的 115%。宏结果用于参考。任何一项失败都保留记录，并排查负载和代码变化。
3. 未来生产审批时在两种架构分别执行 `scripts/check.sh production`，使用各自的审核基线。不得用同一候选生成的文件代替已审核版本基线。工作负载的样本数、并发和阈值不因环境波动而降低。
4. 归档检查日志、`target/performance*.json`、Criterion 原始样本、ASan 日志、运行器版本及测试清单。机器负载异常时复核原始结果，不覆盖失败证据。

可先运行 `scripts/check.sh perf --scan-cores`。单次观察全部可用 CPU 及同核线程，记录采样前后的拓扑和每段占比到 `target/measurements` 下独立的 `cores.json`。无合格逻辑 CPU 时返回非零。不得将该预检用作基准通过证据。

生产门禁强制 `--require-quiet`。在开始采样前，从 Linux 拓扑读取指定 CPU 的同核线程，连续取四段各两秒的处理器计数。每段每线程非空闲时间占比须不超过 10%，计入 I/O 等待。拒绝不完整、无进展、倒退的计数以及缺少同核记录的旧基线。原始占比存入本次目录的 `preflight.json`。该检查不能代替机器独占和完整的波动检查。

F07-05 要求测量脚本在目标目录所在文件系统写完临时文件再替换路径。监控端需要重新打开路径读取新快照。中间报告可能只有部分工作负载，发布前仍须核对十项清单。替换报错时保留上一个文件并让任务失败。这项保证不涉及掉电恢复，也不改变 Criterion 原始文件的写入方式。

技术比较可用 `--reference-binary` 指向可信旧版的独立 Criterion 可执行文件，逐项先跑旧版再跑候选。每次测量在 `target/measurements` 的独立目录保存原始文件与逐项报告。对每个样本先用耗时除以迭代数，再计算中位绝对偏差与中位数的比值及最近秩 P95。P95 描述样本均值的分布，不能当作单请求尾延迟。调度数据包括每个子进程的墙钟、CPU 时间及非自愿上下文切换次数。严格比较拒绝旧版缺失分布或采样配置的报告。失败后只写带时间戳的失败报告，禁止自动重试选取最佳成绩。

诊断版对 internal、jit、production、ascent_v081、runtime、optimization、review、extensions 和 segments 九套测试核验实际执行清单，在独立目录保留带时间戳的日志。使用单独的 Rust nightly 和 target 目录，不交付其二进制。设置 `ASCENT_ASAN_LEAKS=0` 只供定位，production 强制启用泄漏检查。ASan 无法给动态生成的每条汇编指令插桩，须搭配原生差分测试和进程异常检查。

## GitHub 版本交付

推送 master、提交以 master 为目标的 PR 和手动 CI 在检查通过后均自动组装 `release-assets`，运行摘要提供下载链接。普通构建无仓库写入权限。推送匹配清单版本的标签前，先执行[发布演练](release-automation.md)并按版本用途复核风险。发布自动化依赖 CI、双架构实包检查、SHA-256 校验和远端标签核验。预发布可供评估。生产部署仍需单独取得以下批准。

## 生产审批

**待办**　[F15](history.md#f15) 的交付范围为功能、正确性、构建、打包及共享主机对照。当前没有专用环境。在专用机器可用后，先对经评审的对照版本执行空闲核预检和稳定采样，审核并留存格式 2 基线、提交、CPU 编号及原始样本。随后设置 `ASCENT_PERF_BASELINE` 和 `ASCENT_PERF_CPU`，执行 `scripts/check.sh production` 并单列结果。保持现有阈值，生产审批前不承诺性能或延迟上限。ARM64 当前只做 QEMU 功能验收。

每个目标需独立通过本机门禁。另需两端结果集合对照、ARM64 原生稳定性复核、长时间混合增删压力、峰值内存与缓存容量观测、超时后重建演练。根据部署服务的实际输入规模另行批准尾延迟和内存阈值，禁止从微基准推断整机 SLA。发生异常退出、未解释的差分、不可重复的预算波动或缺失的泄漏报告时暂停发布。回滚到解释器并从输入事实重建，保留失败现场和最小复现。

## QEMU 复现配置

本次 Linux x86-64 上使用 QEMU 7.2.0 用户态运行器，默认地址布局下曾在测试进程启动时出现 SIGSEGV，最小独立 Rust 程序也能复现。复验使用以下显式设置，虚拟地址预留量与物理内存占用不同。记录模拟器版本、参数、异常退出及完整日志，不自动重试失败测试。

```bash
export ASCENT_ARM64_RUNNER="$(command -v qemu-aarch64-static)"
test -x "$ASCENT_ARM64_RUNNER" || exit 1
QEMU_RESERVED_VA=16G scripts/check-arm64-cross.sh
```

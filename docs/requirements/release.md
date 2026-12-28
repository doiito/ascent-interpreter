# 验收与生产门禁

当前交付为候选版本。发布审批按提交、架构和硬件分别保存证据。任何未跑、异常退出、过滤或遗漏的必测项都阻止相应结论。结果与已知阻断见[跟踪记录](history.md)。

## 环境与可重复性

使用 Linux x86-64 或 AArch64、Rust 与 Cargo 1.98.1、edition 2024、resolver 3、GCC 和 G++ 14.2.0、Python 3.11 及以上。每工作树独立 target，编译并发为 2，持久盘临时目录至少留 20 GiB。原生工具链从 PATH 或 `ASCENT_GCC_BIN` 确定。交叉工具链从 `ASCENT_ARM64_PREFIX` 或 PATH 确定，要求 GCC 与 G++ 14.2.0，目标为 aarch64-linux-musl。

首次准备依赖运行 `cargo fetch --locked`。正式检查使用锁文件及本地缓存。交叉构建另需 Rust 的 `aarch64-unknown-linux-musl` 目标。CI 在 Linux x64 主机上执行原生套件，并用 Rust 自带的 rust-lld 链接 ARM64 musl 功能测试，交由 QEMU 执行。托管主机记录 GCC 14 补丁版本。严格交叉门禁仍核对 GCC 与 G++ 14.2.0。本轮 ARM64 验收以 QEMU 的功能结果为限。

| 命令 | 拒绝条件 |
| --- | --- |
| `scripts/check.sh local` | 需求或版本漂移、超长文件、未登记 unsafe 例外、源码内测试、忽略测试、格式和 Clippy 警告、全量或纯解释器用例数不符 |
| `scripts/check.sh feature F01` | JIT、存储、内部操作或 ABI 回归 |
| `scripts/check.sh feature F02` | CLI、撤销和增量回归 |
| `scripts/check.sh feature F03` | 并发缓存、输出边界、撤销循环和确定性差分失败 |
| `scripts/check.sh feature F04` | 上游版本不符、覆盖矩阵缺行、证据函数在对应模式未运行或未通过 |
| `scripts/check.sh feature F05` | runtime 和 cli 任一模式清单或执行证据缺失，聚合、计划复用和计时回归 |
| `scripts/check.sh feature F06` | 缺少 QEMU、执行器版本不符、严格交叉检查失败，或 ARM64 功能清单不完整 |
| `scripts/check.sh verified` | local 未通过，或默认发布构建、全功能 Release 测试、严格 Rust 文档构建失败 |
| `scripts/check-arm64-cross.sh` | ARM64 musl 编译或 Clippy 失败。指定 `ASCENT_ARM64_RUNNER` 后还要求两个模式的集成测试全过 |
| `scripts/check-asan.sh` | 诊断构建检测到越界、释放后访问、泄漏、进程异常退出或五套测试清单不符 |
| `scripts/check.sh perf` | 缺少新样本、值非法、热 JIT 中位数不低于解释器、提供基线时任一受控项超过预算 |
| `scripts/check.sh production` | 未指定审核基线或本机 verified、含泄漏检查的 ASan、基线对比任一失败 |

F01 至 F03 的专项命令用于定位，不能替代全量清单。实际执行数量来自测试进程摘要。F04、F05 和 F06 还校验具体函数名与测试进程输出。全功能要求原生计时器用例，纯解释器构建保留同套件中的其他测试。仅 F05-03、F05-04、F05-05 尚处于候选阶段，只检查跟踪完整性。

## 性能与资源

格式版本 2 共十项，旧基线必须重新采集。两个图工作负载分别测量解释器、冷 JIT、热 JIT 和参考宏。闭包输入为 100 节点链，三角形为 20 节点有序完全图。每项预热 1 秒，目标测量时间 2 秒，20 个样本，以每次运行纳秒中位数对比。解释、冷启动、热启动均含新引擎和事实插入，输入已解析。热路径预先编译并共享编译器。预热时核对机器码接管层数与输出行数。另用 64 条独立规则测量同一引擎全量重跑和单输入撤销替换后的增量重算。后两项在计时前构建引擎，计时后检查变更和未变更输出。

1. 在独占、固定 CPU 配置的原生机器上，针对已审核版本运行 `scripts/check.sh perf --output target/reference.json`。保存提交、工具链、CPU、频率策略及原始样本。将基线归档到只读位置。
2. 在相同环境运行 `scripts/check.sh perf --baseline "$ASCENT_PERF_BASELINE"`。架构、CPU 标识和报告格式必须匹配。解释、冷 JIT、热 JIT、全量重跑和增量重算的中位数均不得超过基线的 115%。宏结果用于参考。任何一项失败都保留记录，并排查负载和代码变化。
3. 未来生产审批时在两种架构分别执行 `scripts/check.sh production`，使用各自的审核基线。不得用同一候选生成的文件代替已审核版本基线。工作负载的样本数、并发和阈值不因环境波动而降低。
4. 归档检查日志、`target/performance*.json`、Criterion 原始样本、ASan 日志、运行器版本及测试清单。机器负载异常时复核原始结果，不覆盖失败证据。

诊断版对 internal、jit、production、ascent_v081、runtime 五套测试核验实际执行清单，在独立目录保留带时间戳的日志。使用单独的 Rust nightly 和 target 目录，不交付其二进制。设置 `ASCENT_ASAN_LEAKS=0` 只供定位，production 强制启用泄漏检查。ASan 无法给动态生成的每条汇编指令插桩，须搭配原生差分测试和进程异常检查。

## 生产审批

每个目标需独立通过本机门禁。另需两端结果集合对照、ARM64 原生稳定性复核、长时间混合增删压力、峰值内存与缓存容量观测、超时后重建演练。根据部署服务的实际输入规模另行批准尾延迟和内存阈值，禁止从微基准推断整机 SLA。发生异常退出、未解释的差分、不可重复的预算波动或缺失的泄漏报告时暂停发布。回滚到解释器并从输入事实重建，保留失败现场和最小复现。

## QEMU 复现配置

本次 Linux x86-64 上使用 QEMU 7.2.0 用户态运行器，默认地址布局下曾在测试进程启动时出现 SIGSEGV，最小独立 Rust 程序也能复现。复验使用以下显式设置，虚拟地址预留量与物理内存占用不同。记录模拟器版本、参数、异常退出及完整日志，不自动重试失败测试。

```bash
export ASCENT_ARM64_RUNNER="$(command -v qemu-aarch64-static)"
test -x "$ASCENT_ARM64_RUNNER" || exit 1
QEMU_RESERVED_VA=16G scripts/check-arm64-cross.sh
```

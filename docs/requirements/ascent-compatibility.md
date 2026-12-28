# Ascent 兼容性与需求跟踪矩阵

## 对照基线

截至 2026-12-28，可核实的最新发布版是 [Ascent 0.8.1](https://docs.rs/ascent/0.8.1/ascent/)。发布包记录的提交为 [e52c84b4419c56976413de1cbf15d56c8c136a5c](https://github.com/s-arash/ascent/tree/e52c84b4419c56976413de1cbf15d56c8c136a5c)。本次核查覆盖 [项目说明](https://github.com/s-arash/ascent)、[变更日志](https://github.com/s-arash/ascent/blob/master/CHANGELOG.MD)、[聚合实现](https://docs.rs/ascent/0.8.1/src/ascent/aggregators.rs.html)及发布包示例。未从远端 Git 确认实时 master 的提交号，兼容性承诺限定到发布包及下列场景。

0.8.0 新增源码复用、单竖线析取和正向输入为空时跳过规则的优化，双竖线已弃用。0.8.1 增加可选的 `segment-codegen`，按规则和强连通分量拆分宏生成的代码，更新了计时等依赖。前者影响程序的输入和求值，后者主要改变生成 Rust 的编译成本。本项目在运行时解析规则并按层生成机器码，单独衡量首次执行、缓存复用和解释执行。Ascent 仅作为测试和基准参考依赖。

## F04 已覆盖范围

表内证据是可执行测试名称。状态只对本行场景生效。使用 `scripts/check.sh feature F04` 运行两种构建，并由全量门禁核对实际通过的用例。纯解释器构建不执行原生专用测试。

| ID | 能力 | 范围 | 测试证据 | 验收边界 |
| --- | --- | --- | --- | --- |
| F04-01 | 递归、连接、集合去重 | 已验证 | test_macro_parity_diamond | 宏生成的闭包和 JIT 结果按集合对照 |
| F04-02 | 析取 | 已验证 | compare_disjunction | 宏用单竖线，运行时仍兼容双竖线，语法套件覆盖两种写法 |
| F04-03 | 生成器、条件和绑定 | 部分 | test_nested_generators | 有限范围和受支持的表达式，任意 Rust 表达式不在范围内 |
| F04-04 | 格和 Dual | 部分 | test_lattice_dual_shortest_path | 解释器支持数值格和注册的自定义值，Rust trait 需要显式适配 |
| F04-05 | ascent_source 与 include_source | 部分 | included_source_matches_macro | SourceRegistry 注册内存片段，语法树合并，禁止读文件、嵌套及重名，限嵌入 API |
| F04-06 | percentile | 已验证 | grouped_percentile_in_mixed_program | 单列、同类型可排序值、常量参数、可分组，空组无行，解释器执行后下游仍可 JIT |
| F04-07 | 聚合器解析 | 部分 | invalid_aggregate_fails_before_writes | Engine 对未知聚合器报错，不执行外部 Rust 闭包 |
| F04-08 | 基本聚合 | 部分 | mean_avoids_i64_accumulator_overflow | min、max、count、sum、mean 与否定有实现，空集和类型差异见下文 |
| F04-09 | 运行时间限制 | 部分 | run_timeout_resets_for_each_invocation | Engine::set_timeout 和 CLI 提供协作式超时，不承诺抢占或事务回滚 |
| F04-10 | JIT 运行时间限制 | 已验证 | native_iteration_timeout_stops_even_initial_advance | 初始化和常规轮次共享计时器，跨层不重置 |
| F04-11 | 聚合中的重复变量 | 已验证 | repeated_aggregate_columns_require_equality | 同名列要求相等，重复变量转入通用绑定路径 |
| F04-12 | 空关系短路 | 已验证 | empty_positive_input_does_not_hide_negation_or_count | 只检查正向子句，每次重新判断，不跨增量批次缓存空关系 |

百分位采用上游的零起始下标 `floor(n * p / 100)`。输入限制为 `0 <= p < 100`，主动拒绝可能越界的上端点。通过选择算法取秩，每组额外保存线性数量的引用。整数平均数能整除时保留 I64，否则输出 F64。Ascent 的 mean 统一输出 f64。解释器 count 的中间值为 I64，Ascent 返回 usize。解释器空集 sum 不生成结果，Ascent 数值求和返回零。历史程序可能依赖这些行为，保持兼容并用 F05-01 跟踪。

## F05 候选需求与升级条件

候选项均未通过功能验收。门禁检查每行有独立编号、优先级、验收条件与验证方法。启用时须先在需求表和测试清单中登记新条目，加入实际执行证据，保留本次决策记录。

| ID | 优先级 | 候选需求 | 必须通过的正反例 | 未来验收方法 |
| --- | --- | --- | --- | --- |
| F05-01 | P1 | 可选的强类型聚合语义及受控注册 API | 核对空集、类型、溢出及分组，拒绝未知签名，旧模式输出不变 | 上游函数差分与双模式回归 |
| F05-02 | P1 | 按层计时和规则统计，对应 measure_rule_times 和 scc_times_summary | 归属、增量与重置正确，关闭后无额外时钟读取 | 可控时钟测试与独立性能预算 |
| F05-03 | P1 | 评估 ascent_par 和 ascent_run_par 对应的并行求值 | 不同线程数下集合相同，撤销、取消和失败无残留 | 多线程差分、压力测试与内存诊断 |
| F05-04 | P2 | 评估 BYODS 关系存储接口及专用传递闭包索引 | 热插拔前后语义相同，不支持撤销的后端拒绝操作 | 关系契约测试、闭包差分及容量基准 |
| F05-05 | P2 | 评估 segment-codegen 对应的大层拆分与分段缓存 | 大规则集无语义漂移，预算不足时完整回退 | 生成代码体积、冷启动与缓存隔离基准 |
| F05-06 | P2 | 自定义值、模式、方法调用的解释范围 | 注册类型与宏输出一致，未注册方法给出明确错误 | 注册表契约与错误路径测试 |

`ascent!` 与 `ascent_run!` 生成 Rust 类型或表达式，`struct` 泛型、任意 Rust 函数、过程宏及 WASM 绑定属于宿主集成。解析属性不保证其代码生成语义生效。当前共享编译器支持多引擎并发，单次求值仍按层执行。生产环境不应将此库作为隔离不受信程序的沙箱。

升级参考版本时须核实发布说明和包来源，同步 dev-dependency、锁文件、门禁版本和本表。重新运行 F04、全量、交叉、内存与性能检查，记录语义差异并复核发布决策。

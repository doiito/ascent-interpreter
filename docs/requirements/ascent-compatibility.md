# Ascent 兼容性与需求跟踪矩阵

## 对照基线

截至 2026-12-28，可核实的最新发布版是 [Ascent 0.8.1](https://docs.rs/ascent/0.8.1/ascent/)。发布包记录的提交为 [e52c84b4419c56976413de1cbf15d56c8c136a5c](https://github.com/s-arash/ascent/tree/e52c84b4419c56976413de1cbf15d56c8c136a5c)。本次核查覆盖 [项目说明](https://github.com/s-arash/ascent)、[变更日志](https://github.com/s-arash/ascent/blob/master/CHANGELOG.MD)、[聚合实现](https://docs.rs/ascent/0.8.1/src/ascent/aggregators.rs.html)及发布包示例。经 GitHub API 复核，[上游默认分支 7c94e79](https://github.com/s-arash/ascent/compare/e52c84b4419c56976413de1cbf15d56c8c136a5c...7c94e79874b9564b691b3f1d0f2af8b1f1233d5f)比发布包多两次提交，分别调整 Cargo.lock 的忽略规则及未绑定聚合变量的诊断。前者不涉及求值，后者新增 F05-07 单独验收。宏差分固定使用已发布的 0.8.1。

[dynasmrt 5.1.0](https://docs.rs/dynasmrt/5.1.0/dynasmrt/) 的[发布后变更](https://github.com/CensoredUsername/dynasm-rs/compare/d0b78d23f03cbfee442b427b7f7893f9c6917e33...0c53118a75cab855429d8da03e01932e3f5feb75)只修正一处 x64 注释拼写。继续固定发布包、配套宏和锁文件。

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
| F04-07 | 聚合器解析 | 部分 | invalid_aggregate_fails_before_writes | Engine 对未知聚合器报错，只执行宿主显式注册的回调 |
| F04-08 | 基本聚合 | 部分 | mean_avoids_i64_accumulator_overflow | min、max、count、sum、mean 与否定有实现，空集和类型差异见下文 |
| F04-09 | 运行时间限制 | 部分 | run_timeout_resets_for_each_invocation | Engine::set_timeout 和 CLI 提供协作式超时，不承诺抢占或事务回滚 |
| F04-10 | JIT 运行时间限制 | 已验证 | native_iteration_timeout_stops_even_initial_advance | 初始化和常规轮次共享计时器，跨层不重置 |
| F04-11 | 聚合中的重复变量 | 已验证 | repeated_aggregate_columns_require_equality | 同名列要求相等，重复变量转入通用绑定路径 |
| F04-12 | 空关系短路 | 已验证 | empty_positive_input_does_not_hide_negation_or_count | 只检查正向子句，每次重新判断，不跨增量批次缓存空关系 |

百分位采用上游的零起始下标 `floor(n * p / 100)`。输入限制为 `0 <= p < 100`，主动拒绝可能越界的上端点。通过选择算法取秩，每组额外保存线性数量的引用。整数平均数能整除时保留 I64，否则输出 F64。Ascent 的 mean 统一输出 f64。解释器 count 的中间值为 I64，Ascent 返回 usize。解释器空集 sum 不生成结果，Ascent 数值求和返回零。这些差异适用于默认 Legacy 模式。可选模式见 F05-01。

## F05 至 F12 执行证据

详见[第二轮优化决策](runtime-design.md)。F05 专项执行 runtime、optimization、cli、segments、incremental、production 六套测试。F07 对照[第三轮设计](optimization.md)核对新行为和性能门禁。F08 复核增量依赖、递归连接和测量环境。F06-02 需额外核验 QEMU 执行器及两份 ARM64 日志，主机 CLI 测试无法单独证明交叉运行成功。

| ID | 能力 | 范围 | 测试证据 | 验收边界 |
| --- | --- | --- | --- | --- |
| F05-01 | 强类型聚合与显式注册 | 部分 | typed_aggregates_match_reference_and_keep_legacy_behavior | 逐项对照 count、mean 和整数 sum，宿主回调限单输入、零或一项输出 |
| F05-02 | 层与规则统计 | 部分 | profiles_reset_and_record_real_interpreter_work | 对应 measure_rule_times 和 scc_times_summary 的诊断需求，合并 JIT 只计层 |
| F05-03 | 并行等值连接 | 部分 | parallel_join_preserves_order_and_limits | 可分区的规则体使用 1 至 32 个线程，跨层调度另见 F13-02，通用 Rust 并行宏未实现 |
| F05-04 | 专用关系存储 | 部分 | sparse_keys_reverse_columns_and_retractions | 规则内临时二元 i32 邻接索引，暂不开放 BYODS 存储 ABI |
| F05-05 | 大层分段 JIT | 已验证 | large_ring_runs_as_one_segmented_stratum | 2048 条互递归规则按 64 段执行，同一层只计一次接管 |
| F05-05-01 | 按完整规则拆分 | 已验证 | code_size_and_invalid_config_fail_closed | 每个可执行入口不超过 512 KiB |
| F05-05-02 | 统一轮次与差量 | 已验证 | one_round_barrier_controls_limits_and_empty_batches | 完成一轮所有分段后统一推进差量 |
| F05-05-03 | 局部失效 | 已验证 | one_edit_reuses_unchanged_machine_code | 128 条规则单点改常量可命中四段中的三段 |
| F05-05-04 | 双架构执行 | 已验证 | segment_offsets_cover_recursive_inner_scans_and_multiple_heads | x86-64 与 AArch64 共享全局规则、探测和输出偏移 |
| F05-05-05 | 缓存配额与淘汰 | 已验证 | eviction_preserves_hot_entries_and_rejected_batches | 按条目和可执行缓冲容量逐出空闲段 |
| F05-05-06 | 自适应策略 | 已验证 | small_layers_keep_original_entry_and_explicit_rollback | 小层优先单入口，超限后缩段，记住最近成功宽度 |
| F05-05-07 | 分段并行编译 | 已验证 | parallel_compilation_is_bounded_and_shared | 允许 1 至 32 个编译工作线程，按原始段序发布 |
| F05-05-08 | 分段诊断 | 已验证 | segment_profiles_reset_and_checked_runs_bypass_code | 按调用报告命中、生成、淘汰、拒绝、拆分、工作线程和字节 |
| F05-06 | 方法与表达式过滤 | 部分 | unknown_method_is_not_an_aggregate_wildcard | 未注册方法返回错误，启用 method-registry 后支持宿主方法，任意 Rust 模式仍未覆盖 |
| F05-07 | 未绑定聚合输入诊断 | 已验证 | missing_aggregate_column_is_rejected_before_writes | 直接列缺失时提前拒绝，外层绑定也不能代替缺失列，覆盖两种模式 |
| F06-01 | 可复用求值计划 | 已验证 | plan_reuse_invalidates_on_program_change | 程序变更使缓存失效，增量和全量独立记录 |
| F06-02 | ARM64 模拟执行 | 已验证 | profile_is_opt_in_and_preserves_stdout | 在 QEMU 内运行 CLI 子进程及全清单，功能范围不含原生性能 |
| F06-03 | 共享编译器与关系生命周期 | 已验证 | repeated_mixed_aggregate_lifetimes | 64 轮独立数据、聚合回退、下游 JIT 命中及 x64 泄漏诊断 |
| F07-01 | 单入口 JIT | 已验证 | one_buffer_per_executed_stratum | 逐次核对缓冲区数、机器码执行层数、结果和缓存命中 |
| F07-02 | 按需索引 | 已验证 | projection_then_inner_probe_survives_retraction | 投影升为连接输入时建立必要索引，重建后输出正确 |
| F07-03 | 性能波动门禁 | 已验证 | test_unstable_distribution | Python 门禁自测验证稳定、同核争用和拒绝路径，实际测量需单独执行 |
| F07-04 | 差量范围 | 已验证 | recursive_join_and_repeated_input_deltas_match_generic | 同一关系多次作为输入时逐个处理差量位置，整层写集覆盖互递归 |
| F07-05 | 性能报告写入 | 已验证 | test_atomic_performance_reports | 打开中的旧报告、成功切换、模拟替换失败和临时文件清理 |
| F08-01 | 增量依赖索引 | 已验证 | sparse_schedule_reuses_dependencies_and_revisits_shared_writers | 首次增量建立，后续复用，覆盖多写入者与程序更新 |
| F08-02 | 递归只读输入 | 已验证 | recursive_static_side_reuse_is_scoped_to_one_layer | 逐轮计数，两种方向与通用解释器对照，独立核验机器码优先 |
| F08-03 | 按需最近列索引 | 已验证 | capacity_fallback_restores_recent_column_before_generic_probe | 超出候选上限后核对回退次数与结果，另测清空后查询 |
| F08-04 | 物理核预检 | 已验证 | test_physical_cores_include_busy_siblings | 仅报告当前窗口可用性，不能替代发布复核 |
| F08-05 | 多写入者增量 | 已验证 | additions_from_sibling_writers_reach_all_consumers | 同批追加、重复输出、两个下游逐项比较 |
| F08-06 | 独立更新分支 | 已验证 | rebuilding_one_branch_preserves_unreported_input_in_another | 重算与延迟追加分两次执行，核对实际 JIT 命中 |
| F09-01 | 版本身份 | 已验证 | test_tag_and_lock_must_match | 合法版本、预发布与错误引用 |
| F09-02 | 双架构交付 | 已验证 | test_complete_archives_and_checksums | 另需 F09 实包运行及 SHA256SUMS 校验 |
| F09-03 | 创建版本 | 部分 | test_tag_creates_verified_prerelease | 模拟 GitHub CLI，正式写入只在实际发版时验收 |
| F09-04 | 重入及补传 | 部分 | test_existing_release_only_fills_missing_assets | 模拟重复事件、部分上传、冲突及不可修改的版本 |
| F09-05 | 日常 CI 自动打包 | 已验证 | test_ci_builds_both_archives_without_a_release_event | 两个构建、三个前置任务、统一组装及摘要链接 |
| F09-06 | 构建与公开发布隔离 | 已验证 | test_non_tag_builds_cannot_publish | 分支、拉取请求、手动和错误标签均在远端调用前拒绝 |
| F10-01 | 倾斜连接 | 已验证 | hot_key_uses_the_whole_join_budget | 131072 个匹配只涉及前 1024 行，四线程无回退 |
| F10-02 | 统一候选限额 | 已验证 | filtered_join_shares_the_exact_candidate_limit | 三线程非整除边界及超限回退 |
| F10-03 | 行内切分 | 已验证 | several_workers_can_split_one_neighbor_list_in_order | 一个键 16385 个邻居，三个分界均落在该行内部 |
| F10-04 | 只读整数视图 | 已验证 | packed_views_preserve_signed_membership_and_retractions | 区分全量与最近行，含负值与成员表更新 |
| F10-05 | 执行分派 | 已验证 | parallel_fallback_after_jit_declines_matches_native_output | 原生层数、实际并行及匹配行逐项核对 |
| F11-01 | 独立测试工程 | 已验证 | test_fuzz_lock_tracks_interpreter | 另以锁定的离线 Cargo 检查两个测试入口 |
| F12-01 | 体宏诊断 | 已验证 | body_macros_fail_lowering_including_nested_disjunctions | 语法树保留宏，运行时拒绝展开 |
| F12-02 | 头宏诊断 | 已验证 | head_macros_reject_the_entire_rule_and_included_sources | 包含引用源码和混合头 |
| F12-03 | 输入列契约 | 已验证 | invalid_columns_never_reach_storage | Engine 写入与解释器规则头，独立 Relation 是无模式低层接口 |
| F12-04 | unsafe 依据 | 已验证 | test_documented_unsafe_policy | 另需两个目标的 Clippy，注释不能替代人工审计 |
| F12-05 | 模块拆分 | 已验证 | test_source_size_boundary | 另以全量测试和实际 JIT 接管检查代码移动 |
| F12-06 | 双许可归档 | 已验证 | test_archives_ship_both_license_texts | 核对两包中的原文 |
| F12-07 | 当前验收数量 | 已验证 | test_readme_counts_follow_inventory | 各配置输出由 check_output 另行核对 |
| F12-08 | 显式溢出检查 | 已验证 | checked_arithmetic_fails_in_compiled_and_nested_expressions | 默认保留回绕，检查模式走解释器 |
| F12-09 | 引擎总量 | 已验证 | row_limit_is_global_and_releases_retractions | 逻辑数据预算，不含索引及进程其他内存 |
| F13-01 | WASI 命令模块 | 部分 | test_wasi_gate_checks_status_and_both_streams | F13 还在 Node 实际执行 WASI，浏览器绑定未实现 |
| F13-02 | 跨层并行 | 部分 | parallel_strata_preserve_order_and_share_read_only_inputs | 仅全量、相邻独立、非递归且恰含两个正向输入的紧凑连接层 |
| F13-03 | 程序内宏展开 | 部分 | nested_macro_heads_and_bodies_reach_native_execution | 显式参数，限额展开，禁止隐式捕获与过程宏 |
| F13-04 | 大层基准与缓存隔离 | 已验证 | large_recursive_layer_isolates_changes_and_rejects_zero_capacity | 单入口冷编译、热复用、同层变更、整层回退及代码字节 |
| F14-01 | 全量列按需索引 | 已验证 | scan_only_columns_build_on_first_lookup | 格值列保留更新顺序，延迟物化不重复写入 |
| F14-02 | 线性递归差量索引 | 已验证 | linear_inner_probes_rejoin_the_full_index | 仅右侧唯一递归探测延后更新全量索引 |
| F14-03 | 紧凑元组去重 | 已验证 | collisions_and_growth_preserve_unique_rows | 冲突、增长、重复与清空 |
| F14-04 | 递归自连接 | 已验证 | self_join_variants_keep_complete_indices | 外层差量游标独占寄存器，内层全量及时更新 |
| F14-05 | 宽行递归写入 | 已验证 | recursive_wide_rows_survive_packed_growth | 三列递归写入扩容后按行核对 |
| F14-06 | 冷编译递归输入分类 | 已验证 | mutually_recursive_heads_drive_each_other | 两端共用整层写集，变体覆盖相互依赖的生产者 |
| F15-01 | 独立层批内只读共享 | 已验证 | layer_indices_are_shared_by_relation_and_key_only | 同表同列共用索引，层间保留原有读写屏障 |
| F15-02 | 连接前过滤 | 已验证 | signed_filter_bounds_preserve_order_and_split_rows | 按有符号值域保守排除，保留逐项检查和输出顺序 |
| F15-03 | 原生只读投影 | 已验证 | read_only_inputs_have_no_native_delta_projection | x86-64 只读输入无近期副本，两个后端对照冷热三角形 |
| F15-04 | 保留键检查复用 | 已验证 | repeated_probe_validation_distinguishes_columns_and_new_rows | x86-64 仅在本次校验借用期间复用，ARM64 检查原生结果 |

## 扩展范围和升级条件

F05-05 为本项目双架构 JIT 的扩展。上表核验功能和实际接管，性能证据单列在[验收历史](history.md#f05-05)。F05-01 至 04 和 06 保持表内限定范围。分段并行编译不改变 F13-02 的求值调度。

`ascent!` 与 `ascent_run!` 生成 Rust 类型或表达式，`struct` 泛型、任意 Rust 函数、过程宏及 WASM 绑定属于宿主集成。解析属性不保证其代码生成语义生效。当前共享编译器支持多引擎并发，全量调用可显式并行处理相邻的独立连接层，层内也可分区，两者不嵌套。生产环境不应将此库作为隔离不受信程序的沙箱。

升级参考版本时须核实发布说明和包来源，同步 dev-dependency、锁文件、门禁版本和本表。重新运行 F04、全量、交叉、内存与性能检查，记录语义差异并复核发布决策。

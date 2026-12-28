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

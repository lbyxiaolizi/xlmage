# xlmage 文档中心

本目录提供面向部署者、API/CLI 接入方、安全运维人员与开发者的完整参考文档，均与当前 `v0.1.0` 代码实现保持一致。

## 按角色阅读路径

- **首次自托管与上线部署**：[部署与运维指南](deployment.md) → [配置参考](configuration.md) → [安全模型与加固](security.md)
- **接口对接与脚本自动化**：[API、网关与 CLI 参考](api.md) → [配置参考（角色组策略）](configuration.md#运行时动态策略数据库)
- **安全评审与故障排查**：[安全模型与加固](security.md) → [部署与运维指南（故障排查）](deployment.md#常见故障排查)
- **源码构建与二次开发**：[开发与架构指南](development.md) → [基准测试记录](benchmarks.md)

## 文档索引

| 文档 | 内容摘要 |
| :--- | :--- |
| [configuration.md](configuration.md) | `xlmage.toml` 全量字段、环境变量覆盖规则、启动校验约束、删除宽限期、兼容层与指标配置、数据库运行时策略与系统设置 |
| [deployment.md](deployment.md) | 裸机单二进制与 `systemd`、Docker Compose（SQLite / PostgreSQL）、已实测极简镜像与多架构发布、Prometheus 抓取、反向代理与直传 CORS/CSP 说明、首次初始化、多实例对象存储、健康探针、备份恢复与故障排查 |
| [api.md](api.md) | 鉴权方式与权限 Scope、响应信封与 RFC 9457 错误码表、全部 HTTP 路由（公开/SSR/网关/上传/秒传/URL 抓取/预签名直传/回收站恢复/统计/密码修改/管理）、兼容层（Lsky Pro v1 & SM.MS v2）、独立 `/metrics` 与 `xlmage` CLI 参考 |
| [security.md](security.md) | 默认安全基线、加密/令牌/会话轮换模型、SSRF 双开关防线、预签名直传校验、上传/SVG/媒体处理防线、隔离 `/metrics` 与兼容层约束、删除宽限期恢复保护、隐私防枚举与 HTTP 边界 |
| [development.md](development.md) | Workspace 与 crate 边界、`api/admin/`、`compat/`、`metrics.rs`、`gateway/` 与 `upload/` 模块结构、双数据库迁移、缓存与 Worker 设计、源码构建、测试矩阵、CI/发布工作流与压测复现 |
| [benchmarks.md](benchmarks.md) | 可复现基准测试说明、不同 Release 编译配置对比与实测数据 |

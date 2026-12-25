# xlmage 文档中心

本目录提供面向部署者、API/CLI 接入方、安全运维人员与开发者的完整参考文档，均与当前 `v0.1.0` 代码实现保持一致。

## 按角色阅读路径

- **首次自托管与上线部署**：[部署与运维指南](deployment.md) → [配置参考](configuration.md) → [安全模型与加固](security.md)
- **接口对接与脚本自动化**：[API、网关与 CLI 参考](api.md) → [配置参考（角色组策略）](configuration.md#运行时动态策略数据库)
- **安全评审与故障排查**：[安全模型与加固](security.md) → [部署与运维指南（故障排查）](deployment.md#常见故障排查)
- **源码构建与二次开发**：[开发与架构指南](development.md) → [基准测试记录](benchmarks.md) → [原始系统设计文档](design.md)

## 文档索引

| 文档 | 内容摘要 |
| :--- | :--- |
| [configuration.md](configuration.md) | `xlmage.toml` 全量字段、环境变量覆盖规则、启动校验约束、预留未生效项说明、数据库运行时策略与系统设置 |
| [deployment.md](deployment.md) | 裸机单二进制与 `systemd`、Docker Compose（SQLite / PostgreSQL）、Nginx / Caddy 反向代理、首次初始化、多实例对象存储配置与热重载、健康探针、备份恢复、升级迁移与故障排查 |
| [api.md](api.md) | 鉴权方式与权限 Scope、响应信封与 RFC 9457 错误码表、全部 HTTP 路由（公开/SSR/网关/上传/秒传/管理）、`xlmage` CLI 子命令与参数参考 |
| [security.md](security.md) | 默认安全基线、加密与令牌模型、上传/SVG/媒体处理防线、隐私防枚举与秒传跨租户隔离、HTTP/代理/CSRF/限流机制 |
| [development.md](development.md) | Workspace 与 crate 边界、`gateway/` 与 `upload/` 模块结构、双数据库迁移、缓存与 Worker 设计、源码构建、测试矩阵、CI 与压测复现 |
| [benchmarks.md](benchmarks.md) | 可复现基准测试说明、不同 Release 编译配置对比与实测数据 |
| [design.md](design.md) | 项目立项阶段的系统设计文档（保留作为架构背景参考；最新接口、配置与行为请以上述专项文档和源码为准） |

# Sphinx Bot 开发约束

## Cloudflare 免费额度

本项目按 Cloudflare Workers Free 运行。改动必须考虑同一账户下其他应用共享的额度，给入群验证、超时处理和清理重试留出余量。不要默认启用付费计划或依赖付费功能。

以下数值于 2026-12-29 核对。涉及用量的改动请重新查看官方文档。每日额度按 UTC 00:00 重置。

| 资源 | 免费上限 | 官方文档 |
| --- | --- | --- |
| Workers | 每天 100,000 次请求，HTTP 请求 CPU 时间 10 ms，每次请求 50 个子请求 | [Workers Limits](https://developers.cloudflare.com/workers/platform/limits/) |
| SQLite Durable Objects | 每天 100,000 次请求、13,000 GB-s、500 万行读取、10 万行写入 | [Durable Objects Pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/) |
| Workers AI | 每天 10,000 Neurons，消耗随模型及输入输出 token 数变化 | [Workers AI Pricing](https://developers.cloudflare.com/workers-ai/platform/pricing/) |

- 修改消息处理链路时，估算普通消息、可疑消息和突发流量的请求、存储、CPU 和 AI 增量。DO 请求包含闹钟和重试。存储行额度耗尽可能导致其他 DO 也无法启动。
- 优先复用已有的每群每用户 DO 请求。限制历史长度，合并高频写入，避免逐条保存原文、全量扫描和定时轮询。
- 额外行为复核必须有单用户限流、全 Bot 每日预算和关闭开关。预算不可用或耗尽时跳过额外复核，保留原有入群验证和新成员检测。调用次数预算不能代替账户 Neurons 统计。
- 调整模型、提示词长度、输出上限或预算时重新估算 Neurons。用本地模拟验证限流、去重、预算耗尽和恢复，避免用生产 API 跑批量测试。

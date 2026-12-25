---
name: uni-api-ops
description: Use when 配置或运维 NAS 上的 uni-api AI 网关（/vol1/1000/app/uni-api，自维护 Rust fork，端口 9211）：新增/修改 api.yaml 渠道、选择 engine、同一渠道不同模型走不同端点（model_upstream_protocols）、调用方密钥与调度、自定义请求头、热重载验证，或排查 404 No matching model、上游 401/403、配置不生效等问题。本系统是 fork，勿按上游 yym68686/uni-api 行为推断。
---

# uni-api 网关运维

自维护 Rust fork，仓库 `/vol1/1000/app/uni-api`，本地镜像 `uni-api:source-local`，单容器 compose 部署，宿主机端口 **9211**（容器 8000）。`api.yaml` 单文件挂载。容器出站走代理（`.env` 配置 HTTP(S)_PROXY 指向内网代理，NO_PROXY 内网直连）。

深入参考（仓库内）：`README_CN.md`（完整配置项）、`src/config/model_protocol.rs`（混合协议）、`src/providers/request.rs`（各引擎认证头）。

## 事实速查

| 事项 | 结论 |
|---|---|
| 配置改动 | 原地编辑 `api.yaml`；2s 文件轮询 + 1s 加载，约 3s 生效；校验失败保留旧快照继续服务，需看日志确认 |
| 代码改动 | `docker compose build && docker compose up -d` 重建重启（短暂中断）；仅改引擎/加功能时需要 |
| 健康检查 | `curl http://127.0.0.1:9211/healthz`（存活+版本）；`/readyz`（配置就绪） |
| 调用方鉴权 | `Authorization: Bearer <api_keys[].api>`；平台接口需首个密钥或 `role: admin` |
| 文件安全 | 配置原子写 + 4 份轮换备份；`api.yaml` 含真实上游 key，禁止提交/外传/回显 |
| 挂载坑 | 单文件挂载下，编辑器"重命名替换"会让容器读不到新内容，必须原地写 |

## api.yaml 顶层结构

```yaml
providers:            # 上游渠道
  - provider: 名字    # 渠道名，全局唯一，重名→409
    base_url: https://.../v1
    api: key          # 或 [k1, k2]；1–128 把，无首尾空白、不重复
    engine: gpt       # 可省略（按 base_url 推断）
    tools: true
    model:            # 对外别名: 真实上游模型ID；纯字符串=别名与上游同名
      - 别名: 上游ID
    model_upstream_protocols: {上游ID: 协议}
    preferences: {...}
api_keys:             # 调用方密钥
  - api: sk-...
    model: [模型或 provider/*]   # 该 key 可用路由；缺省 all
    role: admin       # 缺省取 token 前 8 字符
    preferences: {...}
preferences: {...}    # 全局
```

## engine → 端点与认证

| engine | 上游端点 | 认证 | 备注 |
|---|---|---|---|
| gpt（省略默认） | /v1/chat/completions | Bearer | |
| claude | /v1/messages | **x-api-key** + anthropic-version | 不吃 Bearer 的 messages 端点用它 |
| codex | /v1/responses | Bearer | 自动 store:false 并删 response_format/temperature/top_p；api 支持 `account_id,refresh_token` 复合格式 |
| gemini | /v1beta | x-api-key | |
| copilot | GitHub Copilot | ghu_* token | |
| openrouter | OR 原生 | Bearer | 自动加 http-referer/x-title |
| typesafe | /v1/systemone | Bearer | |

另有 aws/vertex/azure/cohere/doubao-translation 等引擎，见 README_CN。省略 engine 按推断：`/v1/messages`→claude、`/v1beta`→gemini、`/v1/responses`→codex、其余→gpt。`/v1/model-channels` 的 `engine_mode` 标记 auto/explicit。

## 同渠道混合端点：model_upstream_protocols

同一 base_url、不同模型走不同端点（典型：opencode.ai 的 chat 与 messages 模型合一渠道）：

```yaml
- base_url: https://opencode.ai/zen/go/v1
  provider: OpenCode
  api: oc_sk_xxx
  model:
  - deepseek-v4.1-flash: oc/deepseek-v4.1-flash
  - grok-x: oc/grok-x
  model_upstream_protocols:
    oc/grok-x: messages        # 仅该模型改走 /v1/messages，引擎切 claude（x-api-key）
  preferences:
    headers:                    # 静态自定义请求头兜底
      x-opencode-session: <UUID>   # 生成：cat /proc/sys/kernel/random/uuid
      User-Agent: uni-api-web/0.3.0
    passthrough_request_headers: [x-opencode-session, User-Agent]
```

规则：
- key 是**真实上游模型 ID**（model 列表的"值"侧），不是对外别名；同一上游模型的别名共享协议；未列出模型继承渠道默认
- 协议值：responses / chat / messages / gemini
- 仅标准 API-key 渠道可用：engine 须是 gpt/claude/codex/gemini/openrouter（copilot、aws、azure 等不可切换）
- URL 只替换已知后缀（/v1、/v1/chat/completions、/v1/responses、/v1/messages、/v1beta），域名与部署前缀不动
- headers + passthrough_request_headers 组合：客户端请求带了该头 → 透传客户端值（会话隔离）；没带 → 用 headers 静态值兜底（保证连通）
- 验证：`/v1/model-channels` 目录里该模型返回 `upstream_protocol`

## 常用 preferences

- 渠道级：`headers`、`passthrough_request_headers`、`proxy`、`post_body_parameter_overrides`（按模型强制改写请求体，如关 thinking）、`api_key_schedule_algorithm`（渠道内多 key 轮换：fixed_priority/round_robin/weighted_round_robin/lottery/random）、`cooldown_period`、`model_timeout`
- 调用方级：`SCHEDULING_ALGORITHM`、`AUTO_RETRY`（true/false/整数 N）、`rate_limit`（单值 `50/min`，可逗号叠加 `15/min,10/day`；按模型 `rate_limit: {模型名: 10/min, default: 4/min}`）、`credits`、`ENABLE_MODERATION`
- 全局：`model_timeout`、`cooldown_period`、`rate_limit`、`keepalive_interval`、`error_triggers`、`proxy`、`model_price`（输入,输出 美元/M tokens）

## 调用方模型路由语法

- `模型名`：所有渠道的该模型；`provider名/*`：仅该渠道全部模型；`provider名/模型`：仅该渠道该模型
- `<provider名/模型>`（尖括号）：整串当字面量模型名，不拆 provider
- `模型: N` 结尾加权重（正整数）
- 渠道优先级 = api_keys[].model 列表顺序，失败后依次回退

## 操作规程

1. 改配置 → 原地写 `api.yaml` → 等 ~3s → 验证：`/healthz` → admin key 查 `/v1/model-channels`（engine_mode/upstream_protocol）→ `/v1/models` → 发一条真实请求
2. 结构约束：对外模型名全局唯一；同一模型每渠道仅一条路由；渠道重名 409、不存在 404、engine/调度算法必须在 schema 值域内
3. 密钥约束：渠道 api 1–128 把、无首尾空白、不重复；最后一个可用调用方密钥只读不可删
4. 普通调用方密钥只能推理和查 `/v1/models`；读自身元数据/用量/余额需首 key 或 admin（/v1/api_keys_states、/v1/token_usage、/v1/channel-balances）
5. 代码级修改：`cargo test` 通过后重建镜像重启；配置热重载不覆盖代码变更

## 排错

| 症状 | 原因与处置 |
|---|---|
| 404 No matching model（网关自身选路失败，非上游返回） | ① ENABLE_MODERATION=true 但渠道没提供 omni-moderation-latest（关掉即好）② 调用方 model 列表没放行 ③ 渠道 model 别名/上游ID 写错。核对顺序：`docker logs uni-api` 看配置校验 → `/v1/model-channels` 查注册与 upstream_protocol → 核对调用方 model 放行 |
| 上游 401（messages 端点） | 该模型被 Bearer 调用；加 `model_upstream_protocols: <上游ID>: messages` 切到 claude 引擎（x-api-key） |
| 改配置不生效 | 热重载最多 ~3s 延迟；校验失败保留旧快照（`docker logs uni-api` 有错误）；单文件挂载被原子替换（确认原地写） |
| 想只测某渠道 | 首个/管理员密钥发 `X-Uni-API-Provider: <provider>`，网关只试该渠道一次 |
| 管理响应里 key 是掩码 | 安全设计，非故障 |

## fork 特有（上游没有）

- `preferences.model_capabilities`：按模型配置/查询能力（context_window、max_output_tokens、supports_vision 等）
- `FACTS_INGEST_URL/TOKEN`（.env）：请求事实导出到 yosebench（内网），导出内容不含密钥与正文
- 代码在 `/vol1/1000/app/uni-api`（git fork），改代码后需重建 `uni-api:source-local` 镜像

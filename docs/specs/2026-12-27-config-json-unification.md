# 统一配置 `~/.trace32-agent/config.json` 规格

日期：2026-12-27
状态：已批准（用户选择「完整对齐」）

## 目标

把模型/凭据/MCP 配置统一收进用户级 `~/.trace32-agent/config.json`（opencode 风格 JSON），
后端读写同一份文件；环境变量与既有 `mcpServers.json` 保持兼容。

## 文件位置与容错

- 路径：`<home>/.trace32-agent/config.json`（`<home>` 优先 `HOME`，否则 cwd）。
- 读取：容忍 UTF-8 BOM；文件缺失、损坏、顶层非对象 → 空对象，绝不崩溃。
- 写入：创建父目录；写 `config.json.tmp` 后原子 rename 覆盖；UTF-8 原样输出（不转义中文），2 空格缩进
  （`serde_json::to_string_pretty`）。未知键（`$schema` 等）原样保留。

## Schema（读）

```json
{
  "$schema": "https://opencode.ai/config.json",
  "model": "sglang/DeepSeek-V4-Flash-0731",
  "providerName": "可选：虚拟 provider 显示名",
  "provider": {
    "<provider_id>": {
      "name": "显示名（缺省回落 id）",
      "options": { "baseURL": "http://.../v1", "apiKey": "none" },
      "models": {
        "<model_id>": {
          "name": "模型显示名（缺省回落 model_id）",
          "temperature": 0.6,
          "topP": 0.95,
          "topK": null,
          "reasoning": true,
          "reasoningEffort": "medium"
        }
      }
    }
  },
  "mcp": {
    "<server>": { "type": "local", "command": ["program", "arg"], "environment": {}, "disabled": false }
    // 或 { "type": "remote", "url": "http://...", "headers": {} }
  }
}
```

模型解析规则（`model_settings_from_config`）：

- `model` 为 `"provider/model"` 时选中该 provider，保存裸模型 id；`#variant` 尾缀剥掉；空前缀归一为未指定。
  裸模型名且 `provider` 恰好一个段时，自动选中该段。
- 只采用**选中 provider** 的 `options.baseURL` / `options.apiKey`（非空字符串）。
- `providerName` 解析优先级：顶层非空 `providerName` > 选中段非空 `name` > 选中 provider id。
- 模型显示名：选中 provider 的 models 条目非空 `name`；否则回落到模型 id（未配置模型时
  `未配置模型`）。
- 未选中的 provider 段不参与当前模型配置。

## 写入 API（TUI 流程落盘）

- `save_provider_api_key(pid, key, base_url?)`：合并 `provider.<pid>.options.apiKey`（及可选 `baseURL`）；
  段不存在则创建；缺 `name` 时补 `name=pid`；保留其他键。
- `save_provider_models(pid, {mid: entry})`：仅当 `provider.<pid>` 已存在且为对象时合并；按模型键做
  **键级合并**（新键覆盖同名旧键，旧条目其余键保留）；新条目补模型级默认五键
  `temperature=0.6, topP=0.95, topK=null, reasoning=true, reasoningEffort="medium"`（已有键不动）。
- `remove_provider_api_key(pid)`：只删 `options.apiKey`；无该键返回 false 且不写文件。
- `set_default_model(pid, mid)`：写顶层 `model = "<pid>/<mid>"`。
- `ensure_model_level_defaults()`：启动时为既有 `provider.*.models.*` 对象条目补齐上述五键；有变更才写，
  幂等；坏结构跳过。

## 优先级

模型相关配置（高 → 低）：

1. 真实环境变量（`TRACE32_MODEL` / `TRACE32_MODEL_PROVIDER` / `TRACE32_OPENAI_BASE_URL` /
   `TRACE32_OPENAI_API_KEY` / `TRACE32_PROVIDER_NAME` / `TRACE32_MODEL_NAME`）
2. `TRACE32_ENV_FILE` 指向的文件
3. `<cwd>/.env`
4. `~/.trace32-agent/config.json` 的模型/provider 段（含既有扁平键 `model` / `model_provider` /
   `openai_base_url` / `openai_api_key` 回落）
5. `~/.trace32-agent/.env`

其他设置沿用既有链：真实环境变量 > `TRACE32_ENV_FILE` > `./.env` > config.json 扁平键 > `~/.trace32-agent/.env` + 默认值。

后端运行期间 `/connect`、Add model、自动发现、会话选模型写盘后立即重新加载设置（`Core::reload_settings`），
使 `/config`、`/config/providers`、`/agent`、`/provider` 立即反映新配置。

## REST 契约（与 agent-tui 对齐）

- `GET /config/providers`：`providers = [虚拟 t32 provider, ...config.json 里真实 provider]`。
  - 虚拟 provider id=`t32`，name 取 provider 显示名（未配模型为空串，缺省 `sudo`）；模型固定 `trace32`，
    name 取模型显示名，若默认模型指向真实可用 provider/model，附加 `realModel: {providerID, modelID}`。
    虚拟 provider name 与任一真实 provider 的 name/id（忽略大小写）撞名时，改为 `TRACE32`。
  - 真实 provider 仅列有非空 `options.baseURL` 且 `models` 非空的对象；形状
    `{id, name, source:"config", env:[], options:{}, models:{mid: v1 Model}}`；模型 `api.url` 为空字符串，
    `api.npm="@ai-sdk/openai-compatible"`，`family=pid`。
  - `default`：已配真实默认且该 provider/model 存在 → `{pid: mid}`；否则 `{t32: "trace32"}`。
- `GET /provider`：`all` 列为有非空 `options.baseURL` 的真实段（即使无 models）`{id, name}`；`connected`
  为这些 id 列表；`default` 同上。
- `GET /model`、`GET /model/default`：`envelope` 包虚拟 v2 模型（id/providerID `trace32`/`t32`，name 为模型显示名）。
- `GET /agent`：`model` 为默认模型对（真实默认可用则为真实 `{providerID, modelID}`，否则虚拟）。
- `GET /config`：`model` 为默认模型引用（真实 `"pid/mid"`，否则 `"t32/trace32"`）。
- `GET /provider/auth` → `200 {}`。
- `PUT /auth/{pid}`：校验 pid（`^[a-z0-9][a-z0-9_-]*$`，`t32` 保留），body `{type:"api",key,metadata?:{baseURL}}`。
  落盘 key/baseURL；若段有 baseURL 且无 models，调用 `{baseURL}/models`（4s 超时，`apiKey` 非空且非
  `"none"` 时带 `Authorization: Bearer`），应答前最多等待 1.5s；成功后落盘发现的模型并设首个为默认
  （仅当未配置默认模型）。超时后后台任务继续落盘。若已带 models 则把首个模型设为默认（未配置时）。
  返回 `200 true`；错误信息与校验：`virtual provider t32 takes no api key` / `invalid provider id: '<pid>'` /
  `expected {type: 'api', key: <non-empty str>}`。
- `DELETE /auth/{pid}`：移除 apiKey，返回 bool；`t32` 或非法 id → 400 `invalid provider id: '<pid>'`。
- `PUT /provider/{pid}/models/{mid}`：段必须存在（404 `provider '<pid>' not found (connect it and set baseURL first)`)
  且有 baseURL（400 `provider '<pid>' has no baseURL (set it in /connect custom flow)`）；mid 非空白且长度 ≤200；
  `name` 可选（省略/`null` 合法，非空字符串去空白，否则 400 `name must be a non-empty string or omitted`）。
  合并保存模型并设默认（未配置时）；返回 `200 {"providerID":pid,"modelID":mid,"name":display|null}`。
- `POST /session/{sid}/model`：归一 model（非 dict/缺键回落虚拟默认），若为真实 provider 且未配置默认则
  写默认模型；更新已有会话 `model` 并发布 `session.updated`；返回会话或 `{id, model}`。
- `POST /session/{sid}/{prompt,message}`：body.model 归一后：若真实 provider 且未配置默认则写默认模型；
  更新/创建会话 `model` 并发布 `session.updated`；随后用最新设置判断未配置模型（保留既有引导响应形状）。
- `POST /session`：未显式 model 时默认模型取默认模型对（真实优先，否则虚拟）。

## 模型切换（每个回合）

运行 turn 时按会话 `model` 选择 LLM 配置：

- `providerID` 非空且非 `t32`：从 config.json `provider.<pid>.options` 读 `baseURL`（必须非空）与 `apiKey`
  （缺省 `"none"`），以 `modelID` 构建 OpenAI-compatible 客户端；段缺失/缺 baseURL → stderr 日志并保持当前默认。
- 其他（虚拟/缺省）：使用全局设置（env/config.json 解析出的 model/baseURL/apiKey）。
- 运行时缓存按会话 + 有效模型键（model/baseURL/apiKey）校验；键变化时关闭旧 toolset 并重建 runtime。

## MCP 配置加载与回退链

解析 `T32_SERVERS` 指向文件（默认 `<cwd>/mcpServers.json`）：

1. 路径存在：直接解析（UTF-8 BOM 容忍；顶层对象；支持 `{"mcpServers": {...}}` 包装；条目严格校验）。
2. 路径不存在且文件名是默认 `mcpServers.json`：
   a. 若 `~/.trace32-agent/config.json` 含 `mcp` 对象，转换为 server 列表（可能为空，空也停止回退）；
   b. 否则若 `~/.trace32-agent/mcpServers.json` 存在，解析它；
   c. 否则按原路径报错（错误含原路径）。
3. 路径不存在且文件名非默认：直接按原路径报错（不回退）。

`config.json` `mcp` 转换规则：忽略非对象条目；`disabled: true` 或 `enabled: false` 跳过；
`type:"local"` 且 `command` 为非空全字符串数组 → stdio（command[0] + args，`environment` 对象中字符串键值进
`env`）；`type:"remote"` 且 `url` 非空字符串 → streamable_http（`headers` 仅保留字符串值）；未知/无效条目跳过。

stdio server 若配置 `environment`（或配置转换的 `env`），spawn 子进程时作为环境变量合并（用户显式值）；
连接默认注入 `T32_HOST` / `T32_PORT` / `T32SYS` / `T32_SYS`（可选 `T32_HINTS`）作为缺省（不覆盖显式 env）。

## 示例与文档

- 提供 `config.example.json`（含 model/provider/mcp 示例，注释用字段说明不放进 JSON）。
- 更新 `README.md` 与 `CLAUDE.md` 配置章节，说明统一 config.json、写入流程与 MCP 回退链。

## 验收

- `cargo test` 全绿（新增 config_json 读写/解析/MCP 转换、config 优先级、provider/auth/models/发现、session 模型切换、MCP 回退链单测/集成测试）。
- `cargo clippy --all-targets -- -D warnings`、`cargo fmt --check` 通过。
- 现有直连协议/e2e 测试不回归。

# Responses 与系统凭证验证

> 本文记录早期单请求适配器的协议与测试。当前桌面助手由[内置 Codex 直接调用 Responses](内置Codex助手.md)，下文的非流式请求和超时参数仅适用于早期适配器。供应商和凭证配置见[桌面运行说明](桌面运行说明.md)。

## 用户操作和数据范围

为助手设置完整的 HTTPS 端点（例如 `https://api.openai.com/v1/responses`）、模型和新 API Key。应用按完整地址发送 POST，不自动附加路径。URL 不能包含用户信息、`@`、查询参数、片段、反斜线或空白。请只填信任的服务，服务会收到请求内容和用于认证的 Key。开启管理授权会允许本服务下的助手在同一水系内创建、删除和委派。子任务的结果会交回上级，助手自己的记忆仅由执行者检索。

密钥只保存到 macOS 系统钥匙串。每个服务版本使用新的随机 UUID 引用，条目同时保存规范化地址和模型。读取和发送前分别检查，避免修改 SQLite 元数据后沿用旧凭证。用户明确共用版本时，其他助手更新设置不改变共用者所绑定的版本。桌面宿主负责切换、失败回滚和回收不再绑定的旧引用。配置状态表示已保存引用，锁定或撤销授权后读取仍可能失败。平台不支持或授权失败时无明文降级。

## 一次请求的契约

[协议实现](../../crates/runtime/src/responses.rs)按 [Responses 函数调用](https://developers.openai.com/api/docs/guides/function-calling)发送非流式请求，设置 `store=false`、`parallel_tool_calls=false`。本机管理会话，把已校验的输出与匹配的 `function_call_output` 按顺序放进下一轮。带推理项的应答需提供可回传的 `encrypted_content`，本机只保留协议所需的密文和元数据，不保存明文推理。参见[无服务端存储的推理项](https://developers.openai.com/api/docs/guides/reasoning#preserve-reasoning-without-stored-responses)。兼容服务对数据的保留政策仍需用户核实。

- 仅接受 HTTP 200、`status=completed` 且无错误的应答。最终正文最多 65,536 字，或单个已登记函数请求。中间说明须标注 `phase=commentary`。未知工具、混合终态、重复调用编号、未完成项、拒绝项、工具中的额外参数及超长参数都不能触发动作。
- 函数使用[严格 JSON Schema](https://developers.openai.com/api/docs/guides/structured-outputs#supported-schemas)，每个参数必填，不允许额外字段。收到响应后本机再独立解析。默认仅有 `search_memory(query)` 和 `suggest_memory(body)`。管理授权另开放 `list_children()`、`create_child(name)`、`delete_child(assistant_id)`、`delegate(assistant_id,prompt)`、`task_status(task_id)`。核心在短事务中复核身份、服务版本和管理关系。
- 单次请求上限 2 MiB，响应上限 1 MiB，连接超时 10 秒，单次请求超时 60 秒。不跟随重定向，不读取系统代理，不自动重试。传输中断或截断会提示用户确认是否重试。应用只返回固定中文错误，不记录服务错误体。拒收正文、参数等可见字段中原样回显的 Key。恶意服务仍可能将内容编码或转交他人，密钥只应交给受信任的服务。
- 实现使用 [reqwest 0.13.5](https://docs.rs/reqwest/0.13.5/reqwest/blocking/struct.ClientBuilder.html) 的阻塞 API，运行在调度线程。凭证使用 [security-framework 3.7.0](https://docs.rs/security-framework/3.7.0/security_framework/passwords/) 的系统通用密码接口。[凭证类型](../../crates/runtime/src/credentials.rs)不提供序列化或调试打印，持有的秘密缓冲区释放时清零。

## 本地复测

从仓库根目录执行。仅测试构建可以将请求送往回环 HTTP 夹具。普通测试不读用户凭证，也不接入真实模型。

```sh
cargo test --manifest-path crates/runtime/Cargo.toml --locked --lib -- responses::tests credentials::tests
cargo test --manifest-path crates/runtime/Cargo.toml --locked --example desktop_fixture key_rotation_and_failure_leave_only_needed_credentials
```

[协议用例](../../crates/runtime/src/responses/tests.rs)核对实际请求路径、Bearer 头、工具 schema、两轮调用编号、未知项和参数拒绝、401、429、502、跨端口 307、超时、截断、超长和密钥回显。凭证用例核对地址、模型和引用校验，非 macOS 还检查缺少凭证库时拒绝操作。桌面夹具覆盖配置轮换、受限凭证库和共享版本清理。测试替身不能证明真实钥匙串权限和网关行为。

仅在已授权的 Mac 测试账号上运行以下默认跳过的用例。它创建一个随机引用的合成条目，核实读取、配置不匹配、删除和重复清理。还需在桌面入口单独验证锁定钥匙串、更换服务、撤销授权及旧配置回收。真实模型请求须由用户事先确认服务、内容和费用。

```sh
cargo test --manifest-path crates/runtime/Cargo.toml --locked --lib \
  credentials::tests::native_keychain_round_trip -- --ignored --exact
```

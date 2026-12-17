# 用 ACP 统一三种本机助手是否合适

**结论**　先统一千潭阁的任务、授权和结果，在各 CLI 内保留独立的版本与安全检查。ACP 已具备实际可用的会话协商和交互审批接口。它适合以后增加“用户在场、能看到每次操作”的编辑器模式。首版单次文本任务采用受限进程，暂不额外常驻三个适配服务。首要原因是审批请求由助手决定是否发送，客户端没有声明终端能力也无法禁止助手自己执行进程。参见 [ACP 安全模型](https://agentclientprotocol.com/protocol/v1/security)。

## 实验和证据

在 Debian 13 x86_64、Node 24.22.3、Python 3.12.14 下，用独立临时 HOME 和空工作目录，经 stdio 各发送一条 ACP v1 `initialize`。客户端能力为空，不申请终端和读写文件，不登录、不创建业务会话、不发 prompt。以下是 [探针](../../research/acp/probe.py) 从返回值提取的能力，第二次用 strace 核对。三者均协商版本 1、声明 `loadSession=true`，关闭输入后入口进程均返回 0。

| 入口和实装依赖 | 会话能力共同部分 | 另有能力 | 适配来源 |
| --- | --- | --- | --- |
| @agentclientprotocol/codex-acp 2.16.1，@openai/codex 0.178.0 | additionalDirectories、close、delete、fork、list、resume | options、systemPrompt、title | [ACP 社区适配器](https://github.com/agentclientprotocol/codex-acp/blob/39db6945183e308712631e1f2ecec94f2ce4139c/src/CodexJsonRpcConnection.ts#L65-L85) 启动 Codex app-server，默认用依赖中的二进制 |
| @agentclientprotocol/claude-agent-acp 0.118.1，Claude Agent SDK 0.3.347 | 同上 | options、status、systemPrompt、title | [ACP 适配器](https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/package.json) 依赖 Anthropic SDK，订阅和 SDK 认证仍需单独验证 |
| @opencode/cli-linux-x64 2.6.1 自带的 opencode acp | 同上 | 无 | [官方命令源码](https://github.com/anomalyco/opencode/blob/a16cfc2336b4e7a1f9ce2f0f9b218eb35c22a222/packages/cli/src/commands/handlers/acp.ts) 在内部启动独立服务，退出依赖租约管道 |

上述为能力声明。实际允许或拒绝、会话删除、断线恢复、计费和子进程完全回收须分别验证。第二次跟踪观察到 DNS 连接，未见模型 HTTP 连接，不作离线隔离保证。首次没有预建 CODEX_HOME 时，Codex app-server 直接退出，适配器返回错误码 1001。探针已改为先创建权限为 0700 的目录。生产环境不能记录该错误原文，其中含本机路径。

复现实验请在空白 Linux 测试环境的仓库根目录运行。npm 下载依赖需要网络，校验版本时也要确认传递依赖，解析到不同版本需重测。

```sh
D=$(mktemp -d)
npm install --prefix "$D" --ignore-scripts --no-audit --no-fund --save-exact \
  @agentclientprotocol/codex-acp@2.16.1 @openai/codex@0.178.0 \
  @agentclientprotocol/claude-agent-acp@0.118.1 @opencode/cli-linux-x64@2.6.1
npm ls --prefix "$D" --depth=1
python3 research/acp/probe.py "$D/node_modules/.bin" "$D/node_modules/@opencode/cli-linux-x64/bin/opencode"
```

## 为什么不能只写一个审批回调

- [Codex 审批映射](https://github.com/agentclientprotocol/codex-acp/blob/39db6945183e308712631e1f2ecec94f2ce4139c/src/permissions/CodexApprovalHandler.ts#L43-L142) 对命令、文件和额外权限做不同处理，缺少完整决策集会取消。[旧 Zed 适配器](https://github.com/zed-industries/codex-acp) 已归档。不能直接沿用其参数。
- [Claude 的工具回调](https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/src/v1/acp-agent.ts#L9640-L9699) 可能早于工具消息，子会话交互可阻塞父会话。需要绑定本地任务、所有者会话、子会话、调用 ID 和一次性决定。收到更新消息本身不构成授权。
- [OpenCode 的权限实现](https://github.com/anomalyco/opencode/blob/a16cfc2336b4e7a1f9ce2f0f9b218eb35c22a222/packages/cli/src/acp/permission.ts#L37-L85) 将单次、永久和拒绝选项映射回服务。后台不选择允许项，未知方法、授权过期、退出和断开一律拒绝。已有 CLI 配置可在请求抵达前产生影响，因此仍要独立配置目录和工具策略。
- [注册表快照](https://github.com/agentclientprotocol/registry/tree/19874fe8e653e17929c7c44db2ac4e74bc77b4dc) 把 OpenCode 标为 MIT、Codex 适配器标为 Apache-2.0，Claude 条目标记 proprietary。[Claude 适配器源码](https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/LICENSE) 和 [Codex 适配器源码](https://github.com/agentclientprotocol/codex-acp/blob/39db6945183e308712631e1f2ecec94f2ce4139c/LICENSE) 均为 Apache-2.0。适配层、随附二进制、服务条款需逐项看，首版不分发这些 CLI 或代理登录。

## 以后启用交互模式的验收条件

以 [ACP 1.26.0 规范仓库](https://github.com/agentclientprotocol/agent-client-protocol/tree/0514d64fa228df0b9def0446829d49046fc2e0f4/docs/protocol/v1) 为基准。协议版本、schema 发布号和 SDK 包号各自记录。当前 [v2 为预览](https://agentclientprotocol.com/announcements/acp-v2-preview)，prompt 应答只表明消息已被接收，不能复用 v1 的结束判断。

1. 拒绝未知版本、未协商能力、自动安装、动态 MCP、终端和文件请求。固定的三种入口须先核对程序来源和本机账户，能力声明不能替代身份验证。
2. 只接受本次任务绑定的会话。按[会话规则](https://agentclientprotocol.com/protocol/v1/session-setup)，load 会回放，resume 不回放，close 释放活跃资源。[delete](https://agentclientprotocol.com/protocol/v1/session-delete) 只约定从列表移除，不能用来证明记忆已清除。回放不再执行工具，不导入长期记忆。
3. 按[取消流程](https://agentclientprotocol.com/protocol/v1/prompt-turn#cancellation)发送 session/cancel，并把所有待批请求答为 cancelled。验证迟到的更新不会使取消的任务重新成功，终止超时只清理本次创建的进程组。用未批准的子任务、断线、慢读、截断、崩溃和恢复分别验收。
4. 只有在三套入口均能明确限定工具、权限和数据归属，且交互审批需求值得增加 SDK 依赖、协议版本及服务生命周期成本时，才迁移现有调用链。不能用 ACP 作为本机工具缺失时的自动替代。

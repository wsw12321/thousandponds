# 千潭阁首版 SQLite 中文记忆验证

**建议先用 SQLite 主表和按助手过滤的字面子串检索。** 为会话、任务、记忆分别建表。助手可以提交候选，用户确认后才能跨会话取用。每次组装上下文重新查有效记忆，禁止把整段对话当作长期记忆。FTS5 trigram 可作为后续加速选项，短词仍走主表。本次验证范围是 Linux 上的本地数据层，使用合成数据，未调用模型或读取个人资料。

## 复现

从仓库根目录执行下列命令。首次构建需要 Rust、C 编译器和下载依赖的网络。独立 [Cargo 工作区](../../research/sqlite/Cargo.toml) 和 [锁文件](../../research/sqlite/Cargo.lock) 不加入产品构建。所有数据库、副本和异常退出子进程的工作目录均为临时目录。

~~~sh
cd research/sqlite
cargo fetch --locked
cargo test --locked --offline --release -- --test-threads=1 --nocapture
cargo fmt --check
cargo clippy --locked --offline --tests -- -D warnings
~~~

本轮 Debian 13 x86_64、rustc / cargo 1.100.1，五项测试通过。检查函数见 [memory.rs](../../research/sqlite/tests/memory.rs)。实际链接 [rusqlite 0.44.0](https://docs.rs/rusqlite/0.44.0/rusqlite/) 和 [libsqlite3-sys 0.41.0](https://docs.rs/libsqlite3-sys/0.41.0/libsqlite3_sys/)，用 `bundled` 编译。[构建脚本](https://github.com/rusqlite/rusqlite/blob/2bf39cdd95c32d5eb83dd98acda531ac9acbd1b4/libsqlite3-sys/build.rs#L207) 开启 FTS5。进程内 `sqlite_version()` 为 [3.55.0](https://sqlite.org/releaselog/3_55_0.html)，`ENABLE_FTS5=1`，`sqlite_source_id()` 返回 `2026-12-07 14:18:39 c63252be05c68d554991a6c822b67595ea358916c16f2c27d1c611000e56a985`。不依赖系统 sqlite3 命令。发行构建需重新查实际链接版本，避免引入有 [WAL-reset 问题](https://www.sqlite.org/wal.html#the_wal_reset_bug)的旧版。

**源码与许可。** 核对了下载包中的 [rusqlite](https://github.com/rusqlite/rusqlite/blob/2bf39cdd95c32d5eb83dd98acda531ac9acbd1b4/LICENSE) 与 [libsqlite3-sys](https://github.com/rusqlite/rusqlite/blob/2bf39cdd95c32d5eb83dd98acda531ac9acbd1b4/libsqlite3-sys/LICENSE) 许可，均为 MIT，发布时保留声明。[SQLite 核心](https://www.sqlite.org/copyright.html)由作者置于公有领域。版本固定以便复验，升级时重跑本组测试和产品依赖许可检查。

## 中文检索实测

[FTS5 文档](https://www.sqlite.org/fts5.html#the_trigram_tokenizer)与随包 `sqlite3.c` 的 `fts5TriTokenize` 一致，首个 token 需要三个 Unicode 字符。默认 `unicode61` 以单词为单位，连续汉字内部的词常查不到。成熟笔记应用 [Joplin 的说明](https://joplinapp.org/help/apps/search/)和 [SearchEngine.ts](https://github.com/laurent22/joplin/blob/dev/packages/lib/services/search/SearchEngine.ts#L894)也区分全文与普通搜索路径。这里只参考其设计，[许可证](https://github.com/laurent22/joplin/blob/dev/LICENSE)有目录例外，未引入其代码。

`chinese_recall_and_scope` 使用两条包含连续汉字、中英混排和标点的文本。下表是预先指定的正例命中数，只说明字面子串行为。

| 查询样本 | unicode61 | trigram | 主表 instr | ≥3 字符走 trigram，其余走主表 |
| --- | ---: | ---: | ---: | ---: |
| 茶、湖、茉莉、花茶、杭州、周报 | 0/6 | 0/6 | 6/6 | 6/6 |
| 茉莉花、茉莉花茶、在杭州西湖、杭州西湖散步 | 0/4 | 4/4 | 4/4 | 4/4 |
| AI周报、ai周报、A"B、50%_甲、📖阅读 | 2/5 | 5/5 | 5/5 | 5/5 |
| 合计 | 2/15 | 9/15 | 15/15 | 15/15 |

- 两个水系、三个助手。另两个助手各插入 7 条更新的同文记忆后，当前助手仍只取回自己的 1 条。同水系内也不共享。查询按任务执行者的 `root + assistant` 和保留状态约束，再按 ID 倒序取 5 条。不得先做全局 top-k 后过滤，也不能让模型提供作用域。
- 绑定查询参数。`instr(lower(body),lower(?))` 按字面处理 `%_`，内置 [lower](https://www.sqlite.org/lang_corefunc.html#lower) 只处理 ASCII 大小写。可选的 MATCH 路径还需把内部双引号成对转义、整词包入双引号，再回查主表范围、状态和字面匹配。空白、NUL 和超长请求在入口拒绝，测试限 128 个字符。
- “晨间饮品”“西子湖”“我喜欢什么茶？”和繁体“週報”均未命中。产品应提供用户可选的关键词或明确选择记忆的入口。自动召回可让模型给出有限个关键词，服务端按权限检索并标注来源。整句直接传给 `instr` 无法满足自然问答。需用实际任务单验相关性和上下文长度，不把字面命中视作语义召回率。

### 成本对照

`compare_costs` 在同一连接、热缓存、单助手、固定格式短文本上重复 51 次，每次取最近 5 条 ID 并校验两条路径相同。下面是一轮 release 的 p50 / p95，单位微秒。数值随机器而变，不作为发布门槛。

| 10,000 条中的查询 | 主表 | 组合路径 |
| --- | ---: | ---: |
| 蛋糕，唯一且最旧 | 2740 / 3182 | 2949 / 10053 |
| 蓝莓蛋糕，唯一且最旧 | 2784 / 3337 | 25 / 298 |
| 星期五，每条都有 | 12 / 21 | 3804 / 4238 |
| 未出现的词 | 2766 / 3222 | 21 / 113 |

首行两种配置实际执行相同的主表查询，反映运行波动。高频词沿主表索引取满 5 条即可结束，全文路径要处理很多候选。安装 trigram 前后逻辑页体积（`page_count × page_size`，不含 WAL）在 1,000 条时由 151,552 增至 258,048 字节，10,000 条时由 1,204,224 增至 2,002,944 字节，迁移约 5.3 / 45.6 毫秒。建议等目标机真实数据的稀有长词查询成为瓶颈再启用索引，保留短词回退并重测高频词。

## 记忆生命周期与索引

1. [实验主表](../../research/sqlite/tests/schema.sql)独立保存归属、来源、会话与任务 ID、正文、状态和确认时间。用户直接录入视作确认。助手建议默认待确认，复合外键拒绝错配的会话、任务和助手。`confirmation_retirement_and_rebuild` 验证了旧确认不能应用到已修改的正文。正式实现还需由可信用户入口控制确认并带版本检查，模型不得提交确认字段。数据库约束不能独立识别操作者。
2. 新会话、新任务可用同一助手已保留的条目。仅在原会话出现的内容不自动进入记忆库。弃用保留正文、可重新确认，删除移除该行，其他条目不变。生产中保留必要的来源标识，避免把正文再复制到事件、调试记录或任务快照。注入时视为带来源的数据，不能赋予操作权限。
3. 可选的 [FTS 迁移](../../research/sqlite/tests/index.sql)以只含生效记忆的视图为外部内容源。在同一事务内安装触发器、`rebuild` 和 `integrity-check`（`rank=1` 表示比对外部内容）。更新先用旧正文移除旧索引项，再为有效新行建项。参考 [SQLite 外部内容表](https://www.sqlite.org/fts5.html#external_content_tables)及 [sqlite-utils 的索引同步实现](https://github.com/simonw/sqlite-utils/blob/main/sqlite_utils/db.py#L3890)（[Apache-2.0](https://github.com/simonw/sqlite-utils/blob/main/LICENSE)，未引入依赖）。实验主动给弃用行加上陈旧索引，裸 MATCH 误命中，主表复核阻止返回，完整性检查报错，重建后恢复。生产若检查失败，先切回主表，再事务重建并复查。

## 退出恢复与删除边界

每个连接启用外键、`trusted_schema=OFF`、`secure_delete=ON`，核对 WAL 与 `synchronous=FULL`。FULL 在每次提交时增加同步，实际掉电持久性仍取决于文件系统和设备。[SQLite 同步说明](https://sqlite.org/pragma.html#pragma_synchronous)

- **回滚与重开。** 已删除的行在事务回滚后连同索引恢复，提交删除并重开后均消失。`recovery_after_exit_and_partial_wal` 在独立子进程中替换记忆。未提交时刷出脏页再直接退出，重开只有旧值。提交后直接退出，重开只有新值。另复制实验库，分别只保留 WAL 的 24,752、39,172、53,591 字节（全长 53,592），模拟末事务未完整写入。三个副本均恢复至上一完整事务，主库、外键、FTS 外部内容检查通过。未进行真实断电、设备写重排或文件系统故障测试，不能由此推断已确认的提交会丢失。[SQLite 崩溃测试方法](https://www.sqlite.org/testing.html#crash_testing)
- **旧快照与备份。** `old_readers_and_backups_are_separate` 对比两连接与两份[在线备份](https://www.sqlite.org/backup.html)。删除提交后，新查询和删除后备份不再命中。旧读事务结束前和删除前备份仍命中，原会话也仍保留原文。避免跨模型请求持有读事务，发送前重查状态并作废旧上下文缓存。已发送的内容无法靠本地删除撤回。[WAL 快照隔离](https://www.sqlite.org/isolation.html)
- **物理残留。** 即使另启 [FTS5 secure-delete](https://www.sqlite.org/fts5.html#the_secure_delete_configuration_option)，实验仍在异常退出后未检查点的 WAL 中读到旧正文。逻辑删除不保证清除磁盘历史、系统快照或旧备份。不要手动移除活动库的 WAL 文件。[SQLite 文件一致性说明](https://www.sqlite.org/howtocorrupt.html)

**进入产品验收时**，通过桌面入口复测两个水系同名助手的来源、确认、跨会话调用、逐条弃用和删除。检查实际发出的测试请求只包含当前助手的有效条目，切换新会话排除上下文回放干扰。还需覆盖发送前并发弃用、重启后重建、macOS 实机和备份恢复提示。上述隔离实验没有覆盖桌面、真实模型和系统级故障。

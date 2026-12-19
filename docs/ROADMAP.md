# wtui 功能路线图与实现方案（v3，按两轮独立评审修订；最终实现状态见顶部总览与 §13）

仓库：`/root/windterm-tui`（原始方案基线 master `6bac466` / `72d4fef`；**最终实现状态以 master 最新提交为准**，完整测试 553 个全过，见顶部「实现状态总览」与 §13）。需求复核分支状态（2026-12-20）：批次 A 651、批次 B 654、A+B 合并 671、批次 C（基于 A+B `b626e63`）693 个测试通过。

## v0.6 实现状态（阶段 A–D + F，2026-12-18）

| 阶段 | 范围 | 状态 | 关键落点 |
| --- | --- | --- | --- |
| 批次 1 | 模型/迁移/KeyChord/统一配置写入 | ✅ 完成 | `src/workspace.rs` i3 arena 树、`credential_refs` 一次性迁移、`groups`/`HostConfig.color`、`KeyChord` 完整修饰键、`src/fsutil.rs` 0600 原子写 + `.lock`、`src/config.rs` 原子保存 |
| 批次 2 | 连接前凭证解析与认证失败恢复 | ✅ 完成 | `do_connect`/`start_connect_flow` 0/1/多配对与跳板独立解析、`CredentialSlot`/`CredentialSourceMeta`、配对弹窗、后台主密码复核明文查看与 60s 掩码、失败强制 Command、`p` 恢复/`R` 重解析/y-N 更新库 |
| 批次 3 | 布局垂直切片 + i3 增强 | ✅ 完成 | 工作区 1–9/命名/移动、根 Tabbed、主机选择器、方向性焦点、SFTP 跟随 Pane、`Mod` 层与 `[keybindings]` 窗口覆盖、resize/zoom/平衡/focus parent、鼠标拖分割线/双击 1:1/右键菜单 |
| 批次 4 | 分组/颜色/设置/主题/帮助/色彩 | ✅ 完成 | 组管理 CRUD/多选分配/颜色选择器、侧栏 grouped(默认)/flat、主机选择器与 Tab 色块、4 分类设置面板与原子写回、6 套主题、`?` 速查/`H` 长手册（可滚动/可搜索）、TERM/COLORTERM/color_mode 与 16/256/24-bit 断言 |
| 批次 5 | 持久化 | ✅ 完成 | `src/persist.rs` 版本化 `workspace.json`/损坏 `.bak`、直接恢复 Disconnected 占位、缺失主机替换、Enter/R/双击连接、cwd/SFTP/转发恢复、纯文本 scrollback、500ms 防抖 + 退出/SIGINT/SIGTERM 保存、单实例写锁 |
| 批次 6 | 收尾回归与文档 | ✅ 完成 | README 5 分钟速查/配置/远端颜色；`docs/TEST_REPORT.md` §21；本状态表；`docs/MACOS_TEST_CHECKLIST.md` §11 真终端 Mod 矩阵；`.tmp/` 清理；本地 commit（不 push） |

**v0.6 自动验收**：`cargo test` **634 passed / 0 failed**；`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`、`cargo build --release` 全通过；`python3 scripts/pty_smoke.py --binary target/release/wtui` 连续 3 次全通过（PTY 子进程 kill 后 waitpid 回收并确认 `.lock` 释放）。详细差异与未覆盖项见 `docs/TEST_REPORT.md` §21.3。

## 需求复核批次 A/B/C 状态（2026-12-20）

| 批次 | 范围 | 状态 | 自动验收 / 文档 |
| --- | --- | --- | --- |
| 批次 A（A1–A5） | 增强键盘协议实际启用/清理、Shift+数字双形态、认证失败占位鼠标恢复、嵌套 Tabbed/Stacked 标题、工作区关闭与活动标记 | ✅ 完成 | `cargo test` 651；见 `docs/TEST_REPORT.md` §24 |
| 批次 B（B1–B5） | Windows 边界、终端能力诊断、特殊键 xterm 修饰编码与 AltGr、平台标签统一、保留键/冲突与分屏别名 | ✅ 完成 | `cargo test` 654；见 `docs/TEST_REPORT.md` §25 |
| A+B 合并 | 分支 `milktjj/wtui-req-audit-integration` 合并 A 与 B 并修正诊断/协议衔接 | ✅ 完成 | `cargo test` 671（`b626e63`）；见 `docs/TEST_REPORT.md` §26 |
| 批次 C（C1–C5） | 弹窗鼠标/光标/滚轮与设置行点击、终端拖选自动滚动/Esc/失焦兜底/选词/中键粘贴、远端鼠标不支持说明、ZOOM 与容器焦点、帮助鼠标章节/搜索循环/截断提示/冲突诊断 | ✅ 完成 | `cargo test` 693（+22 lib）；见 `docs/TEST_REPORT.md` §27 |

## 需求复核批次 A（A1–A5，2026-12-20）

| 项 | 状态 | 关键落点 |
| --- | --- | --- |
| A1 增强键盘协议 | ✅ 完成 | `src/main.rs` 在支持的终端环境探测并 `PushKeyboardEnhancementFlags`（`DISAMBIGUATE_ESCAPE_CODES \| REPORT_ALL_KEYS_AS_ESCAPE_CODES`），正常退出/错误/panic 清场均先 `PopKeyboardEnhancementFlags` 再离开 alternate screen；`src/keymap.rs` 纯函数按 `WTUI_SUPER_KEYS` > `WTUI_KEYBOARD_PROTOCOL` > 实际启用成功 > Alt 判定，状态栏/帮助显示协议状态与 `auto` 依据 |
| A2 Shift+数字 | ✅ 完成 | `src/keybind.rs` 对 `shift+0..9` 同时接受 CSI-u 数字+SHIFT 与传统 Shift 后符号 `!@#$%^&*(`/`)`，要求符号形态带 SHIFT；`WINDOW_BINDINGS` 在 Alt/CtrlAlt/Super 下均覆盖 |
| A3 认证失败占位页 | ✅ 完成 | `src/ui.rs` 按折行/居中规则生成 `p`/`R` 整行命中区；`src/app.rs` 将鼠标 `p` 复用统一 auth recovery helper、`R` 复用 `Intent::Reconnect`，非认证失败页不触发 |
| A4 嵌套 Tabbed/Stacked | ✅ 完成 | `Layout.stack_title_items` 记录 Stacked 与嵌套 Tabbed 标题项；左键切换 active/聚焦叶子，右键沿用 Pane 菜单；新增 `WindowPrevChild`/`WindowNextChild`（`Mod+[`/`Mod+]`）并向上查找最近可切换容器；根 Tabbed 与命令模式 `[`/`]` 保持兼容；标题 `✕`/中键关闭未实现 |
| A5 工作区关闭与标记 | ✅ 完成 | `WorkspaceSet::remove`（至少保留一个区、活动区切相邻现存区、编号不重排/空位复用）、chip 右键与 Ctrl+左键「重命名/关闭工作区」、非空确认与统一会话/SFTP/凭据清理；非活动工作区存在 Connected/Authenticating/Reconnecting 绑定时显示 `● `，未读无事件源暂未定义 |

**批次 A 自动验收**：`cargo test` **651 passed / 0 failed**；`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`、`cargo build --release` 与 `python3 scripts/pty_smoke.py --binary target/release/wtui` 通过。详细测试名与遗留见 `docs/TEST_REPORT.md` §24。

## 需求复核批次 C（C1–C5，2026-12-20）

| 项 | 状态 | 关键落点与测试 |
| --- | --- | --- |
| C1 弹窗鼠标完善 | ✅ 完成 | `handle_modal_mouse` 右键严格复用 Esc（永不确认/破坏；`UpdateVaultPassword` 保留不写库重试）、框外默认不穿透且 `modal_click_outside_closes`（默认 false，受保护表单忽略点外）可取消、TextInput/MasterPassword Unicode 光标/点击定位/掩码 `▏` 标记、设置行点选/二次激活/编辑切换提交、滚轮覆盖列表/字段/Help/QuickHelp 且不穿透；测试 8 个（含覆盖表与配置往返） |
| C2 终端选区增强 | ✅ 完成 | 聚焦终端上下边缘每 tick 自动滚 2 行扩展选区；Esc 取消拖选/分割拖动（分割恢复原比例且不发远端）；2 秒 Up 丢失与 `FocusLost` 兜底；Linux primary→普通剪贴板、macOS `pbpaste` 中键粘贴并复用 bracketed paste；已连接会话同格双击 Unicode 路径/中文选词（占位页连接优先）；测试 9 个 |
| C3 远端鼠标转发 | ✅ 文档决定 | 核查未发现现有鼠标协议转发逻辑；v0.6 明确不支持向远端转发鼠标事件，不修改 PTY 输入路径 |
| C4 最大化/容器焦点 | ✅ 完成 | 状态栏 ` ZOOM `（计入固定宽度）、单 Pane 右上角徽标、多 Pane `[ZOOM]` 标题；最大化下方向键先退出缩放并保留焦点，Mod+f 可切换，失效目标自动清理；容器焦点状态栏 `终端(容器)` + Split 粗线/focus 色 + Tabbed/Stacked 标题高亮；测试 2 个 |
| C5 帮助与文档 | ✅ 完成 | `help_lines`《鼠标操作》/搜索循环/匹配计数/无匹配/冲突诊断，QuickHelp 鼠标要点与截断提示，MANUAL 同步；README/需求/macOS 清单/测试报告同步；测试 3 个 |

**批次 C 自动验收**：基于 A+B `b626e63` 新增 22 个库测试，合计 **693 passed / 0 failed**（478 lib + 27 bin + 188 集成）；`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`、`cargo build --release`、`python3 scripts/pty_smoke.py --binary target/release/wtui` 全部通过。详细测试名、逐目标计数、已知限制与风险见 `docs/TEST_REPORT.md` §27。

---

## 实现状态总览（最终）

| 编号 | 需求 | 状态 | 实现 commit | 测试 / 验收 | 已知限制（详见 §13.3 与 README 已知限制） |
| --- | --- | --- | --- | --- | --- |
| S0 | 基础修复（路径、known_hosts、会话记录/结构化事件、连接核心拆分、按键匹配、夹具） | ✅ | `22318b1`（文档 `3c52c25`） | 阶段 0 迁移/新增测试；`GuardedStream` 超时取消、按键真值表、路径隔离等 | `GuardedStream` 取消用 `ConnectionAborted`；SFTP 运行时留到 R5；`leader` 字段已移除并忽略 |
| R1 | 跳板机 ProxyJump + `~/.ssh/config` 增强导入 | ✅ | `dd9b358` | `jump_integration` 3 个 + `ssh_config`/`config` 单测 | 仅单跳；多跳/嵌套/`ProxyCommand` 导入跳过并报告 |
| R14 | HTTP/SOCKS5 代理与代理凭据管理 | ✅ | `552632a` | `proxy_integration` 6 个 + `proxy.rs`/`app.rs` 单测 | 仅 HTTP CONNECT + Basic 与 SOCKS5 用户名密码；无 HTTPS/SOCKS4/代理链；拒绝 userinfo |
| R2 | 连接超时、保活映射、自动重连、凭据复用 | ✅ | `db61ac9` | `keepalive_integration` 4 个 + `ssh`/`app` 单测 | 自动重连固定 2 秒可取消延迟，无指数退避；仅复用 `SessionCreds` |
| R3 | 可见会话栏与会话管理 | ✅ | `12d3762` | `ui_tests`/`mouse_menu` 会话栏/切换/占位/关闭 + `session` 单测 | 高度 < 8 行自动隐藏；退出确认只统计活动状态 |
| R4 | 端口转发 Local / Remote / Dynamic SOCKS5（无认证） | ✅ | `ed1e805` | `forward_integration` 6 个 + `forward_ui` 8 个 + `forward` 单测 | Dynamic 仅无认证；Remote 地址精确匹配；`forwards.toml` 端口 1..=65535（CLI `-R` 支持 0） |
| R5 | SFTP 实用化（每会话运行时、队列取消、原子临时文件、递归、本地浏览器、覆盖确认、滚动） | ✅ | `a84b37b` | `sftp_integration` 2、`sftp_ui` 15、`sftp_workflow` 7、`transfer_integration` 5 + 单测 | 每会话串行队列；无断点续传/并行/限速；覆盖仅批次级记忆；编辑器单行等 |
| R6 | 终端回滚搜索 | ✅ | `e50bb7c` | `search.rs` 单测 + `ui_tests` 搜索渲染/高亮/导航 | 仅单行不区分大小写子串；alt screen 仅当前屏幕；实时输出不去动重算 |
| R12 | 滚轮手势合并、滚动速度、响铃 | ✅ | `ecd6c6e` | `input.rs`/`config.rs`/`app.rs` 单测 + `ui_tests` 响铃/滚动 | 静默窗口到点需等主循环 tick（约 60ms）；响铃仅状态栏提示不发声 |
| R11 | 终端 URL 识别与打开 | ✅ | `f9d6123` | `url.rs`/`term.rs`/`app.rs` 单测 + `ui_tests` | 仅 `http/https/ssh/sftp/mailto:`；仅当前视口；`WTUI_OPENER` 不支持附带参数 |
| R13 | 主机分组/标签/收藏、排序与过滤增强 | ✅ | `7b448c1` | `config.rs`/`app.rs`/`ui_tests` 共 13 个 | `host_sort` 无 UI 切换入口；收藏始终置顶；`is:` 仅 `is:fav`；标签区分大小写 |
| R8 | 自定义按键绑定 + 快捷命令片段 | ✅ | `12bcd87` | `snippet`/`keymap`/`config`/`app`/`ui_tests`/`mouse_menu` 共 19 个 | 仅覆盖命令模式 45 个 `IntentId`（+6 别名）；无图形设置界面；片段编辑器单行 |
| R7 | 凭据/配置维护（主机密钥确认、改主密码、自动锁定、加密导出导入、列表滚动） | ✅ | `a05c682` | `export`/`vault`/`app`/`ui_tests`/`mouse_menu`/`r7_integration` 共 34 个 | 主机密钥每 SessionId 最多信任重连一次；自动锁定约 60ms tick、不断开活连接；`.bak` 覆盖旧备份 |
| R10 | WindTerm 主机导入（gated，待真实样本） | ⚠️ gated | `2db1b60`（解析/合并）；`30bfd81`（CLI `import windterm`） | `windterm.rs` 8 个单测 + `cli_integration` import 用例 | **基于公开结构假设与合成夹具，真实 WindTerm 导出样本仍待校准**；仅导入主机、不解密凭据；TUI 无菜单入口 |
| R9 | CLI 非交互模式（hosts/exec/cp/forward/import windterm） | ✅ | `30bfd81` | `cli.rs` 12 个单测 + `cli_integration` 6 个真实二进制/临时 sshd 测试 | `exec` 不转发 stdin、无 `--ask-pass`；CLI 不写回 TOFU 指纹（仅 `import windterm` 保存配置）；`forward` 仅前台；`cp` 无断点续传/并行 |
| R15 | macOS 真机手工验证清单（文档） | ✅ 文档完成 / 真机待验证 | `cbbc87d` | `docs/MACOS_TEST_CHECKLIST.md` | **macOS 真机手工验证待做，不阻塞 Linux 自动验收** |

**最终质量门槛**：`cargo test` **553 passed / 0 failed**（368 lib + 16 bin + 169 集成）；`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`、`cargo build --release`、`python3 scripts/pty_smoke.py --binary target/release/wtui` 全部通过（详见 §13.2 与 `docs/TEST_REPORT.md` §20）。

修订：v2 采纳首轮评审（`/tmp/wtui-review-v2.md` 所述首轮要点）；v3 逐项处理第二轮复审（`/tmp/wtui-review-v2.md`）的 B1–B11 与 P1/P2 问题。两轮评审均确认 russh 0.66.1 支持 keepalive、`channel_open_direct_tcpip`、`tcpip_forward`/`cancel_tcpip_forward`、`server_channel_open_forwarded_tcpip`、`connect_stream`，russh-sftp 4.0.0 无 abort、alacritty_terminal 0.26 无 search feature。

## 0. 范围与阶段总览

| 编号 | 需求 | 优先级 | 阶段 |
| --- | --- | --- | --- |
| S0 | 基础修复（路径、known_hosts、会话记录/结构化事件、连接核心拆分、按键匹配统一、测试夹具） | 前置 | 0 |
| R1 | 跳板机 / ProxyJump（含 ~/.ssh/config 导入） | 高 | 1 |
| R14 | SSH 经 HTTP/SOCKS5 代理连接 | 高 | 1 |
| R2 | SSH 保活、连接超时、自动重连 | 高 | 1 |
| R3 | 可见会话栏与会话管理 | 高 | 1 |
| R4 | 端口转发（Local/Remote/Dynamic SOCKS5 无认证） | 高 | 2 |
| R5 | SFTP 实用化（本地浏览、覆盖确认、进度/取消、递归、长列表滚动） | 高 | 2 |
| R6 | 终端回滚搜索 | 中 | 3 |
| R12 | 滚轮手势合并、滚动速度、响铃 | 中 | 3 |
| R11 | 终端 URL 识别与打开 | 低 | 3 |
| R7 | 凭据/配置维护（主机密钥确认、改主密码、自动锁定、导出导入、列表滚动） | 中 | 4 |
| R8 | 自定义按键绑定 + 快捷命令片段 | 中 | 4 |
| R13 | 主机分组/标签/收藏与排序、过滤增强 | 低 | 4 |
| R10 | WindTerm 主机导入（gated，待真实样本） | 低 | 4 |
| R9 | CLI 非交互模式（hosts/exec/cp/forward/import windterm） | 中 | 5 |
| R15 | macOS 真机手工验证清单（文档） | 低 | 5 |

通用约束：新配置字段全部 `#[serde(default)]` 且默认值 `skip_serializing_if`；旧 `config.toml`/旧 vault（`label`/`host_id` 条目）/旧 known_hosts 兼容。所有秘密（SSH 密码、私钥口令、代理认证、导出密码、主密码）绝不进 `config.toml`、`forwards.toml`、日志、状态栏、测试快照、命令行参数；仅在内存用 `Zeroizing<String>` 保存。尽量不加新依赖（russh/russh-sftp/alacritty_terminal/tokio/dirs 已有；信号用 tokio `signal` feature）。每需求独立 commit；每阶段跑 `cargo test`、`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`、`cargo build --release`、`scripts/pty_smoke.py` 并更新 README 与 docs/TEST_REPORT.md。

## 1. 阶段 0：基础修复与骨架（必须最先完成）

### S0-1 路径规则（跨平台统一，B11）
- 配置根目录：`--config <path>` 给定时为其父目录（无 parent 用当前目录 `.`，文件名必须存在）；否则若环境变量 `XDG_CONFIG_HOME` 非空 → `$XDG_CONFIG_HOME/windterm-tui`；否则 `$HOME/.config/windterm-tui`（macOS 同样用 `~/.config`，与现有 README 和 Homebrew 文档一致，**不使用 `dirs::config_dir()`**，因为 macOS 返回 Application Support）；`HOME` 也没有时返回清晰错误。删除 `src/lib.rs` 的 `/tmp` 硬编码。
- 派生：`vault.bin` = `--vault` 显式指定，否则 `<配置根目录>/vault.bin`；`forwards.toml` = `<配置根目录>/forwards.toml`；测试/pty_smoke 设置临时 `XDG_CONFIG_HOME`/`HOME`，绝不写真实用户目录。更新 README、打包/README、pty_smoke.py。

### S0-2 主机密钥指纹持久化（B6）
- 连接流程在每跳（目标/跳板）握手后、认证成功进入 Ready 时产生 `HostKeyAccepted { session_id, attempt, role: Target|Jump, host, port, fingerprint, verdict: Accepted|Matched }`；跳板事件带目标 `session_id` + `Jump` role。App 收到后在内存更新 `known_hosts` 与 `last_connected_at`，并合并**一次** `save_config`（经 Action 携带配置路径，不依赖全局路径，测试不写真实目录）；`import_ssh_config` 导入结果也保存。
- `ssh.rs` 连接核心返回/共享本次 `HostKeyVerdict`（含 presented fingerprint）；不等 `Ready` 也能拿到，失败路径可判断 `HostKeyMismatch { role, host, port, expected, actual }`（russh 握手失败不会调用 `disconnected`，由 connect 错误 + shared verdict 分类）。`check_server_key` 保持拒绝（返回 false）不做 UI 阻塞。
- 事件去重与集中出口：所有连接 try 只发一次终态事件 `Disconnected { session_id, attempt, reason }`（由会话任务/事件转发器保证一次；移除/合并现有 `Closed`，或保留字段但只发一次），已取消或旧 attempt 事件一律丢弃。

### S0-3 会话记录、状态机与结构化事件（B1）
- 新增（app.rs 或 `src/session.rs`）：
  - `SessionId = u64`（单调递增，永不复用；继续用 sessions 索引之外另有 `active_id: Option<SessionId>` 或保持索引+id 映射，实现时统一；外部引用 SFTP/转发/传输/事件一律用 SessionId）。
  - `SessionState { Pending, Authenticating, Connected, Reconnecting, Disconnected, Failed }`。
  - `SessionRecord { id, host_id, host_label, state, attempt: u32, conn: SessionConn, creds: SessionCreds, last_error: Option<SshFailure>, user_closed: bool, cancel: Option<AbortHandle>, sftp_gen: u32 }`。
  - `SessionConn::Live { session: Box<SshSession>, jump: Option<JumpHandle> }`；Pending/Failed/Disconnected 无 live 对象。
- 发起连接即创建记录（Pending）；`connecting: usize` 删除改为从记录派生。所有 `SshEvent`/`AppEvent` 携带 `session_id + attempt`；旧 attempt 收尾事件忽略。`NeedCredential` 改为 `CredentialRequest`（见 §2 R2）。`active`/会话栏/退出确认/SFTP/转发/传输均引用 SessionRecord；Pending 可被 `w`/关闭取消（abort 任务 + 丢弃 oneshot），取消后无迟到事件。Failed 记录保留，支持 `R` 重试；`X` 断开转 Disconnected（保留记录和终端内容），`w` 关闭移除记录并清理 SFTP/传输/转发。自动重连复用同一 SessionId、attempt+1，旧事件按 attempt 忽略。
- 终端占位：非 Live 会话在终端区显示居中的中文状态（连接中/等待认证/重连中/已断开/连接失败原因）；SFTP 面板仅 Live 可用。

### S0-4 连接核心拆分
- `ssh.rs`：`connect_over_stream<S: AsyncRead+AsyncWrite+Unpin+Send+'static>(stream, host, handler, keepalive_cfg, ...)`；`connect_direct`、`connect_via_proxy`（返回已握手 `TcpStream`）、`connect_via_jump`（`channel_open_direct_tcpip(...).into_stream()`）共用。认证阶段与凭据提示通过 `CredentialProvider`（TUI 异步队列实现；CLI 无头实现）；建连/握手各阶段加 timeout（不含凭据等待）。

### S0-5 统一按键匹配与绑定覆盖基础（B4）
- 统一唯一匹配器（替换 `keybind::KeySpec::matches` 与 `keymap::spec_matches` 两套实现）：
  - `KeySpec::parse` 保留字母大小写；`"R"` 与 `"shift+r"` 规范化为同一 `KeyChord { code: Char('R'), shift: true }`；小写 `"r"` 不匹配大写事件。匹配规则：非字母字符按最终字符精确比较、忽略 SHIFT 位；字母按大小写精确比较，且 spec 为大写字母时也接受 `Char(lowercase)+SHIFT`（兼容部分终端）；除 Shift 外其余修饰键必须完全一致（spec 无 Ctrl/Alt/Super 时事件带这些修饰键不匹配）。旧 `scrollback_keys` 文档的“字母不区分大小写”改为大小写敏感并更新 README/测试（默认键均为小写不受影响）。
  - `handle_command_key` 对 Ctrl/Alt/Super 的前置过滤与 `[keybindings]` 只允许无修饰或 Shift+字母（大写）键；若配置使用 Ctrl/Alt/Super 覆盖则报配置错误并忽略。所有测试（`keybind.rs` 旧 `parsing_is_case_insensitive` 等）随之更新。
- `Binding` 保留静态表，新增 `IntentId`（稳定英文名枚举/字符串）与 `KeyOverrides`（`BTreeMap<IntentId, KeyChord>`）；`resolve_bindings(context, overrides)` 产出 `ResolvedBinding`（拥有 String 的 display/label），提示栏与 `?` 帮助均消费解析结果。冲突检测：同一上下文中 override 与 override、override 与未覆盖默认绑定撞键均拒绝并报错；多别名的绑定被覆盖时用单键替换全部默认别名；只允许命令模式全局/焦点 intent，模态/菜单/终端模式 intent 覆盖报错并在状态栏说明。配置位于 `AppConfig` 顶层 `[keybindings]`。

### S0-6 测试夹具（P2）
- sshd 配置显式加 `AllowTcpForwarding yes`、按需 `GatewayPorts yes`、`Subsystem sftp` 与密钥权限；echo 服务用 `TcpListener::bind("127.0.0.1:0")`；sshd 端口因不能直接用已 bind 的 fd，采用“选端口→启动 sshd→失败重试最多 5 次”的方式，不写“0 端口分配”；并发测试用户名加随机后缀（pid+随机），所有临时用户/目录在 Drop/清理路径删除，测试密码一次性随机且不写入日志。提供双 sshd（跳板/目标）+本地回显服务辅助。

阶段 0 受影响测试/文档清单：keybind 解析/匹配测试、ssh/password_prompt/sftp 集成测试事件匹配、App 会话辅助、pty_smoke 路径、README 按键与路径章节；记录阶段新测试总数与 clippy/fmt/release/冒烟结果。

## 2. 数据模型与配置

### 2.1 `HostConfig` 新增
```toml
proxy_jump = "<host id>"       # R1
proxy_url = ""                 # R14，仅 scheme+host[:port]，禁止 userinfo
proxy_auth_ref = "<cred id>"   # R14，引用命名凭证（用户名/密码作代理认证）
group = "" ; tags = [] ; favorite = false
last_connected_at = 0          # Ready 时更新；PartialEq 忽略该字段（手写 PartialEq + Eq）
```
`HostDraft`/编辑器字段用具名常量索引，`from_host`/`to_host` 保留全部新字段；编辑器字段：分组、标签（逗号分隔）、收藏、跳板机选择、代理 URL、代理凭证选择。

### 2.2 `GeneralConfig` 新增（全部带默认值与校验）
```toml
keepalive_interval_secs = 30   # 0=关闭，≥0
keepalive_max_misses = 3       # ≥1；russh 阈值为 alive_timeouts > keepalive_max（第 max+1 次未响应超时，README 写明）
connect_timeout_secs = 15      # ≥1，仅网络/握手
auto_reconnect = false ; auto_reconnect_max_attempts = 1
vault_auto_lock_secs = 0 ; session_bar = true ; host_sort = "manual" # manual|name|recent
wheel_scroll_lines = 3         # 1..=50
wheel_gesture_quiet_ms = 145   # 0..=1000
bell_enabled = true
ssh_proxy = ""
```
### 2.3 `AppConfig` 顶层新字段
```toml
[keybindings]        # intent_id = "键名"，仅命令模式 intent；见 S0-5
[[snippets]]         # name/payload/send_newline(默认 true)
```
TOML 示例保证 `[keybindings]` 位于文件末尾/表上下文正确，serde 默认兼容。

### 2.4 `forwards.toml`（R4，配置根目录，0600，原子保存）
```toml
[[rules]]
id="f-1" ; name="web" ; host_id="<id>" ; kind="local" # local|remote|dynamic
bind_addr="127.0.0.1" ; bind_port=8080
target_host="10.0.0.5" ; target_port=80 ; auto_start=false
```
Dynamic SOCKS5 仅支持无认证（拒绝非 0x00 方法；文档写明），不在 forwards.toml 存任何认证信息。校验：端口 1..=65535、host_id 存在、bind_addr/target_host 非空、id 唯一。

### 2.5 新模块
`src/proxy.rs`（代理 URL 解析/握手）、`src/forward.rs`（规则/监听/SOCKS5/remote registry）、`src/transfer.rs`、`src/export.rs`、`src/search.rs`、`src/snippet.rs`、`src/url.rs`、`src/cli.rs`、`src/windterm.rs`、`src/session.rs`（如单列）；`ssh.rs`/`sftp.rs`/`app.rs`/`ui.rs`/`keymap.rs`/`keybind.rs`/`config.rs`/`vault.rs`/`main.rs` 集成。

## 3. 分项设计

### R1 跳板机 / ProxyJump
- 目标记录内建跳板连接：用跳板主机配置（不得再引用跳板；循环/多跳配置报错）走同一连接核心（支持代理），认证提示 role=Jump（弹窗标注“跳板机 <name>”）；成功后 `channel_open_direct_tcpip(target.host, target.port as u32, "127.0.0.1", 0).await?.into_stream()` 调 `connect_over_stream` 连目标；目标记录 `conn::Live.jump` 保存跳板 `Handle`（Arc）与跳板事件转发任务，目标关闭/失败/重连时清理。跳板与目标各自 TOFU 事件（role 区分）持久化到各自 `host:port`；跳板 mismatch 也带 role 弹确认。
- `~/.ssh/config` 导入：增强解析 `Host` 多模式与通配符、`HostName/Port/User/IdentityFile/ProxyJump/ProxyCommand`；`ProxyJump` 单跳支持 `user@host[:port]` 和别名（解析对应 Host 段的 HostName/Port/User），`none` 不设置；目标已有 `proxy_jump` 不覆盖；为跳板地址自动创建/复用主机条目（按 host+port+user 去重，`KeyOrPassword`，摘要列新建）；多跳/ProxyCommand 跳过该 Host 并报告；导入后保存配置。
- 测试：双 sshd 经 A 连 B 执行命令；跳板认证（role Jump）；跳板/目标 TOFU 持久化；缺失/循环引用；导入多模式/别名/已有不覆盖；mismatch 分类。

### R14 SSH 经 HTTP/SOCKS5 代理
- `proxy_url` 配置（host 或 `general.ssh_proxy`）解析只允许 `http://host[:port]`（默认 80）与 `socks5://`/`socks5h://host[:port]`（默认 1080，均域名远端解析，等价；IPv6 用 `[::]`）；**含 userinfo 报配置错误**（日志/错误脱敏，不打印 URL userinfo）。`proxy_auth_ref` 引用命名凭证提供 Basic/用户名密码认证（必须存在且密码非空；纳入引用计数、删除阻止、凭证管理显示引用、导出导入校验）；TUI 若代理要求认证且无 ref/失败 407 或 SOCKS5 需认证：弹 role=Proxy 密码输入（不自动保存，仅会话内存 Zeroizing 供自动重连/本会话重试）。
- 代理选择规则（每跳）：目标无 ProxyJump → 目标 `proxy_url` 非空用否则 `general.ssh_proxy`；有 ProxyJump → 跳板机 `proxy_url` 非空用否则 `general.ssh_proxy`，目标 `proxy_url` 被忽略并警告（目标经跳板 direct-tcpip）。代理握手在 `connect_timeout_secs` 内，HTTP CONNECT 响应头上限 16 KiB、404/非 200 明确错误、Basic 凭据只在内存；SOCKS5 支持无认证(0x00)与用户名密码(0x02)子协商，失败/拒绝码中文错误。握手成功后把 `TcpStream` 交给 `connect_stream`。
- 测试：mock HTTP CONNECT（含 Basic/407/超时/大响应头）与 SOCKS5（无认证/用户名密码/拒绝）服务器；经代理连测试 sshd；ProxyJump+代理优先级；userinfo 拒绝与脱敏；引用计数/删除阻止。

### R2 保活、超时、自动重连
- 超时：仅包裹 TCP 建连/代理握手/SSH 握手（`connect_timeout_secs`）；**不包裹**凭据请求等待与认证交互（凭据弹窗可无限等待，会话取消时中止）。超时→`SshFailure::Timeout`。
- 保活：russh 配置：keptalive 开启时 `keepalive_interval: Some(interval)`、`keepalive_max: miss`、`inactivity_timeout: None`；关闭（interval=0）时 `inactivity_timeout: Some(600s)`（保留现有应用显式值，非 russh 默认）。russh 判定 `alive_timeouts > keepalive_max`，即设置 3 时第 4 次无响应超时，文档写明。`Error::KeepaliveTimeout` → `SshFailure::KeepaliveTimeout`。
- 凭据请求队列：`CredentialRequest { request_id, session_id, attempt, role: Target|Jump|Proxy, host_label, kind: Password|KeyPassphrase|ProxyPassword, reply: oneshot<Option<CredentialAnswer>> }`；App 内 VecDeque 排队，每次弹一个模态框；会话取消/关闭时移除其请求并 drop oneshot；并发连接（多会话/跳板）不互相覆盖。
- 凭据策略：初始连接延续现有规则——绑定的私钥口令可从 vault 自动取用、密码必须由用户显式选择/输入；取用/选择的秘密以 `Zeroizing<String>` 存入 `SessionCreds`。自动重连：仅复用 `SessionCreds` 中已有秘密；缺失则重新走凭据队列提示（生成新请求），绝不静默读取未选择过的 vault 密码。`KeyPassphrase` 缺失时也能提示。
- 自动重连：仅 `auto_reconnect=true`、`user_closed=false`、非认证类/主机密钥/配置类失败、`attempt <= auto_reconnect_max_attempts` 时，2 秒后可取消延迟（AbortHandle/select 取消），状态 `Reconnecting`；复合同一 SessionId、attempt+1、重建 Term/同步窗口尺寸、取消旧 SFTP/传输/停止旧转发；成功后若有 SFTP 可见则重新列目录、auto_start 转发按新 Live 重启。用户 `X`/`w`/退出/跳板主机密钥拒绝不自动重连。重试耗尽→Failed，`R` 可手动重试；`R` 对 Live 是关闭后重连，对 Failed/Disconnected 是新建 attempt。
- 断开原因区分：主动关闭在记录上置 `user_closed` 并取消任务，不依赖 handler 的 `Error::Disconnect` 区分；非主动由会话任务终态（reader EOF/通道关闭/russh 错误/keepalive timeout）给结构化 `SshFailure`。
- 测试：超时不误杀凭据等待（状态机/mock）；凭据队列多请求取消；自动重连成功/耗尽/被用户取消；keepalive 配置映射与真实 sshd 短保活不误断；断开后 Term/转发/SFTP 清理与重连恢复。

### R3 可见会话栏与会话管理
- 顶部菜单条下方 1 行会话栏（`session_bar=true` 且至少 1 条记录才占行；总高度过小时如 < 8 行自动隐藏会话栏优先保证终端最小高度）：每记录 chip `[1] name ●`（Pending 连接中 / Authenticating / Connected / Reconnecting / Disconnected / Failed 用颜色和符号区分），当前活动高亮；宽度不足先保证当前 chip 可见，其余截断 `…`；命中矩形 `Layout.session_chips`（chip 主体/关闭 `✕`）resize 重算。
- 鼠标：单击 chip 切到该记录（包括 Pending/Failed/Disconnected 占位视图）；`✕`/右键“关闭会话”= `w`。键盘：命令模式 `1`–`9` 选第 N 条记录；`[`/`]` 循环；`w` 关闭当前记录（Live/Pending/重连中先确认，其余直接移除）。终端模式数字照常发远端。
- 关闭/切换行为：切换显示对应 Term 或状态占位；SFTP 面板改为按当前活动记录显示（切换/关闭/重连时清理或重载）；状态栏主机/连接/目录随记录更新；退出确认统计 Pending/Authenticating/Connected/Reconnecting（有活动任务）或按既有“活动/连接中/待认证”口径。
- 测试：布局（含高度不足隐藏）、chip 渲染/颜色/截断、点击切换/关闭、`1-9`/`w`、Pending/Failed 占位、关闭后清理。

### R4 端口转发（Local/Remote/Dynamic）
- UI：顶部新增“转发”菜单（端口转发管理…、全部启动、全部停止）或并入视图（实现选定一个并同步 README/帮助）；`PortForwardModal` 列表 + `a/e/d` + `Space/Enter` 启停 + 鼠标按钮；编辑表单字段与校验；`forwards.toml` 0600 原子保存。
- 引擎 `forward.rs`（无 UI 依赖，CLI 复用），函数接收 `Arc<Mutex<Handle<ClientHandler>>>`-like 会话句柄能力：
  - Local：绑定 `bind_addr:bind_port`；每连接 `channel_open_direct_tcpip(target_host, target_port as u32, "127.0.0.1", 0).await?.into_stream()` 与 TCP `copy_bidirectional`；每连接独立 task + 取消；错误计数/最后错误限流。
  - Dynamic：同上 + SOCKS5 服务端（仅无认证；CONNECT 解析 IPv4/域名/IPv6；BIND/UDP 返回 0x07；greeting 未含 0x00 返回 0xFF 并关闭），成功后 direct-tcpip，按结果回 0x00/0x01..0x08。
  - Remote：`handle.tcpip_forward(bind_addr, bind_port as u32).await?`（固定端口成功返回 0，端口 0 返回分配端口，记录实际监听端口）；`ClientHandler` 持 `Arc<Mutex<ForwardRegistry>>`（规则/目标映射），实现 russh 0.66.1 实际签名：
    `async fn server_channel_open_forwarded_tcpip(&mut self, channel: Channel<Msg>, connected_address: &str, connected_port: u32, originator_address: &str, originator_port: u32, reply: ChannelOpenHandle, session: &mut Session) -> Result<(), Self::Error>`：锁内 clone 匹配到的 target 后立即释放锁；匹配则 `reply.accept().await?` 并 `tokio::spawn` 用 `channel.into_stream()` 连 target 双向复制；无匹配则 `reply.reject(ChannelOpenFailure::AdministrativelyProhibited, "no matching forward", "en")`（drop reply 也会拒绝；实现时按源码签名/枚举变体核对）。停止用 `cancel_tcpip_forward(addr, port).await?` 并移除注册项。
- 规则绑定：引用 `host_id`；启动时选择“当前活动且 Live 且匹配 host_id 的会话”，否则该 host 的第一条 Live 会话，无则报“请先连接主机”。规则同一时刻最多一个实例；会话断开/关闭自动停止关联规则；自动重连/手动重连后对 `auto_start` 或重连前在运行的规则按新 Live 重启（端口被占用则置错误状态并提示）；启动失败（端口占用/远端拒绝）规则保持停止态并显示中文错误。
- 测试：SOCKS5 编解码/状态机、规则校验；集成 Local（sshd 至本地 echo TCP）、Dynamic（SOCKS5 客户端）、Remote（sshd `AllowTcpForwarding yes` 分配端口，客户端连远端端口到本地 echo，验证无匹配通道被拒绝）；端口占用、会话关闭停止、重连重启。

### R5 SFTP 实用化
- **并发与取消架构（B2）**：重构 `sftp.rs`，不再用单个串行 actor 阻塞所有操作：`SftpSession` 放入 `Arc`（方法 `&self` 并发调用；若某些方法需串行用内部单请求队列），每个上传/下载/目录操作在独立 `tokio::spawn` 任务中执行，返回 `AbortHandle`/oneshot 事件（`TransferProgress`/`TransferDone/Failed/Cancelled` 带 `task_id, session_id, sftp_gen`）。传输循环 32 KiB 分块并在每块间 `select!` 取消信号；取消时 abort 任务，在后台限时 2s 内尝试 `file.close().await`（`File::close` 消耗 self，失败忽略），随后递增 `sftp_gen`、丢弃旧 `SftpSession`、在原 SSH handle 上 `open_sftp` 重建（旧 gen 事件丢弃），确保会话可继续使用。
- **临时文件原子替换**：上传先写到远端同目录临时名（如 `.<name>.wtui-tmp.<rand>`），完成后用 `posix_rename` 原子覆盖（若服务器不支持扩展则：现有目标 rename 为备份临时名→临时文件 rename 到目标→成功后删备份，失败回滚备份）；取消/失败只删除临时文件，**绝不删除/截断已存在的原目标文件**。下载类似：写本地同目录 `.<name>.wtui-part.<rand>`（mode 0600/沿用 umask 规则），成功后本地 `rename` 原子替换（已有目标在确认覆盖后替换）；取消/失败只删临时文件。递归上传/下载逐文件执行同样规则，不跟随符号链接（本地用 `symlink_metadata`，远端 `FileType::Symlink` 跳过），深度上限 32。
- 任务生命周期：`TransferTask` 存 App（按 `session_id + task_id`）；每会话单任务串行队列，取消当前后自动推进/清空；会话关闭/重连/退出自动取消并清理临时文件；进度事件驱动显示（SFTP 面板底部/状态栏：方向、文件名、字节进度百分比、`Esc 取消`）。`Esc` 取消仅在焦点 SFTP 且有活动传输时生效（返回取消而非发送 ESC）；终端模式下 Esc 语义不变；无传输时 SFTP 焦点 Esc 维持原行为（发送原始 ESC）。
- 覆盖确认：操作前预扫描目标存在冲突（批量先列出/统计），弹确认框“覆盖 <n> 个已存在文件？”，选项 覆盖/全部覆盖/跳过/取消（Enter/y 覆盖、Esc/n 取消、a 全部覆盖、s 全部跳过，鼠标按钮），记住本次“全部”选择；覆盖确认期间传输处于待确认状态，切换会话/关闭会话取消该任务；重命名单文件同样确认。
- 本地浏览器 `LocalBrowserModal`：上传时选用本地文件或目录（目录递归上传），列表导航 `j/k/g/G/Enter`（目录进入/文件或目录选中）、`Backspace/.` 上级、隐藏文件开关、路径输入栏可键入绝对/`~` 路径、可选 `/` 过滤；起始目录 `download_dir` 若不存在回退 `$HOME` 并提示；错误中文显示。下载默认到 `download_dir`（不存在则创建或报错提示，启动时保证存在/回退）。
- 长列表滚动组件：统一垂直滚动窗口（选中项保持可见、显示 `位置/总数`），覆盖 SFTP 列表、凭据管理/凭据选择/主机选择/会话选择等；鼠标行点击按可见窗口映射。
- 测试：临时文件原子替换/取消不破坏既有目标、重建 SFTP 后继续操作、递归/符号链接跳过/深度上限、覆盖策略与全部覆盖记忆、任务队列取消推进、会话断开自动取消；集成上传下载/目录递归/取消大文件；ui/鼠标本地浏览器/进度/滚动列表。

### R6 终端回滚搜索
- 入口：命令模式焦点终端 `f`（绑定表/帮助/提示栏同步；SFTP 焦点 `f` 仍是刷新），菜单“视图→搜索回滚”。底部搜索输入栏 `搜索: `，单行查询（不支持跨行），输入实时增量搜索，从最底（最新）向上定位第一个匹配；`Enter` 进入导航态，`n`/`N` 循环下一/上一个，`Esc` 退出清除高亮（保留滚动位置）；无匹配提示。
- 实现（`src/search.rs`）：扫描网格全历史（scrollback grid + 当前屏幕；alt screen 只扫当前屏幕无历史），行坐标用 alacritty 网格 `Line`（含负值历史行），对每行生成纯文本（宽字符占位格跳过/记录列映射）做大小写不敏感子串匹配，返回 `(line, col_start, col_end)`；查到匹配后把目标行滚动到视口（`line + display_offset` 映射视口行）；高亮绘制在视口行对应列区间（反色/黄底），查询修改/清除/退出时使全部行 damage 失效强制重绘；选中当前匹配（第 1 高亮区分）。不依赖不存在的 alacritty search feature。
- 守卫：仅命令模式焦点终端；终端模式 `f` 照常发给远端（`?` 帮助生成包含 `f 搜索回滚`），冲突测试更新。
- 测试：行匹配（大小写、多匹配、宽字符、超长行、空查询、alt screen）、滚动定位、状态/按键转换、ui 高亮与清除重绘。

### R7 凭据 / 配置维护
- **主机密钥变更确认**：`HostKeyMismatch { session_id, attempt, role, host, port, expected, actual }` 进入 App 弹确认框（标注目标/跳板机名称、旧/新指纹，`Enter/y` 信任并更新 known_hosts，`Esc/n` 取消置 Failed/Disconnected）；确认时校验当前 known_hosts 仍为 expected（并发变更则提示过期取消），更新后**仅自动重连一次**并带 `attempt` 新值，若再次 mismatch 不再弹循环确认而报错误（每 attempt 最多一次信任更新）；跳板 mismatch 更新跳板条目后重建整条链路。
- **修改主密码**：菜单“主机→修改主密码…”；输入旧密码+新密码+确认（掩码，新密码非空/长度规则与现有解锁一致）；旧密码校验→新 Argon2id 加密写同目录临时文件 0600→fsync/原子 rename；成功后旧 vault 轮换为 `vault.bin.bak`（0600，每次覆盖旧 bak）；任何失败清理临时文件且原 vault 不变。测试：旧密码失败/新密码成功/错误旧密码不改文件/备份权限与轮换。
- **空闲自动锁定**：`vault_auto_lock_secs>0`：基于可注入时钟记录最后用户输入（任意按键/鼠标/文本编辑）；超时清空内存中的 vault 解密条目、临时凭据副本（Zeroizing drop）并置锁定状态，显示锁定模态框要求主密码解锁；活 SSH 会话保持（已发送的密码不在 UI/传输层保留副本；`SessionCreds` 中秘密也清零并标记不可自动重连，重连时重新提示）；锁定期间到达的 `CredentialRequest` 留在队列等待解锁后显示（或提示需先解锁）；凭证管理/选择/修改密码等先要求解锁。测试时钟抽象：到时锁定、输入重置、解锁恢复、排队请求。
- **加密导出/导入（B3）**：容器 `WTEX1`：magic/版本 + Argon2id 参数与 salt + ChaCha20-Poly1305 nonce + 密文；内层为 JSON 定义（`ExportPayload`）：`config`（不含任何密码，含 hosts/known_hosts/general/keybindings/snippets）、`credentials: Vec<Credential>`（若启用 vault 且已解锁，**明文凭据条目仅存在于已解锁内存并在外层 AEAD 内加密写出**，不落明文临时文件）、`forwards: Vec<PortForwardConfig>`。导出需要已解锁 vault（`--no-vault` 时仅导出不含 credentials 的配置并明确提示）；导出密码掩码输入，输出文件 0600 直接创建/原子写。导入：读取包限制大小（如 ≤16 MiB）、Argon2 参数上限（m≤256 MiB, t≤10, p≤4）防内存 DoS；输入导出密码解密校验；需要当前 vault 解锁（或提示输入当前主密码解锁）；合并策略：凭据按 id（新 id 新增、已存在 id 覆盖），确保名称唯一：导入条目名称与不同 id 的现有条目冲突时重命名为 `原名 (imported N)`；主机按 id 覆盖/新增，保留 id 引用；校验 `credential_ref`/`key_passphrase_ref`/`proxy_auth_ref`/`proxy_jump`，悬空引用清除并在摘要报告；forwards 按 rule id 覆盖/新增，host_id 不存在则跳过并报告；全部先写临时文件 0600（config/vault/forwards），确认成功后备份旧文件为 `.bak` 并原子 rename；任一步失败回滚清理。弹确认框先显示汇总（新增/覆盖/跳过数量）。测试：往返后引用完整可用、冲突重命名与引用映射、错误密码、篡改、超限 Argon2 拒绝、原子失败回滚、无 vault 导出。
- **列表滚动**：并入 R5 通用滚动组件，覆盖凭证管理/凭据选择/主机选择等（含鼠标映射）。测试。
- **引用计数**：`credential_ref_count` 统计 `credential_ref + key_passphrase_ref + proxy_auth_ref`；删除阻止文案含引用数；凭证编辑器展示代理引用。

### R8 自定义按键绑定 + 快捷命令片段
- 按键：见 S0-5 统一匹配 + `KeyOverrides`。`AppConfig.keybindings: BTreeMap<String,String>`；IntentId 稳定英文名列表写入 README 与 `?` 帮助（如 `help, quit, toggle_sidebar, toggle_sftp, reconnect, disconnect, import_ssh_config, manage_credentials, new_host, edit_host, delete_host, set_password, set_key_passphrase, next_session, prev_session, focus_next, focus_prev, enter_terminal, search_scrollback, open_url, send_snippet, close_session, filter, ...`）；覆盖仅允许命令模式无修饰/Shift 字母键；非法键名/未知 intent/不可覆盖 intent/冲突 → 启动或保存时报中文 Error 并忽略该条（其余生效）；提示栏/帮助显示覆盖后的键。测试覆盖：`R`/`r`、`shift+r`、旧 scrollback 键语义更新、覆盖生效、冲突拒绝、提示栏帮助一致。
- 片段：`[[snippets]]`（`name` 非空唯一、`payload` 不含 NUL、`send_newline` 默认 true）；命令模式 `S` 或菜单“会话→快捷命令片段…”打开列表（`a/e/d` 弹窗编辑并保存 config，滚动组件）；`Enter` 对当前 Live 会话发送：远端开启 bracketed paste 时先发 `encode_paste(payload)`（`ESC[200~ payload ESC[201~`），再单独发送 `\r`（若 send_newline）；未开启时发 `payload` + `\r`；无 Live 会话提示“请先连接到一个主机”。测试：编码顺序单测、CRUD/持久化、发送/无会话、ui/mouse。

### R10 WindTerm 导入（gated）
- 待主人提供脱敏真实样本后校准格式；先交付 `src/windterm.rs` 容错解析（JSON 输入，缺失/类型异常/未知字段容错并警告，输入大小上限）+ CLI `wtui import windterm <dir>`：仅导入主机（name/host/port/user/认证方式/私钥路径），**绝不导入或解密密码/口令**（摘要报告跳过 N 条并提示在 wtui 绑定凭证），按 host+port+user 去重，原子保存 config，原文件不动，不打印敏感字段。测试合成夹具（正常/缺字段/类型异常/重复/未知字段/敏感字段不落盘）。README 标注基于合成格式待真实样本校准。

### R11 终端 URL 识别与打开
- `url.rs` 识别 `http:// https:// ssh:// sftp:// mailto:` 正则，清理尾部标点/括号与 ANSI/控制字符，去重按行；命令模式 `o`（绑定表）打开当前视口 URL：1 个直接打开，多个弹列表选择；终端区域 Ctrl+左键：在鼠标按下记录命中 URL，若鼠标释放前未拖动（与现有拖选区分）则打开；打开用 `Command::new(opener)`（macOS `open`，Linux `xdg-open`，测试用 `WTUI_OPENER` 环境变量注入 fake opener）参数数组不经过 shell；失败（spawn 错误/非零）→复制到剪贴板并状态栏提示复制成功或失败原因；状态栏文本清理控制字符。测试：识别/清理/去重/列表、命中判定不破坏拖选、命令构造/回退剪贴板。

### R12 滚轮手势合并、滚动速度、响铃（B10）
- `WheelReducer` 纯逻辑（`src/app.rs` 或 input 模块）：在同一次手势内合并同方向滚轮累计步数，`wheel_gesture_quiet_ms` 静默或任意按键/鼠标按下结束手势；每 tick 应用累计步数 × `wheel_scroll_lines`（单批上限 12 步），反向立即另起手势；模态/列表兼容（滚轮上下移动列表）；配置校验 `wheel_scroll_lines 1..=50`、`wheel_gesture_quiet_ms 0..=1000`；保留 PgUp/PgDn/Alt+↑↓ 本地回滚行为。
- 响铃：本地新类型 `pub struct BellListener { flag: Arc<AtomicBool> }`（在 `term.rs` 本地定义）实现 `alacritty_terminal::event::EventListener`，`send_event(Event::Bell)` 置位；`Term<BellListener>`，每会话独立 flag；App 消费后清除并状态栏 Info 显示“🔔 响铃”（1 秒节流），`bell_enabled=false` 时仍消费但不显示；不发声。测试 reducer 时间/方向/打断、配置校验、BellListener 置位/节流。

### R13 主机分组/标签/收藏与排序、过滤增强
- `HostConfig` 字段见 2.1（`PartialEq` 忽略 `last_connected_at`）；`general.host_sort = manual|name|recent`：侧栏维护 `visible_hosts: Vec<usize>` 视图索引（收藏置顶→按 sort 排序，manual 保持配置顺序；recent 按 `last_connected_at` 降序），所有键盘/鼠标/过滤/编辑/删除/连接/选中通过视图→原始索引映射；删除/排序变化后按 host id 保持当前选中并 clamp；连接 Ready 更新 `last_connected_at` 与 known_hosts 合并保存；渲染收藏前缀 `★`、可选标签/分组（保证宽度截断）。
- 过滤语法明确：对输入 `trim()`；按空白分词；若**存在任意**已知前缀 token（`group:`、`tag:`、`is:`）则 AND 语义：前缀 token 过滤对应字段（`is:fav` 仅收藏，值不区分大小写；空值 token 忽略/视为无约束），普通 token 对 name/host/username/note/group/tags 做不区分大小写子串；若**没有任何**前缀 token → 保持旧行为：整个 trim 后字符串做不区分大小写子串（保留含空格搜索兼容）。匹配函数单测覆盖旧行为、前缀、组合、空值、无匹配。`host_sort` 切换保留当前选中主机。
- 编辑器字段：分组、标签（逗号分隔 trim 去空去重）、收藏开关；`HostDraft` 往返测试；旧配置顺序不变。

### R9 CLI 非交互模式（B9）
- clap：全局 `--config --vault --no-vault --verbose` 可置于子命令前后；无子命令=现有 TUI 行为不变（`wtui --config x` 可用）。vault 解锁延迟到真正需要秘密的子命令（`hosts list` 不解锁）。
- 子命令与契约：
  - `wtui hosts list`：表格/文本列出 id、name、host:port、user、认证方式（不输出秘密），退出码 0。
  - `wtui exec <host> [--timeout <secs>] [--request-pty] [--] <command...>`：host 匹配 id、唯一名称或 host 地址（多匹配报错）；`command...` 各参数以单个空格拼接成一条远端命令字符串（README 说明需自行保证引号/用 `bash -lc '...'` 单参数传）；默认无 PTY 用 `exec(false)`，`Data`→stdout、`ExtendedData(ext=1)`→stderr（其他 ext 也写 stderr 并注明）、退出状态 `ExitStatus` 退出码原样透传，收到信号映射 `128+signal`（无 exit-status 则 255）；`--request-pty` 申请 PTY 合并输出；`--timeout` 总执行超时，超时退出码 124。
  - `wtui cp [--force] <host>:<remote> <local>` / `<local> <host>:<remote>`：目录递归（同 R5 规则）、临时文件原子替换、进度/错误写 stderr、目标已存在且无 `--force` 报错退出码 125。
  - `wtui forward <host> (-L [bind:]port:target_host:target_port | -D [bind:]port | -R [bind:]port:target_host:target_port)`：前台运行，stderr 打印监听状态，Ctrl+C（tokio `signal::ctrl_c`）停止本地监听并调用 `cancel_tcpip_forward`，等待任务有界退出，退出码 0。
  - `wtui import windterm <dir>`：见 R10。
- 凭据与解锁：主密码来源优先级 `WTUI_MASTER_PASSWORD` 环境变量 → `--password-stdin`（stdin 读一行，仅用于主密码）→ TTY 关闭回显交互提示；都不行则报错。代理密码单独来源 `WTUI_PROXY_PASSWORD` → TTY 提示（不使用 `--password-stdin` 同一流）；`--proxy` URL userinfo 仅在内存拆分（Zeroizing），拒绝写入配置/日志。绝不接受 argv 明文密码。仅用主机绑定凭证（`credential_ref` 提供密码；`key_passphrase_ref` 提供私钥口令）或私钥认证（`--identity <path>` 覆盖私钥路径并优先 key）；密码认证无 `credential_ref` 时报错退出码 125 并提示在 wtui 中为主机绑定凭证（不引入 `--ask-pass`）。`KeyOrPassword` 先试密钥（含口令），失败再尝试绑定密码（若有），均无则报错。
- 退出码契约（README 单列）：远端命令码 0..=255 原样透传；本地用法/配置/认证/连接前错误 = 125；本地/执行超时 = 124（远端恰好返回 124/125 时与本地码同值，stderr 以 `wtui: ` 前缀区分，README 写明）；信号 = 128+signal；无退出状态 = 255。
- 实现复用 `ssh::connect_over_stream` + 无头 `CredentialProvider`、`forward.rs`、`transfer.rs`；不启动 crossterm/事件循环；测试无 TTY 不挂起。测试：临时 sshd exec（stdout/stderr/退出码/远端失败码/超时 124/无凭证 125/--request-pty）、cp（文件/目录/--force/临时替换）、forward -L 回显与 Ctrl+C 清理、forward -R/-D、hosts list 不解锁、认证失败码、import windterm 合成、参数解析。

### R15 macOS 真机验证清单
- `docs/MACOS_TEST_CHECKLIST.md`：Homebrew 安装/默认路径 `~/.config/windterm-tui`、Cmd+C/V 与 Ctrl+Shift+C/V、pbcopy/pbpaste、Terminal.app/iTerm2 右键与 Ctrl+左键、拖选、窗口 resize、菜单/会话栏点击、中文输入、SSH 代理/转发/SFTP/CLI 冒烟等步骤与预期；TEST_REPORT 标“待真机验证”，不阻塞 Linux 自动验收。

## 4. 实施阶段（修订）
- **阶段 0**：S0-1 路径 → S0-2/S0-3/S0-4 会话记录/结构化事件/known_hosts/连接核心拆分 → S0-5 按键统一/覆盖基础 → S0-6 夹具。可拆 2–4 commit；验收含受影响测试迁移与 README/pty_smoke 路径更新。
- **阶段 1**：R1 ProxyJump（含导入）→ R14 代理（含引用计数）→ R2 保活/重连/凭据队列 → R3 会话栏。每项独立 commit+测试；R2/R3 依赖阶段 0 记录模型。
- **阶段 2**：R4（先 SOCKS5/引擎/测试，再 russh handler/remote/集成，再 UI）→ R5（先 sftp 并发/临时文件/取消引擎+测试，再本地浏览器/覆盖/滚动 UI）。
- **阶段 3**：R6 搜索 → R12 滚轮/BellListener → R11 URL。
- **阶段 4**：R7（主机密钥确认、主密码、自动锁定、导出导入、列表滚动随 R5 组件）→ R8 自定义键/片段 → R13 分组/排序/过滤 → R10（样本到达校准，否则合成夹具+标注）。
- **阶段 5**：R9 CLI → R15 清单 → 全量测试/冒烟/clippy/fmt/release → 最终方案与实现差异写入 `docs/ROADMAP.md`，更新 README、docs/TEST_REPORT.md。
每阶段结束我复核测试；若实现中发现库行为与方案不符，先修订本方案并记录差异再继续。

## 5. 安全/兼容/验收清单
- 秘密只在内存 Zeroizing / vault / 导出包外层 AEAD 内；配置和 forwards.toml 无任何密码；临时文件/bak 0600 原子替换；错误/日志脱敏；测试随机密码不打印，临时用户/目录清理。
- 旧配置/旧 vault/known_hosts 兼容；不破坏现有按键、鼠标、统一状态栏、提示栏、`?` 帮助、模态框点击、中文文案；每个新键/模态进绑定表/帮助/提示栏与测试。
- 最小验收门槛（对应复审报告 §5）：会话记录/取消/凭据排队/跳板 TOFU 测试；按键 `R`/`r`/`shift+r`/覆盖冲突/帮助提示一致；SFTP 取消不破坏原目标且重建后可用；代理引用计数/拒绝 userinfo/407/优先级/脱敏；R4 russh 实签名 remote forward 集成/无匹配拒绝；R7 导出导入引用完整/错误密码/篡改/Argon2 上限/回滚/Zeroize；R9 退出码与 stdin/信号/无 TTY；路径隔离测试不写真实 HOME。

## 6. 修订记录
- v1 → v2：见上一版记录（阶段 0、代理凭据 vault、超时/keepalive、SFTP 取消、KeySpec、搜索扫描、主机密钥确认、R4 签名、R1 句柄、R3 布局、R9 契约、R10 gated、R12 Bell、R13 过滤）。
- v2 → v3（回应第二轮复审 B1–B11 及 P1/P2）：
  1. B1：新增 `SessionRecord`/`SessionId`/`SessionConn`/`attempt` 代际、会话从发起连接即创建、取消 AbortHandle、事件按 session_id+attempt 过滤、Failed/Disconnected 保留可 `R`/`w`、终端占位、SFTP/转发/传输按记录绑定。
  2. B2：SFTP 改为 `Arc<SftpSession>` 并发任务 + AbortHandle + 取消重建 `sftp_gen`；上传/下载写临时文件原子 rename，取消/失败绝不破坏原目标；Esc 取消仅 SFTP 焦点活动传输生效；任务生命周期与自动推进明确。
  3. B3：导出包改为外层 AEAD 内放明文凭据条目（需已解锁 vault，内存组装）；定义 id 优先合并、名称冲突重命名、悬空引用清理、forwards 跳过、Argon2 参数上限、临时文件 0600 原子提交与回滚；无 vault 导出明确。
  4. B4：统一唯一 KeyChord/KeySpec 匹配规则（大小写敏感、shift 规范化、修饰键精确、旧回滚键文档更新）、覆盖限制与冲突定义、IntentId 稳定名、顶层配置位置。
  5. B5：改用 russh 实际 `server_channel_open_forwarded_tcpip` 签名与 `reply.accept/reject`；registry 锁内 clone 后 spawn；Dynamic SOCKS5 仅无认证明确化；规则绑定当前活动 Live 会话与重连重启规则。
  6. B6：`HostKeyAccepted` 事件带 role/指纹持久化（跳板/目标各自条目）、指纹经 shared state 回传与失败分类、`Closed`/`Disconnected` 统一单次、Active close 标记与迟到事件丢弃、确认更新后仅重连一次。
  7. B7：凭据请求队列（session_id+role+kind）与取消；初始连接/自动重连凭据边界明确；keepalive_max 语义与 inactivity_timeout 显式值写明；Failed 记录可 `R`；可取消重连定时器与 SFTP/转发/Term 处理。
  8. B8：proxy_auth_ref 纳入引用计数/删除阻止/展示/导入导出校验；CLI userinfo 仅内存拆分；代理密码独立来源；代理按跳选择规则与忽略警告；socks5/socks5h 均远端解析；HTTP CONNECT 上限/超时/脱敏。
  9. B9：CLI 退出码契约（远端透传 0..=255、本地错误 125、超时 124、stderr 前缀区分）、删除 `--ask-pass` 未决项、stdin/env 来源分离、exec 参数拼接与 ExtendedData/信号规则、forward Ctrl+C 清理、import windterm 子命令。
  10. B10：本地 `BellListener` newtype 实现 EventListener（非 Arc 直接实现）。
  11. B11：跨平台路径规则明确（不直接用 dirs::config_dir，macOS 也 `~/.config`；XDG/HOME/--config 派生/--vault 覆盖/无 HOME 报错；更新打包文档与测试隔离）。
  12. P2：端口分配重试、随机测试用户名与清理、ssh_config 多模式/别名/不覆盖已有、keepalive 语义说明、配置字段集中列表与校验、SFTP 回退/覆盖批处理、搜索坐标/damage/alt screen、URL Ctrl+左键与拖选区分/opener 注入、过滤语法精确化、TOML 顶层示例、HostConfig PartialEq、R10 CLI 列表、0600 forwards.toml、受影响测试迁移与阶段验收记录。

## 7. v3.1 修订（回应第三轮复审 `/tmp/wtui-review-v3.md` 的 6 项阻塞点与实现注意项；本节优先于前文冲突处）

### 7.1 B1 会话模型：Term 归属与状态展示定稿
- **Term 移出 SshSession**：`SshSession` 只含传输（`handle`、`writer`/通道、跳板句柄）；`TerminalState`（`Term<BellListener>`、selection、scroll 等）统一放入 `SessionRecord.term: TerminalState`（记录创建时就初始化空 Term）。所有 `Output{id, attempt, data}` 写入该记录 `term`。关闭/断开/失败不销毁 term，历史保留只读；自动/手动重连成功时清空 term（新 Term）并同步窗口尺寸。
- **展示规则**：任意状态都绘制 `record.term`；`Pending/Authenticating/Reconnecting` 且 term 为空时显示居中占位文字（正在连接…/等待认证…/重连中…（第 n 次）），有历史时保留内容并在状态栏显示状态；`Disconnected` 保留内容（只读），状态栏显示“已断开（<原因>）”；`Failed` 保留内容（若为空显示居中错误占位）并显示 `last_error` 与 `R 重试` 提示；`Connected` 正常交互。SFTP/转发/传输仅 `Connected`（Live）可用。
- `SshFailure` 完整枚举：`Timeout { phase }`、`Connect(String)`、`Proxy(String)`、`HostKeyMismatch { role, host, port, expected, actual }`、`Auth(String)`、`KeepaliveTimeout`、`InactivityTimeout`、`ConnectionClosed`、`Cancelled`、`Other(String)`（Display 中文脱敏；`Cancelled` 不显示为错误）。
- 状态转换：创建→Pending；开始认证/收到首跳凭据请求→Authenticating；Ready→Connected；非主动断开且满足自动重连→Reconnecting→(新 attempt) Pending/Authenticating→Connected 或 Failed；主动 `X`/`w`/退出→Cancelled/Disconnected。`cancel: Option<CancelHandle>`：Pending/Authenticating 指向连接任务（并触发 §7.7 GuardedStream 取消），Reconnecting 指向延迟重试任务，Live 指向会话读任务/事件任务；`X` 主动断开流程：置 `user_closed=true` → 有界（≤2s）`SshSession::close()` → abort 任务与 GuardedStream → 状态 Disconnected（保留 record/term）；`w` 关闭流程额外移除 record/term、取消该会话 SFTP 任务与临时文件、停止转发、clamp active。
- `CredentialAnswer { username: Option<String>, secret: Zeroizing<String> }`（username 仅 Proxy/需要时使用；密码/口令通过 `secret`）；`SessionCreds { password: Option<Zeroizing<String>>, key_passphrase: Option<Zeroizing<String>>, proxy_user: Option<String>, proxy_password: Option<Zeroizing<String>> }`（`Zeroize` on drop；锁定/关闭清零）。
- `attempt`：首次连接 `attempt=1`；每次自动或手动重连 `attempt += 1`；`auto_reconnect_max_attempts=0` 不自动重连，=1 最多自动重连 1 次；仅自动重连次数计入重试计数（手动 `R` 重置自动计数为 0）；事件/指纹/凭据请求均带 session_id+attempt，旧值丢弃。

### 7.2 B2 SFTP：运行时所有权、取消顺序与并发边界定稿
- **每会话 SFTP 运行时**：`App` 维护 `HashMap<SessionId, SftpRuntime>`；`SftpRuntime { generation: u32, session: Option<Arc<SftpSession>>, cwd, entries, selected, filter, show_hidden, queue: TransferQueue }`。切换活动会话不销毁其他会话 runtime/传输；关闭会话移除并取消其任务/临时文件；重连前取消传输、停止旧 runtime，Ready 后若 SFTP 可见则对原 cwd 重新列目录（失败回退 home）。当前 UI 的 `SftpPanel` 渲染视图由活动记录的 runtime 派生（cursor/filter 等状态保存在 runtime）；`busy` 由队列/操作状态派生，generation 变化后旧事件一律丢弃并复位 busy。
- **目录操作与传输**：同一 SFTP 连接允许目录操作与传输任务并发（`Arc<SftpSession>` 方法 `&self`），但每会话传输队列一次仅执行一个传输任务（串行）；目录导航/刷新可并发但结果带 generation 校验。取消/重建时递增 generation，旧任务全部 abort，新 `SftpSession` 通过 `ssh handle.open_sftp()` 重建，旧 `Arc` 丢弃。
- **取消顺序（所有权）**：传输任务自己拥有 `File`。取消信号由 `watch`/`AtomicBool` 发出，任务在每 32 KiB 块的 `select!` 分支内捕获：停止循环 → 同一任务内 `timeout(2s, file.close().await)`（`File::close(self)` 消耗所有权）；仅当 close 超时/取消第二次强制时由协调者 `AbortHandle::abort()`，此时 `File` 随 future drop 走 `close_nowait`。之后（无论 close 成功与否）递增 generation 丢弃旧会话并按需重建；取消/失败只删除临时文件。
- 临时文件权限：本地下载临时文件用 `OpenOptionsExt::mode(0o600)` 创建；成功后本地 rename 替换目标（目标最终权限 0600，README 写明；如需保留已有目标权限可沿用其权限，实现取“已存在目标沿用其权限、否则 0600”）。上传临时远端文件名 `.<name>.wtui-tmp.<rand>`，成功后 `posix_rename`（`Ok(true)`）原子替换；`Ok(false)`/不支持时回退“原目标→备份名、临时→目标、删备份，失败回滚”。

### 7.3 B3 导出/导入定稿
- `ExportPayload { format_version, config: AppConfig（不含运行态，全部字段已有）, credentials: Vec<ExportedCredential { id: String, credential: Credential }>, forwards: Vec<PortForwardConfig> }`（id 即 vault `BTreeMap` key；保留全部 id 供合并/引用映射）；内层 JSON 仅存在于已解锁内存，外层 `WTEX1` AEAD（Argon2id + ChaCha20-Poly1305）加密写文件 0600。
- 合并策略（导入前确认框展示数量汇总）：
  - credentials：按 **id** 新增/覆盖；名称唯一冲突（不同 id 同名）时导入条目标记为 `原名 (imported N)`（N 最小可用）并保持 id 不变；所有 host 引用按 id 不变。
  - hosts：按 id 新增/覆盖（覆盖前统计）；对每个导入主机校验 `credential_ref`/`key_passphrase_ref`/`proxy_auth_ref` 存在（不存在则清空并报告）、`proxy_jump` 指向存在主机且无环（否则清空并报告）。
  - forwards：按 rule id 新增/覆盖；`host_id` 不存在则跳过并报告。
  - config 子字段：`general` 逐字段合并（导出包中的值覆盖本地同名字段；`session_bar` 等纯 UI 运行态字段亦按导出值，但确认框注明）；`known_hosts` 按键合并（冲突以导入包指纹为准并报告覆盖条数）；`keybindings` 整体替换；`snippets` 整体替换；`hosts` 如上。导入不改写本地不允许的旧字段兼容逻辑。
  - vault 状态约束：导入包含 credentials 的包要求本地启用 vault 且已解锁（否则报错中止，提示先解锁/启用 vault）；不含 credentials 的配置包可在 `--no-vault` 导入（仅 config/forwards）；`--no-vault` 导出不写 credentials 字段并在摘要/确认框中明确。
  - 原子提交：先写临时 `config.toml.tmp`/`vault.bin.tmp`/`forwards.toml.tmp` 0600 并 fsync → 复制现有文件为 `.bak`（0600；不存在则跳过）→ 逐个原子 rename；失败回滚已替换文件并清理临时文件。

### 7.4 B4 按键匹配最终规则与迁移
- `effective_upper(event)`：`Char('A'..='Z')` 或（`Char('a'..='z')` 且 modifiers 含 SHIFT）；`effective_lower` 反之（小写字母且无 SHIFT）。匹配规则：
  - 字母 spec：大写首字母（含 `shift+r` 规范化）仅匹配 `effective_upper` 为真的事件；小写仅匹配 `effective_lower`；事件 Char('A') 不带 SHIFT 也视为 uppercase；非 Shift 修饰键（CTRL/ALT/SUPER）必须精确相等。
  - 非字母 spec（符号/数字/功能键）：事件最终字符（或 KeyCode）精确相等，忽略 SHIFT 位；非 Shift 修饰键精确相等。
  - 统一函数放在 `src/keybind.rs`，`keymap.rs`、`clipboard_action`、回滚键全部调用同一实现。补 4×2 真值表测试（spec `r`/`R`/`shift+r` × event `Char('r')`/`Char('R')`/`Char('r')+SHIFT`/`Char('R')+SHIFT`）。
- 静态绑定迁移：`keymap.rs` 大写单键改由规范构造函数生成（uppercase chord，带 shift 语义）；`Ctrl+Shift+C/V` 规范为 `Char('C')/Char('V') + CONTROL|SHIFT`，`clipboard_action` 使用统一 matcher 并测两种终端形态（大写+CTRL+SHIFT、小写+CTRL+SHIFT）。
- 兼容说明：按键字母大小写敏感为有意变更（README 升级说明/CHANGELOG 记录；旧 `scrollback_keys` 中的大写字母按 Shift 大写键解释，修饰键名仍不区分大小写）；`keybind` 旧大小写测试改为新语义测试。

### 7.5 B5 russh 转发回调定稿
- 示例修正：
```rust
async fn server_channel_open_forwarded_tcpip(&mut self, channel: Channel<Msg>, connected_address: &str, connected_port: u32, originator_address: &str, originator_port: u32, reply: ChannelOpenHandle, session: &mut Session) -> Result<(), Self::Error> {
    let target = { self.registry.lock().unwrap().lookup(self.session_id, connected_address, connected_port) };
    match target {
        Some((host, port)) => {
            reply.accept().await; // 返回 ()
            let stream = channel.into_stream();
            tokio::spawn(async move { bridge_stream(stream, host, port).await; });
        }
        None => { reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await; }
    }
    Ok(())
}
```
（`accept(self)->()`、`reject(self, ChannelOpenFailure)` 单参数、drop 自动拒绝；以本地 `russh-0.66.1` 源码为准实现时再核对 `ChannelOpenFailure` 导入路径。）
- 注入与地址匹配：`ClientHandler::new(shared_hostkey, registry: Arc<Mutex<ForwardRegistry>>, session_id, attempt, evt_tx)`；目标连接、跳板连接、CLI 都传入 registry（跳板用独立空 registry）；registry 按 session_id + 规则记录 `bind_addr/bind_port → (target_host, target_port)`；`connected_port` 必须等于规则监听端口，`connected_address` 规范化：空串、`0.0.0.0`、`::` 视为通配，其余按字符串精确比较（`127.0.0.1` 与 `localhost` 不互认，文档写明）；无匹配必须 reject 并消费 channel。锁内只做 clone 查找，不跨 await 持锁。

### 7.6 B8/B9 代理凭据与 CLI `--proxy` 定稿
- **彻底禁止 userinfo**：配置 `proxy_url`、`general.ssh_proxy`、CLI `--proxy` 的值含 `@`/userinfo 一律报错（不拆分）；全局“秘密不进 argv”约束保持不变。代理认证来源：主机 `proxy_auth_ref` 优先，其次新增 `[general].ssh_proxy_auth_ref`（引用命名凭证），均纳入引用计数/删除阻止/展示/导出校验；无 ref 时交互式（TUI/CLI TTY）提示 `role=Proxy` 同时输入 **用户名+密码**（不自动保存，存 `SessionCreds` 内存供本次会话/重连由用户确认的重试使用；407/SOCKS5 认证失败每个 attempt 最多交互重试 1 次，再失败报 `SshFailure::Proxy` 不循环）；CLI 非交互来源 `WTUI_PROXY_USER`/`WTUI_PROXY_PASSWORD` 环境变量（或 TTY 提示），缺失则退出码 125。
- CLI `--proxy <url>` 选项：全局选项（可置于子命令后），仅作用于“直接拨号的那一跳”，覆盖该跳的 host `proxy_url`/`general.ssh_proxy`；ProxyJump 场景下覆盖跳板机的代理（目标经跳板，不使用目标 `proxy_url`）；不含 userinfo。优先级：`--proxy` > 该跳 host `proxy_url` > `general.ssh_proxy` > 直连。README/帮助写明。
- 其余 CLI 注意：`Cargo.toml` tokio 增加 `"signal"` feature；`russh::Sig::Custom(name)` 已知信号名映射 128+n，未知/无退出状态 → 255（README 写明）；私钥带口令且 `key_passphrase_ref` 缺失/无 `--identity` 时退出码 125 中文错误不挂起。

### 7.7 第三轮新增实现注意项（非阻塞但写入验收）
- **russh 内部会话任务不可 abort/超时后仍持有流**：`connect_over_stream` 把传入的 `TcpStream`/代理 `TcpStream`/跳板 `ChannelStream` 包一层本地 `GuardedStream`（实现 AsyncRead/AsyncWrite），持有 `Arc<CancelFlag>` 与可选 `Instant deadline`；每 poll 读写前检查取消/超时，触发后返回 `io::ErrorKind::TimedOut/Interrupted` 并 shutdown 底层流，使 russh spawn 的内部任务退出。`tokio::time::timeout`/Pending 取消都置该 flag；各阶段 deadline 写入 flag。测试：accept TCP 但永不回 SSH banner 的服务器，超时/取消后连接被关闭、无残留任务（检查端口/任务计数）。
- **断线原因通路**：`ClientHandler` 持 `session_id/attempt/evt_tx` 并实现 `disconnected(reason)`：`DisconnectReason::Error(Error::KeepaliveTimeout)`→`KeepaliveTimeout`、`InactivityTimeout`→`InactivityTimeout`、`ReceivedDisconnect`/IO→`ConnectionClosed`/`Other` 等映射为 `SshFailure` 发内部事件；记录 `user_closed` 时忽略为主动关闭；会话任务合并 reader EOF 与 handler 事件，用 `Once` 保证每个 attempt 只发一次终态 `Disconnected`。`Handle` 无 join await 不再依赖。
- **R3 退出确认口径**：统计 `Pending/Authenticating/Connected/Reconnecting` 记录（`Disconnected/Failed` 不计），文档写明。
- **R7 改主密码顺序**：写新临时文件 0600 → fsync → 复制/硬链旧 vault 为 `vault.bin.bak`（0600，覆盖旧 bak）→ 原子 rename 新文件覆盖 → fsync 目录；失败清理临时文件且原 vault 不变。
- **R7 自动锁定**：锁定瞬间关闭/隐藏已打开的凭据选择/凭证编辑/密码输入模态框（丢弃其凭据请求或重新排队），锁定期间到达的 `CredentialRequest` 留在队列、解锁后依次显示（二选一已定为“留队列等待解锁”）；`SessionCreds` 全部 zeroize 并标记重连需重新提示。
- **R7 导出覆盖已有文件**：若目标路径已存在先弹确认框覆盖；导出临时文件/`bak` 失败清理。
- **R13 细则**：`group:` 值精确匹配（不区分大小写），`tag:` 任一标签精确匹配，普通 token 保留对 `effective_username`（凭证用户名）的匹配兼容；`host_sort=name` 按不区分大小写名称排序、同序保持原顺序，`recent` 按时间降序、相同时间保持原顺序，收藏置顶后组内按当前排序；删除主机确认框中列出将被一并删除的引用该 host 的转发规则数并删除规则；SFTP 过滤保持旧整体子串行为。
- **R8 函数名**：`bracketed_paste(payload)` 加包裹、`encode_paste(payload)` 裸字节；发送片段使用 `bracketed_paste`（远端开启时）+ 单独 `\r`。
- **R11**：opener 子进程异步等待（≤2s 超时，不阻塞事件循环）。
- **R6**：高亮变化/清除走 `App.force_redraw = true` + 现有整屏渲染路径（不依赖 alacritty 私有 damage 接口）。
- **S0-1 措辞**：`--config` 路径需有非空文件名（不得以 `/` 结尾或指向目录）；`parent()` 为空/`""` 时取 `.`；`--config` 文件本身可不存在（首次启动创建）；直接读 `HOME` 环境变量，测试覆盖 `XDG_CONFIG_HOME` 未设/空串/`HOME` 缺失。
- **阶段 0 额外迁移**：`tests/common/mod.rs`（随机用户/密码清理、sshd 配置项）、`docs/TEST_REPORT.md` 更新列入阶段 0 验收。

---

## 8. 阶段 0 实现状态（2026-12-18）

阶段 0（S0-1 … S0-6）已按本方案（含 §7 v3.1 优先修订）完成实现；R1–R14 的功能 UI/逻辑未提前实现。

- **S0-1 路径规则**：删除 `src/lib.rs` 的 `/tmp` 硬编码，实现 `--config` 父目录 / `XDG_CONFIG_HOME` / `HOME` 优先级与校验，派生 `vault.bin` / `forwards.toml`；`--config` 相对路径、无父目录、尾斜杠、目录、`XDG` 空串与 `HOME` 缺失均有单测；README / 打包文档 / `scripts/pty_smoke.py` 已隔离临时目录。
- **S0-2 主机密钥持久化**：结构化 `SshEvent::HostKeyAccepted`（携带 `session_id`/`attempt`/角色/host:port/presented 指纹/Accepted|Matched）；`SshFailure` 完整枚举与中文脱敏显示；App 收到后更新 `known_hosts` 与 `last_connected_at` 并通过显式配置路径合并保存一次；`~/.ssh/config` 导入后保存；无配置路径时跳过保存。
- **S0-3 会话记录与状态机**：新增 `src/session.rs`；`TerminalState` 移出 `SshSession` 由 `SessionRecord.term` 持有；`Pending / Authenticating / Connected / Reconnecting / Disconnected / Failed` 状态、attempt 过滤、主动 `X`（≤2s 关闭 → Disconnected 保留内容）、`w` 关闭移除记录、`R` 手动重连新 attempt 清空终端；终端占位/只读与状态栏原因；连接/凭据/断开事件均携带 `session_id + attempt`，每 attempt 一次终态事件。
- **S0-4 连接核心**：拆分 `connect_direct` / `connect_over_stream` / `connect_with_options`；`GuardedStream` 同时轮询取消与 deadline 定时器并 shutdown 底层流（覆盖无 banner 与 banner 后卡 kex 的超时/取消测试）；认证凭据经 `CredentialRequest` 队列（无 300s 超时）；App 侧 `VecDeque` 一次一个模态框、取消会话丢弃请求；`CredentialAnswer` / `SessionCreds` 使用 `Zeroizing`；`GeneralConfig` 新增 `connect_timeout_secs` / `keepalive_interval_secs` / `keepalive_max_misses` 及默认值。
- **S0-5 按键匹配与覆盖基础**：`keybind.rs` 唯一匹配器（大写语义 `effective_upper/lower`、非字母忽略 Shift、修饰键名大小写不敏感）、`KeySpec` 大小写保留与 `shift+r`→大写规范化、`KeyChord`；`keymap.rs` 删除重复 `spec_matches`，迁移大写静态绑定与 `Ctrl+Shift+C/V`；新增 `IntentId` / `KeyOverrides` / `ResolvedBinding` / `resolve_bindings` / 同上下文冲突检测与单测；提示栏与帮助消费解析结果。
- **S0-6 测试夹具与验收**：`tests/common` 增加 `AllowTcpForwarding yes` / `Subsystem sftp` / 密钥权限、端口失败重试最多 5 次、随机用户名后缀 + 一次性随机密码 `TestUser`（Drop 清理）、`127.0.0.1:0` echo/TCP 辅助；现有集成/界面测试迁移到新事件模型。

**实现差异记录**

1. `GuardedStream` 取消触发使用 `ErrorKind::ConnectionAborted`（超时用 `TimedOut`）而非方案示例的 `Interrupted`：tokio `read_exact` 会自动重试 `Interrupted` 导致忙循环，改用其它错误可让 russh 内部任务立即退出并关闭 socket。
2. 阶段 0 SFTP 仍是现有单例面板（`SessionRecord` 未保留 `sftp_gen` 字段）；每会话 `SftpRuntime` 与 generation 留到 R5/§7.2。
3. 阶段 0 新增命令模式全局键 `w`（关闭当前会话、移除记录并清理）；`X` 改为断开并保留只读记录。重连恢复 SFTP 等留到 R2/R3。
4. `HostConfig.last_connected_at` 已在阶段 0 加入并参与同一次配置保存（相等比较忽略）；`GeneralConfig` 的保活字段已加入但保活/自动重连行为留到 R2。
5. `IntentId` 仅覆盖命令模式 intents；模态/菜单/终端模式 intent 无 `IntentId`、不可覆盖；`[keybindings]` 配置解析/UI 留到 R8。
6. 平台提示：`cargo check` 对 `Cargo.toml` 的 `package.homepage` 与 `repository` 重复仍有既有 manifest warning（非 clippy warning，`clippy --all-targets -- -D warnings` 通过）。

---

## 9. 阶段 1 实现记录（2026-12-18）

阶段 1 按顺序实现 R1 → R14 → R2 → R3（每项独立 commit），不含阶段 2+ 功能；完整测试报告见 `docs/TEST_REPORT.md` §15。

| 顺序 | Commit | 条目 |
| --- | --- | --- |
| 0 | `faff4ee` | 额外修复：删除 `Cargo.toml` 与 `repository` 重复的 `homepage` 字段，消除 cargo manifest 警告 |
| 1 | `dd9b358` | R1 跳板机 ProxyJump 与 `~/.ssh/config` 增强导入 |
| 2 | `552632a` | R14 HTTP/SOCKS5 代理与代理凭据管理 |
| 3 | `db61ac9` | R2 连接超时、保活映射、自动重连与凭据复用 |
| 4 | `12d3762` | R3 可见会话栏与会话管理 |

**已实现要点**

- **R1**：`HostConfig.proxy_jump` 校验/解析（自引用、缺失、循环、多跳中文错误）；主机编辑器“跳板机”字段与键盘/鼠标选择框；`JumpConnect`/`JumpHandle`、`direct-tcpip` 通道、跳板与目标共用连接核心、`role=Jump` 凭据请求标题“跳板机 <name>”；跳板句柄随会话存活、失败/关闭/重连清理；两跳各自按 `host:port` TOFU 持久化，跳板指纹不匹配带角色与名称；`~/.ssh/config` 支持 Host 多模式/通配符、HostName/Port/User/IdentityFile/ProxyJump/ProxyCommand，单跳 `user@host[:port]`/别名解析/`none`，按 host+port+user 创建或复用跳板机（`AuthKind::KeyOrPassword`），不覆盖已有 `proxy_jump`，跳过并报告多跳/嵌套/ProxyCommand，导入保存配置。
- **R14**：`src/proxy.rs` 严格解析 `http://`（默认 80）/`socks5://` 与 `socks5h://`（默认 1080，域名远端解析），IPv6 `[::]`，任何 `@`/userinfo 直接拒绝且不回显；HTTP CONNECT Basic、16 KiB 响应头上限、非 200 中文错误、407 结构化认证；SOCKS5 无认证/用户名密码子协商与中文 reply code；`proxy_url`/`proxy_auth_ref`、`general.ssh_proxy`/`ssh_proxy_auth_ref`，引用计数/删除阻止/凭证管理展示/保存校验；按跳解析“主机 proxy_url > general.ssh_proxy > 直连”和“主机 proxy_auth_ref > general.ssh_proxy_auth_ref”；无 ref 时 `role=Proxy` 交互模态框同时输入用户名+密码，仅存 `SessionCreds`，每 attempt 最多交互重试 1 次；ProxyJump 仅跳板机走代理，目标 `proxy_url` 忽略并警告；秘密/URL 不进入日志、错误、状态栏、配置。
- **R2**：`connect_timeout_secs` 仅覆盖 TCP/代理/握手，不限制凭据等待；keepalive 映射（`interval=0` 关闭并使用 600s 空闲超时；开启按 russh `alive_timeouts > keepalive_max`，README 写明 N 即第 N+1 次）；`KeepaliveTimeout`/`InactivityTimeout` 经 `ClientHandler::disconnected` 映射；`auto_reconnect`/`auto_reconnect_max_attempts`（0 关，1 最多一次），不可重试分类，2 秒可取消定时器、`Reconnecting`、同 SessionId attempt+1、空终端占位、耗尽 `Failed` 保留最后错误；`X`/`w`/退出不自动重连；手动 `R` 重置自动计数；自动重连仅复用 `SessionCreds`，缺失时重新提示凭据，不静默加载未选择过的 vault 密码；SFTP 重载与转发重启空钩子。
- **R3**：`GeneralConfig.session_bar` 默认 true；会话栏在菜单条下方 1 行、无记录/关闭/<8 行隐藏；chip 按状态颜色/符号、活动高亮、宽度不足保证活动 chip 可见并截断 `…`；`Layout.session_chips`（chip/关闭 `✕`）resize 重算；鼠标点击 chip 切换（含非 Live 占位）、`✕`/右键“关闭会话”= `w`；命令模式 `1`–`9`（keymap/help/keybar，`select_session` IntentId）与 `[`/`]`，终端模式数字发远端；`w` 对 Pending/Authenticating/Connected/Reconnecting 确认、Failed/Disconnected 直接移除，确认后清理记录/终端/任务/凭据请求/SFTP 单例并 clamp active；SFTP 仅活动 Live 可用（非 Live 隐藏/禁用、焦点回终端，返回 Live 重载）；状态栏主机/状态/目录跟随活动记录；Session 菜单加“关闭会话”；退出确认统计 Pending/Authenticating/Connected/Reconnecting。

**实现差异 / 遗留（详见 `docs/TEST_REPORT.md` §15.5）**

1. `--proxy` 全局 CLI 选项按路线图留到 R9；当前仅通过 `host.proxy_url` / `general.ssh_proxy` 配置。
2. ProxyJump 仅支持单跳；多跳/嵌套/`ProxyCommand` 在导入时跳过并报告。`HostKeyMismatch` 增加 `name: Option<String>`（跳板不匹配显示名称）；主机编辑器新增跳板机、代理 URL、代理凭证字段（共 11 字段）。
3. HTTP 代理仅 CONNECT + Basic（响应头上限 16 KiB）；`socks5://` 与 `socks5h://` 均由代理远端解析域名；交互代理认证每 attempt 最多 1 次，不持久化代理凭据。
4. 自动重连固定 2 秒可取消延迟、无指数退避；只复用 `SessionCreds`，缺失凭据重新提示。
5. SFTP 仍为单例面板（每会话 `SftpRuntime` 属 R5）：切换清理并在返回 Live 时重载（回 home），关闭清理单例；重启转发钩子 `on_session_reconnected_hooks` 为空，等 R4 接入。
6. `Layout.session_bar: Option<Rect>`、`Layout.session_chips: Vec<SessionChipHit>`（`session_id/index/rect/close_rect`）；窄宽度时活动 chip 始终保留（可能重排到最左），其余按序截断/省略，行尾有余列时绘制 `…`。

---

## 10. 阶段 2 实现记录（2026-12-18）

阶段 2 按 R4 → R5 顺序实现（每项独立 commit 落在 master，未 push），不含阶段 3+（CLI/R9、改键/R8、凭据库/配置包/高亮/书签等）。完整测试明细见 `docs/TEST_REPORT.md` §16（R4）与 §17（R5）。

| 顺序 | Commit | 条目 |
| --- | --- | --- |
| 1 | `ed1e805` | R4 端口转发 Local / Remote / Dynamic SOCKS5（无认证）、`forwards.toml`、管理/编辑/主机选择界面与生命周期 |
| 2 | `feat(r5)` 提交（随本文件落盘） | R5 SFTP 实用增强：每会话 `SftpRuntime`、传输队列/取消重建、原子临时文件、递归上传下载、覆盖确认、本地浏览器、进度显示与通用滚动窗口 |

**已实现要点**

- **R4**：`src/forward.rs` 规则文件（缺失为空、0600 原子保存、中文校验、id 自动生成）、`ForwardRegistry`/`ForwardStats`（连接与错误计数、1s 限流）；Local 监听 + 每连接独立任务与 `watch` 取消 + `direct-tcpip` 双向复制；Dynamic 内置无认证 SOCKS5（纯函数编解码 + 状态机，0x00/0xFF、IPv4/域名/IPv6、BIND/UDP 0x07、错误映射应答码）；Remote `tcpip_forward`（固定端口/0 由远端分配）、注册表按 session+port+地址匹配（空/`0.0.0.0`/`::` 通配，其余精确）、`ClientHandler::server_channel_open_forwarded_tcpip` 接受并桥接/无匹配 `AdministrativelyProhibited` 拒绝、停止 `cancel_tcpip_forward`；绑定当前活动或该主机第一条 Connected 会话、同规则单实例、断开/关闭/退出停止、重连恢复（`auto_start` 或重连前运行）、启动失败错误态中文原因；顶部「转发」菜单与端口转发管理/编辑/主机选择模态框、键位/鼠标/提示栏/帮助；`connect_with_options_in_registry` 让目标连接注入主 registry、跳板使用独立空 registry。
- **R5**：`src/sftp.rs` 重构为 `Arc<SftpSession>` + `&self` 并发方法（保留旧 `SftpClient` 兼容）；`src/transfer.rs` 传输引擎（32KiB 分块、取消 `watch` 每块监听、同任务 2s `close` 超时/协调者强制 abort、远端 `.<name>.wtui-tmp.*` + `posix_rename`/备份回退、本地 `.<name>.wtui-part.*` + 权限 0600/保留已有目标权限 + rename、递归跳过符号链接/深度 32/逐级目录、冲突预扫描、`skip_existing`、进度回调、中文消息、`TempTracker`）；App 每会话 `SftpRuntime`（generation、队列串行与自动推进、active、pending_plan、batch_policy、scanning、rebuilding、busy 派生），切换会话保留状态与传输，关闭/断开/重连前 `stop_sftp_runtime` 取消并清理临时文件、保存 resume cwd，重连后按原 cwd 重列失败回退 home；`SftpEvent` 全事件带 session/generation 并丢弃旧 generation 事件；SFTP 焦点有活动传输时 Esc 取消（无传输保持 raw ESC、终端模式不变），取消后递增 generation/丢弃旧 Arc/重建会话/清理残留/重列/推进队列；覆盖确认模态框（覆盖/全部覆盖/跳过/全部跳过/取消，批次记忆，重命名覆盖同样确认，切换/关闭会话取消）；本地浏览器模态框（导航/过滤/隐藏/路径输入/双击/按钮/目录递归上传/符号链接拒绝/`download_dir` 缺失回退 HOME 提示）；进度/队列底部行；`src/scrolling.rs` 通用 `ScrollWindow` 应用于 SFTP 列表、侧栏、本地浏览器、凭据管理/选择、主机/跳板/转发主机选择、转发管理与帮助，标题位置总数与鼠标可见行映射；新增 keymap 上下文与帮助/提示栏/右键标签；`scripts/pty_smoke.py` 增加真实二进制 SFTP 面板 + 本地浏览器基本流程。

**实现差异 / 遗留（详见 `docs/TEST_REPORT.md` §16.4、§17.4）**

1. R4：`forwards.toml` 校验仍要求端口 1..=65535（Remote 端口 0 仅引擎支持）；Remote 注册在 `tcpip_forward` 回复后写入存在理论极短窗口；启动失败置 `Error(reason)` 非运行态；顶部「转发」菜单追加在「帮助」之后保持既有鼠标坐标。
2. R5：重命名覆盖复用传输覆盖确认模态框（跳过/取消语义适配）；取消流程在协调者内同步等待任务结束（≤约 2.6s）再重建 SFTP 以保证 generation 隔离；覆盖确认额外提供「全部跳过」按钮/`s` 键（保留 `p` 跳过当前）；模态列表一次最多 8 行，SFTP/侧栏按实际面板高度滚动；`s` 隐藏 SFTP 仅隐藏并保留 runtime/传输（`X`/断开/关闭/退出才停止并保存 resume cwd）；原 R3/R4 的 SFTP 单例切换清理测试已按每会话运行时语义更新。
3. 未实现（留后续阶段）：SFTP 并行传输/断点续传/限速、本地文件写操作、Remote 端口 0 配置入口、SOCKS5 认证转发（按方案仅无认证）、`--proxy` 与 CLI 非交互模式（R9）、`[keybindings]` 配置与界面（R8）等。

---

## 11. 阶段 3 实现记录（2026-12-18）

阶段 3 按 R6 → R12 → R11 顺序实现（每项独立 commit 落在 master，未 push），不含阶段 4+。完整测试明细见 `docs/TEST_REPORT.md` §18。

| 顺序 | Commit | 条目 |
| --- | --- | --- |
| 1 | `e50bb7c` | R6 终端回滚搜索（`src/search.rs`、底部搜索栏、网格扫描/宽字符列映射/负行坐标、高亮与导航） |
| 2 | `ecd6c6e` | R12 滚轮手势合并（`src/input.rs` `WheelReducer`）、滚动速度配置与 `BellListener` 响铃 |
| 3 | `feat(r11)` 提交（随本文件落盘） | R11 终端 URL 识别与打开（`src/url.rs`、`o`/Ctrl+左键、异步 opener 与剪贴板回退） |

**已实现要点**

- **R6**：新增 `src/search.rs` 直接扫描 `alacritty_terminal` 网格（历史 + 当前屏幕；alt screen 仅当前屏幕），行坐标使用网格 `Line`（历史为负），宽字符占位格跳过并映射到真实网格列（宽字符占两列）；不区分大小写单行子串匹配，同一行返回全部（不重叠）匹配；`SearchState` 输入/导航状态机与查询编辑（Backspace/Delete/左右/Home/End/Ctrl+U）；命令模式终端焦点 `f` 与「视图→搜索回滚」菜单打开底部 `搜索: ` 栏，实时增量定位到最靠底部（最新）匹配并滚动到视口（`line + display_offset` 映射），`Enter` 进入导航态、`n`/`N` 循环、`Esc` 退出清除高亮并保留滚动位置；搜索栏与状态栏显示 `第 k/n 个匹配` 或 `无匹配`；普通匹配黄色背景黑字，当前匹配额外反色 + 粗体；查询变化/清除/退出设置 `force_redraw` 走现有整屏重绘；SFTP 焦点 `f` 仍为刷新、终端模式 `f` 正常发给远端；帮助/提示栏/README 同步。
- **R12**：`GeneralConfig` 新增 `wheel_scroll_lines`（默认 3，1..=50）、`wheel_gesture_quiet_ms`（默认 145，0..=1000）、`bell_enabled`（默认 true），serde default + skip default，`validate()` 报中文错误；`src/input.rs` 纯逻辑 `WheelReducer`（同方向手势累计、静默/任意按键/非滚轮鼠标结束手势、反向立即新起、单批上限 12 步）；App 集成手势合并与目标区域（终端按 `步数 × wheel_scroll_lines` 滚动、弹窗列表/侧栏/SFTP/帮助滚轮滚动），主循环每 tick `poll_wheel`；保留 PgUp/PgDn/Alt+↑↓ 本地回滚与配置行为；`term.rs` 本地定义 `BellListener { flag: Arc<AtomicBool> }` 实现 `EventListener`（`Event::Bell` 置位），`Term<BellListener>` 每会话独立 flag，`TerminalState::take_bell`/`consume_bell` 消费；App 每 tick `poll_bell` 消费并（`bell_enabled=true` 时）状态栏 Info 显示 `🔔 响铃`（1 秒节流合并），禁用时只消费不显示、不发声。
- **R11**：新增 `src/url.rs` 识别 `http://`/`https://`/`ssh://`/`sftp://`/`mailto:`（去 ANSI/控制字符、清理尾部标点与不配对括号、按行返回字符列范围、`find_urls` 去重）；`TerminalState::visible_urls` 从当前视口网格提取 URL 与视口列范围（宽字符列映射）；命令模式终端焦点 `o`（以及视口唯一 URL 直接打开/多个弹出可滚动 `Modal::UrlChooser` 列表选择/单击行或 Enter 打开）；命令模式终端区域 Ctrl+左键按下记录命中，未拖动释放则打开，发生 Drag 则保持拖选不打开（模态/菜单/终端模式不触发）；opener 按平台 `open`/`xdg-open`，`WTUI_OPENER` 覆盖（参数数组不经过 shell），主循环 spawn 异步任务有界等待 ≤2 秒（超时杀子进程）；成功提示 `已打开 <URL>`，失败/非零退出/超时复制 URL 到现有剪贴板并提示 `已复制（无法打开：<原因>）`，剪贴板也失败时提示原因；状态栏/错误文本清理控制字符与转义序列；keymap/提示栏/帮助/README 同步。

**实现差异 / 遗留（详见 `docs/TEST_REPORT.md` §18.4）**

1. R6：`f` 绑定放在全局绑定表并以 `shown = focus_terminal` 控制，同时在 SFTP 上下文过滤（与既有 `h` 覆盖方式一致），避免 SFTP 焦点冲突并保证 120 列终端提示栏仍可见 `? 帮助`；导航态 `n` 从最新匹配回绕到最早、`N` 反向；搜索栏右侧显示计数，状态栏同步显示（Info 4 秒过期）；实时输出到达时不会自动重算已有匹配（网格行坐标可能位移，重新输入查询词即刷新）；搜索栏不支持鼠标点击编辑。
2. R12：单批上限 12 步按“累计原始滚轮步数”裁剪后再乘 `wheel_scroll_lines`（`min(steps,12) × lines`）；滚轮批次在静默窗口到点后的主循环 tick（约 60ms 间隔，最多多等一个 tick）应用；非法 `wheel_scroll_lines`/`wheel_gesture_quiet_ms` 在启动状态栏报中文错误并在 App 内回退默认值（不重写配置字段）；原实现只有终端区滚轮，本阶段补充模态列表/侧栏/SFTP/帮助的滚轮移动以兼容列表场景；响铃节流为显示后 1 秒内只消费不重复显示（首次立即显示）。
3. R11：`o` 为全局命令模式绑定（任意焦点可用，终端模式不触发，侧栏/SFTP 提示栏/帮助同步显示）；`WTUI_OPENER` 只作为程序路径，不支持附带参数；不会识别 OSC 8 超链接、裸域名或 `ftp://`；`find_url_spans` 保留全部出现位置供点击命中，`find_urls` 全局按 URL 去重保留首次出现；多 URL 列表使用新增 `Modal::UrlChooser`（复用 `ScrollWindow` 与行点击）；打开失败回退剪贴板复制原始 URL（不修改 URL 本身），状态文本清理 ANSI/控制字符；`ssh://`/`sftp://`/`mailto:` 依赖系统 opener 配置。
4. 提示栏宽度策略：81–120 列隐藏 priority 3 的低优先级项（如 g/G/End），以在 120 列终端同时显示 `? 帮助`、`f 搜索回滚`、`o 打开 URL` 等新键；更宽时显示全部，≤80 列保持仅 priority 1。
5. 测试新增 52 个（409 → 461），`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`、`cargo build --release`、`scripts/pty_smoke.py --binary target/release/wtui` 全部通过。

---

## 12. 阶段 4 实现记录（2026-12-18）

阶段 4 按 R13 → R8 → R7 → R10 顺序实现（每项独立 commit 落在 master，未 push），不含阶段 5 R9 CLI 重构；完整测试明细与验收实跑结果见 `docs/TEST_REPORT.md` §19。

| 顺序 | Commit | 条目 |
| --- | --- | --- |
| 1 | `7b448c1` | R13 主机分组/标签/收藏、排序视图与过滤增强（`host_matches_filter` 前缀语法、`host_sort`、删除主机联动清理转发规则、`last_connected_at`） |
| 2 | `12bcd87` | R8 自定义按键绑定（`[keybindings]` / `parse_keybindings`）与快捷命令片段（`src/snippet.rs`、`[[snippets]]`、`S`/会话菜单、列表/编辑模态框） |
| 3 | `a05c682` | R7 凭据与配置维护：主机密钥变更确认与信任重连、修改主密码、空闲自动锁定、WTEX1 加密导出/导入与合并/多文件原子回滚 |
| 4 | `2db1b60` | R10 WindTerm 会话数据容错解析与导入逻辑模块（`src/windterm.rs`，CLI 子命令留待 R9） |
| 5 | 文档提交（随本文件落盘） | README / TEST_REPORT / ROADMAP 更新与 `.tmp` 清理 |

**已实现要点**

- **R13**：`HostConfig` 新增 `group` / `tags` / `favorite`（默认省略不写出）；主机编辑器 14 字段（收藏按 `Enter`/`Space` 切换，标签逗号分隔 trim/去空/保序去重）；侧栏渲染 `★`、`[group]`、`#tag` 并安全截断；`general.host_sort`（`manual` 默认 / `name` / `recent`，非法值启动状态栏报错回退 `manual`），收藏始终置顶、稳定排序、显示顺序映射回原始主机下标；过滤支持空白分词 AND：`group:`/`tag:`/`is:fav` 前缀与普通 token 子串（名称/地址/有效用户名/备注/分组/标签），无前缀 token 保持旧整串 trim 子串；`last_connected_at` 在 SSH Ready 更新并保存；删除主机时同步删除引用它的转发规则、停止/清理运行期并在确认框显示数量。
- **R8**：`[keybindings]` 稳定 IntentId（含 6 个别名）→ 键名解析为 `KeyOverrides`，非法/未知/冲突条目忽略并在状态栏报中文错误；覆盖作用于命令模式并同步提示栏/帮助。新增 `IntentId::SendSnippet` 与全局 `S`（打开片段列表）。`src/snippet.rs` 校验名称非空唯一、payload 无 NUL，`encode_snippet` 按远端 bracketed paste 状态先包裹 payload 再单独发送 `\r`（或普通模式 payload+`\r`）。`[[snippets]]` 列表/编辑模态框（滚动窗口、键盘/鼠标、新建/编辑/删除/发送、持久化失败回滚、启动/保存校验）；无活动 Connected 会话提示「请先连接到一个主机」。
- **R7**：
  - *主机密钥变更确认*：目标/跳板 `HostKeyMismatch` 入队并在无模态框时逐个显示旧/新指纹与角色名称；信任前校验 `known_hosts` 仍等于旧值，更新并保存（失败回滚），标记后以新 attempt 自动重连一次；同 SessionId 再次不匹配不再弹框；取消保持 Failed；提供 `Action::ReconnectTrusted` 接线。
  - *修改主密码*：菜单入口 + 三字段掩码模态框；校验旧密码/新密码非空且两次一致；`Vault::change_master_password` 新随机 salt Argon2id 重加密，0600 临时文件 + fsync + `.bak` + 原子 rename + 目录 fsync，失败清理并保留原文件，内存旧密钥清零。
  - *空闲自动锁定*：`general.vault_auto_lock_secs`（0..=86400，0 关闭），可注入 `Clock`，任意键/鼠标/粘贴刷新计时；超时清空内存 vault 与全部 `SessionCreds`、关闭敏感模态框并重排队凭据请求、保留无关模态框与活跃 SSH 会话、显示掩码主密码解锁模态框；解锁恢复并继续凭据请求；锁定期间阻止凭据/改密/导出/导入入口；`--no-vault` 或无 vault 不启用。
  - *加密导出/导入*：`src/export.rs` WTEX1（magic/版本、Argon2id 参数与上限 m≤256MiB/t≤10/p≤4、salt/nonce、ChaCha20-Poly1305 外层；凭据明文仅在 AEAD 与已解锁内存）；16 MiB 上限、篡改/长度/magic 校验；导出 0600 临时文件 + fsync + `.bak` + rename，覆盖确认，无 vault 仅配置+转发；导入需解锁 vault（含凭据包要求本地启用并解锁），生成合并计划并在确认框汇总（凭据新增/覆盖/重名 `原名 (imported N)`、主机覆盖、悬空引用清理、`proxy_url` userinfo 拒绝、proxy_jump 缺失/自引用/循环/多跳清理、转发按 id 合并/无效 host_id 跳过、known_hosts 导入覆盖计数、general 与安全字段变化报告、keybindings/snippets 整体替换）；确认后多文件 0600 临时文件 + `.bak` 顺序 rename，失败回滚并清理临时文件，成功应用运行期配置/转发/vault。
- **R10**：新增 `src/windterm.rs`：`parse_windterm_sessions` / `parse_windterm_file` / `import_into_config` / `ImportSummary`；容错解析 WindTerm 公开已知会话 JSON 结构（数组、`sessions` 数组/对象映射、嵌套 `profiles/*/terminal/user.sessions`、字符串内嵌 JSON 等）；缺失字段默认、类型异常容错、未知字段只报字段名；只提取 name/host/port/username/认证方式/私钥路径并映射 `HostConfig`；**绝不读取/导入/解密密码、口令、加密字段**，检测到仅计数并警告与摘要提示「请绑定 wtui 凭证」；16 MiB 输入上限、嵌套深度/会话数上限；host+port+user 去重；导入生成新 `windterm-<纳秒>-<序号>` id 不覆盖已有主机，报告已存在/候选重复/无效/敏感字段计数；不记录敏感原文。8 个合成夹具单测覆盖正常、嵌套、缺字段、类型异常、未知字段、重复、敏感字段不落盘/不泄露与超大输入拒绝。
- **文档与质量**：README 更新 R7/R8/R13/R10 功能、配置示例、完整 IntentId 列表与别名、过滤语法、安全说明、测试计数与项目结构；`docs/TEST_REPORT.md` 追加 §19；阶段 4 测试新增 74 个（461→535）；`cargo clippy --all-targets -- -D warnings`、`cargo fmt --check`、`cargo build --release`、`python3 scripts/pty_smoke.py --binary target/release/wtui` 全部通过；`.tmp` 规格临时文件已删除。

**实现差异 / 遗留（详见 `docs/TEST_REPORT.md` §19.4）**

1. R13：`host_sort` 仅配置字段/API，无菜单/快捷键切换 UI；收藏始终置顶，分组不折叠/不参与分组排序；`is:` 仅支持 `is:fav`；`group:`/`tag:` 精确匹配（忽略大小写），无前缀 token 保持旧整串子串；标签逗号分隔、区分大小写保序去重；删除主机分别保存配置与转发规则，未做跨文件事务回滚。
2. R8：`[keybindings]` 仅可覆盖命令模式 45 个 `IntentId`（另 6 个别名），模态/菜单/终端不可覆盖，无按键图形设置界面；非法/未知/冲突按配置顺序忽略并状态栏报错；片段编辑器为单行交互（不支持弹窗内换行输入），配置允许换行但禁止 NUL；发送仅限活动且 Connected 会话。
3. R7：主机密钥每个 SessionId 最多信任重连一次，二次不匹配直接失败；自动锁定按主循环 tick（约 60ms）检查、不清断活跃 SSH、仅清内存凭据并排队请求；导出/导入需显式配置路径导入提交，`.bak` 会覆盖旧备份；未启用 vault 仅导出配置/转发，含凭据导入要求本地 vault 已启用且解锁；general 安全字段变化仅展示并覆盖；`proxy_url` 含 userinfo 拒绝该主机而非整包失败。
4. R10：基于公开已知结构假设与合成夹具，未用真实 WindTerm 导出样本校准；本阶段只做解析/合并模块与单测，**`wtui import windterm` CLI 子命令留待阶段 5 R9**，TUI 未添加菜单入口（可选）；不支持 WindTerm 凭据解密（一律跳过计数）；超大输入与坏 JSON 返回中文警告与空候选。
5. 阶段 5 待办：R9 CLI 重构（非交互连接/导入命令，接入 WindTerm 导入子命令、`--proxy` 等）、R15 macOS 真机清单等；阶段 4 未新增 pty_smoke 专用步骤（保持既有全 PASS，新功能由单元/界面/真实 sshd 集成测试覆盖）。

---

## 13. 最终实现记录与方案差异汇总（阶段 5 收尾，2026-12-18）

### 13.1 阶段 5 实现记录（R9 CLI / R15 macOS 清单）

| 提交 | 条目 | 内容 |
| --- | --- | --- |
| `30bfd81` | R9 CLI 非交互模式 | `src/cli.rs` 新增 clap 子命令与退出码契约；`src/ssh.rs` 增加 `HeadlessConnection` / `establish_headless`（复用连接核心与跳板/代理，不打开 shell）；`Cargo.toml` tokio 增加 `signal` feature；12 个单元测试 + `tests/cli_integration.rs` 6 个真实二进制/临时 sshd 集成测试 |
| `cbbc87d` | R15 macOS 手工验证清单 | 新增 `docs/MACOS_TEST_CHECKLIST.md`：Homebrew 安装/默认路径 `~/.config/windterm-tui`、`brew test wtui`、`Cmd+C/V` 与 `Ctrl+Shift+C/V`、`pbcopy/pbpaste`、Terminal.app/iTerm2 右键与 Ctrl+左键、拖选、resize、菜单/会话栏点击、中文输入、快捷键覆盖、SFTP/转发/代理/CLI 冒烟，附验收记录表 |
| 本文件所在提交 | 最终文档与全量验收 | README（CLI 章节、退出码契约、新功能、配置字段、限制）、`docs/TEST_REPORT.md` §20、本 `docs/ROADMAP.md` 最终状态总览与差异汇总；`.tmp/` 临时规格文件清理；不 push |

**R9 关键实现**

- **参数与兼容**：`Cli` 移至 `src/cli.rs`（clap derive），`--config --vault --no-vault --verbose --password-stdin --proxy <url>` 均为 `global = true`，可置于子命令前后；无子命令仍运行原 TUI（`main.rs` 仅调整入口与错误码处理，TUI 行为不变）；`--help`/`-V` 退出 0，clap 解析错误映射为 125 且 stderr 以 `wtui: ` 开头。
- **`hosts list`**：逐行输出 `id<TAB>name<TAB>host:port<TAB>user<TAB>认证方式`；完全不解锁凭据库（即使 `WTUI_MASTER_PASSWORD` 错误）；配置读取/校验错误 125。
- **`exec`**：主机按 id / 唯一名称 / host 地址匹配（多匹配 125）；命令参数单空格拼接（README 说明引号需作为单参数传入）；默认 `exec(false, ...)` 无 PTY，`Data`→stdout、`ExtendedData` 全部→stderr（ext=1 为 stderr，其他 ext 同样写 stderr）；`ExitStatus` 0..=255 透传；`ExitSignal` 映射已知信号为 `128+signal`，未知/无退出状态为 255；`--request-pty` 申请 PTY 合并输出到 stdout；`--timeout` 覆盖连接+执行总超时（超时 124）；`--identity` 覆盖目标私钥路径并优先 key；错误统一 125 + `wtui: ` 中文说明。
- **`cp`**：解析 `<host>:<remote> <local>`（下载）与 `<local> <host>:<remote>`（上传）；复用 `transfer.rs` 引擎（临时文件原子替换、目录递归跳过符号链接/深度 32、进度/完成/错误全部写 stderr）；目标已存在且无 `--force` 在传输前 125；`--force` 覆盖后不残留 `.wtui-*` 临时/备份文件；连接/认证/SFTP 错误 125。
- **`forward`**：`-L [bind:]port:target_host:target_port` / `-D [bind:]port` / `-R [bind:]port:target_host:target_port`（缺省 bind `127.0.0.1`，`-R` 允许 port 0 由远端分配并打印实际端口）；复用 `forward.rs` 引擎与 `ForwardRegistry`（`establish_headless` 注入注册表）；前台运行，stderr 打印监听状态；先注册 `tokio::signal::ctrl_c` 再启动监听避免竞态；收到 Ctrl+C 后 `RunningForward::stop()`（本地取消监听；远端 best-effort `cancel_tcpip_forward`）并以 3 秒有界超时等待，退出码 0；启动/绑定/认证失败 125。
- **`import windterm`**：发现 `profiles/*/terminal/user.sessions` 或直接文件（也兼容 `<dir>/user.sessions`）；复用 `windterm.rs` 容错解析与 16 MiB 上限；只写主机、按 host+port+user 去重不覆盖已有主机；警告写 stderr、摘要写 stdout（含跳过数量与「请绑定 wtui 凭证」）；`--dry-run` 不写盘；非 dry-run 有新增时 `AppConfig::save` 原子保存（0600）；不解锁凭据库。
- **凭据/解锁契约（§7.6）**：`vault.bin` 延迟解锁；主密码来源 `WTUI_MASTER_PASSWORD` → `--password-stdin`（stdin 第一行）→ TTY 关闭回显提示（stderr，crossterm raw mode）；无 TTY 且无来源 125；不接受 argv 明文密码。代理认证 `proxy_auth_ref` 优先，否则 `WTUI_PROXY_USER`/`WTUI_PROXY_PASSWORD` → TTY 同时提示用户名+密码；缺失且代理要求认证 125。`--proxy` 仅作用于直接拨号跳，优先级 `--proxy` > 该跳 `proxy_url` > `general.ssh_proxy` > 直连；ProxyJump 时覆盖跳板机代理、目标 `proxy_url` 不使用；含 `@`/userinfo 125 且不回显。认证仅用主机绑定 `credential_ref`/`key_passphrase_ref`（绑定凭证用户名优先）或私钥（`--identity` 覆盖并优先 key）；`KeyOrPassword` 先密钥失败再绑定密码；密码认证缺 `credential_ref` 125 提示绑定凭证（不引入 `--ask-pass`）；加密私钥缺口令来源 125 中文错误不挂起；CLI 不交互请求 SSH 密码/口令；所有错误/摘要不泄露秘密。
- **`ssh.rs` 重构**：原 `connect_with_options_in_registry` 拆为 `connect_internal`（`open_shell` 开关）与 `establish_headless`；跳板链、代理拨号、认证、主机密钥 TOFU、事件与终态去重逻辑完全复用；`HeadlessConnection` Drop 取消底层流与跳板句柄；移除 shell 打开不影响现有 TUI 连接行为。

**R15 清单**：`docs/MACOS_TEST_CHECKLIST.md` 覆盖 Homebrew 安装与默认路径 `~/.config/windterm-tui`、升级/`brew test wtui`、`Cmd+C/V` 与 `Ctrl+Shift+C/V`、`pbcopy/pbpaste`、Terminal.app/iTerm2 右键与 Ctrl+左键、拖选、窗口 resize、菜单/会话栏点击、中文输入、快捷键与 `[keybindings]` 覆盖、SFTP/转发/代理/CLI 冒烟与验收记录表；已在 `docs/TEST_REPORT.md` §20 标注 **macOS 真机待验证，不阻塞 Linux 自动验收**。

### 13.2 全量验收实跑结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **553 passed / 0 failed**（368 lib + 16 bin + 6 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 51 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（临时 sshd；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过） |

阶段 5 新增测试 **18 个**（535 → 553）：`src/cli.rs` 12 个单元测试（退出码常量、cp 方向解析、forward 规格解析、信号映射、主机匹配、前缀重映射、WindTerm 发现、凭据准备/私钥口令/identity、代理 userinfo/优先级/环境凭据）+ `tests/cli_integration.rs` 6 个（help/解析/hosts list/配置错误、import windterm、exec 公钥输出/退出码/PTY/超时/信号/错误、exec 密码/凭据库/口令/`KeyOrPassword` 回退、cp 上传下载/目录/force、forward -L/-D/-R/Ctrl+C/绑定失败）。

### 13.3 与方案的差异与各阶段遗留汇总

各阶段详细差异见 `docs/TEST_REPORT.md` §14.4（阶段 0）、§15.5（阶段 1）、§16.4/§17.4（阶段 2）、§18.4（阶段 3）、§19.4（阶段 4）与 §20.4（阶段 5）。汇总如下：

1. **阶段 0–3 既有差异（保留）**：
   - 路径统一按 `--config` 父目录 / `XDG_CONFIG_HOME` / `HOME/.config`，macOS 不使用 `dirs::config_dir()`；`GuardedStream` 取消返回 `ConnectionAborted`（避免 tokio 重试 `Interrupted` 忙循环）。
   - 按键匹配字母大小写敏感、非字母忽略 Shift、非 Shift 修饰键精确；`[keybindings]` 仅可覆盖命令模式 `IntentId::ALL`（45 个 intent + 6 个别名），模态/菜单/终端不可覆盖；README 与 `?` 帮助实时同步。
   - ProxyJump 仅单跳；代理仅 HTTP CONNECT + Basic 与 SOCKS5（无认证/用户名密码），无 HTTPS/SOCKS4/代理链；交互代理认证每 attempt 最多 1 次且不持久化。
   - 自动重连固定 2 秒可取消延迟，无指数退避；仅复用 `SessionCreds`，缺失凭据重新提示；keepalive 语义按 russh `alive_timeouts > max`。
   - SFTP 每会话串行队列、取消后重建 generation；无并行传输/断点续传/限速/本地写操作；覆盖策略批次级记忆；递归跳过符号链接、深度 32；`s` 隐藏面板保留 runtime/传输。
   - R4 Dynamic SOCKS5 仅无认证（0x00），Remote 地址精确比较，`forwards.toml` 端口 1..=65535（Remote 0 仅引擎/CLI）；启动失败置错误态；菜单追加顺序保持既有命中。
   - R6 仅单行子串搜索、alt screen 仅当前屏幕；R12 滚轮批次等待约 60ms tick、响铃不发声；R11 URL 仅 5 种 scheme、仅当前视口、opener 2 秒有界等待、失败回退剪贴板；R13 `host_sort` 无 UI、收藏置顶、`is:fav`、标签区分大小写；R8 片段编辑器单行、配置允许换行禁 NUL；R7 主机密钥每 SessionId 信任重连一次、自动锁定 tick 粒度、导出/导入 `.bak` 覆盖旧备份、导入需显式路径、general 安全字段仅报告并覆盖。
2. **R10（gated）**：基于公开已知 WindTerm 会话结构的假设与合成夹具（`src/windterm.rs` 8 个单测），**真实 WindTerm 导出样本仍待主人提供后校准**；`wtui import windterm` 已在 R9 接入（仅导入主机、不解密凭据、TUI 无菜单入口）；不支持 WindTerm 凭据解密（一律跳过计数）。
3. **R9 实现差异 / 注意项**：
   - `exec` 默认 `exec(false, ...)`（want_reply=false）；`--request-pty` 时仍以 PTY 通道合并输出（服务器返回的扩展 stderr 也写 stdout）；无退出状态/未知信号 255。
   - 从 `--password-stdin` 读取的主密码只取第一行，其余 stdin 不转发给远端（`exec` 不提供 stdin 转发）。
   - `--identity` 在主机原认证为 `Password` 时提升为 `KeyOrPassword`（先 key，失败可回退绑定密码）；若原认证为 `KeyOrPassword` 且私钥带口令但无 `key_passphrase_ref`，有绑定密码时回退密码，无则 125。
   - `cp` 目标语义：文件为精确目标路径（目标为已存在目录或结尾 `/` 时放入其中）；目录复制到不存在目标时目标即根目录，复制到已存在目录时在其下创建源目录名；上传/下载冲突在传输开始前扫描并拒绝（无 `--force`），进度按百分比变化限流写 stderr。
   - `forward` 缺省 bind `127.0.0.1`；`-R` 允许端口 0 由远端分配；Ctrl+C 处理器在启动监听前先 poll 一次注册以避免竞态；停止等待有界 3 秒（超时后仍退出 0 并取消连接）。
   - CLI 不写回 TOFU 首次指纹（`exec/cp/forward` 仅使用 `[known_hosts]` 已有记录校验并拒绝不匹配；`import windterm` 才保存配置）；`hosts list` 认证方式以中文标签输出（`密码`/`私钥`/`私钥/密码`）。
   - 无子命令 TUI 行为保持不变；新全局选项 `--password-stdin` / `--proxy` 仅对 CLI 子命令生效（TUI 忽略）。
4. **R15**：`docs/MACOS_TEST_CHECKLIST.md` 已完成，**macOS 真机手工验证待做，不阻塞 Linux 自动验收**。
5. **已知总限制（与 README 一致）**：仅 SSH-2；无 ssh-agent/串口/本地文件写操作；Dropbear/非 OpenSSH 服务器兼容性未验证；CLI 退出码 124/125 与远端同值以 stderr `wtui: ` 前缀区分；详见 README「已知限制」与 §2.5.3。

### 13.4 最终状态

- **R1–R14 全部实现并测试通过；R10 为 gated（真实样本待校准，代码/CLI 已交付）；R15 清单完成（macOS 真机待验证）**。
- 配置字段最终版（与 README 示例/代码一致）：`GeneralConfig` 含 `sidebar_visible/sidebar_width/download_dir/password_prompt_pattern/show_hidden_files/scrolling_history/scrollback_keys/scroll_line_keys/send_scrollback_to_remote/keepalive_interval_secs/keepalive_max_misses/connect_timeout_secs/ssh_proxy/ssh_proxy_auth_ref/auto_reconnect/auto_reconnect_max_attempts/session_bar/wheel_scroll_lines/wheel_gesture_quiet_ms/bell_enabled/host_sort/vault_auto_lock_secs`；`HostConfig` 含 `id/name/host/port/username/auth/private_key_path/key_passphrase_ref/credential_ref/note/proxy_jump/proxy_url/proxy_auth_ref/group/tags/favorite/last_connected_at`；`AppConfig` 顶层含 `general/hosts/known_hosts/keybindings/snippets`；转发规则在 `forwards.toml`。
- CLI 退出码契约、`hosts list` 列格式、`exec/cp/forward/import windterm` 用法与凭据/解锁/代理契约已写入 README §2.5 并在代码 `src/cli.rs` 中实现；`.tmp/` 临时规格与日志文件已清理，工作区保持干净。

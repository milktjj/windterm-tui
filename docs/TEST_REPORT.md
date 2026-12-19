# windterm-tui 功能点测试报告

| 项目 | 内容 |
| --- | --- |
| 被测项目 | `windterm-tui`（类 WindTerm 的 TUI SSH 客户端，Rust） |
| 代码位置 | `windterm-tui`（需求复核批次 A/B/C 在隔离 worktree 验收） |
| 二进制名 | `wtui` |
| 测试时间 | 2026-12-20（需求复核批次 A+B+C 验收；批次 C 见 §27，合并 A+B 见 §26；历史 v0.6 最终验收见 §21，历史阶段记录保留于 §9–§20） |
| 测试机 | Debian 12 (GNU/Linux 6.1.0-44-amd64, x86_64)，4 vCPU / 15 GiB |
| 工具链 | rustc 1.100.1 / cargo 1.100.1（stable，`edition 2021`，`rust-version = 1.85`） |
| OpenSSH | OpenSSH_9.2p1 Debian-2, OpenSSL 3.0.22 |
| 总体结论 | **全部通过（693 个自动化测试 + 1 个 PTY 冒烟脚本，0 失败；批次 A 见 §24，批次 B 见 §25，合并验收见 §26，批次 C 见 §27）**；macOS 真机 Mod 矩阵与真实终端适配待人工验证，不阻塞 Linux 自动验收 |

---

## 0. 复现方式

```bash
cd /root/windterm-tui

# 1) 依赖（Debian）
apt-get update && apt-get install -y build-essential pkg-config

# 2) 工具链（若未安装）
curl -A 'Mozilla/5.0' -o rustup-init \
  https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init
chmod +x rustup-init && ./rustup-init -y --profile minimal
source "$HOME/.cargo/env"

# 3) 构建与检查
cargo build --release
cargo fmt --check
cargo clippy --all-targets

# 4) 测试
cargo test                        # 693 个测试（需求复核批次 A+B+C 后）
python3 scripts/pty_smoke.py     # 真实二进制 PTY 冒烟测试
```

### 测试夹具说明（重要）

* SSH 相关测试**不修改系统 sshd 配置**。`tests/common/mod.rs` 会在**临时目录**（`tempfile`）里：
  * 用 `ssh-keygen` 生成**临时主机密钥**与**临时客户端密钥**（权限 0600）并生成 `authorized_keys`（0600）；
  * 写一份**临时 `sshd_config`**（`StrictModes no`、`UsePAM no`、`LogLevel ERROR`、显式
    `AllowTcpForwarding yes`、`GatewayPorts no`、`Subsystem sftp /usr/lib/openssh/sftp-server`，配置权限 0600）；
  * 用 `/usr/sbin/sshd -D -f <临时配置>` 启动一个**独立实例**，监听 `127.0.0.1` 的**高位随机端口**
    （选空闲端口 → 启动 → 失败换端口重试，最多 5 次）；
  * 测试结束（`Drop`）时杀掉进程并删除整个临时目录。
* 密码认证用例通过 `TestUser::create` 创建**带随机后缀的临时系统用户**（`useradd` + `chpasswd` 经 stdin），
  并为每个用例生成**一次性随机测试密码**（`/dev/urandom`，不写日志）；`TestUser` 在 `Drop` 时先结束该用户残留进程、
  `userdel -r` 删除账号再兜底删除 `/tmp/<user>` 家目录（阶段 0 实跑后 `getent passwd` 与 `/tmp` 无残留）。
* `tests/common` 还提供监听 `127.0.0.1:0` 的 `bind_loopback_listener` 与 `EchoServer` 辅助（Drop 关闭监听线程）。
* 测试口令与密码不会出现在任何日志、报错或测试快照里。

---

## 1. 构建 / 静态检查

| # | 检查项 | 命令 | 结果 | 证据 |
| --- | --- | --- | --- | --- |
| 1.1 | 调试构建 | `cargo build` | ✅ 通过 | 无 error |
| 1.2 | 发布构建 | `cargo build --release` | ✅ 通过 | `Finished 'release' profile [optimized]`，产物 `target/release/wtui`（无编译警告） |
| 1.3 | 单元 + 集成测试 | `cargo test` | ✅ 通过 | **349 passed / 0 failed**（见 §15 阶段 1 最新一轮） |
| 1.4 | 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过 | **0 warning**；阶段 1 已删除 Cargo.toml 重复的 `homepage` 字段，manifest warning 也消除 |
| 1.5 | 格式检查 | `cargo fmt --check` | ✅ 通过 | 配置 `rustfmt.toml`：`max_width = 110`、`use_small_heuristics = "Max"`；输出为空 |
| 1.6 | 真实二进制 PTY 冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ 通过 | 见 §15.4（release 版本通过；临时 `HOME`/`XDG_CONFIG_HOME` 隔离；PASS-0a–PASS-4，含新增会话栏与 w 关闭确认 PASS-2d/PASS-3b） |
| 1.7 | **跨平台可编译**（macOS 分支） | 把 `cfg(target_os = "macos")` 临时改成 `linux` 后 `cargo check --all-targets` | ✅ 通过 | macOS 的 `pbcopy`/`pbpaste` 分支在 Linux 上也能编译（无未使用/未定义符号）；本机没有 macOS 目标链，未做真机测试（见 §7.9） |

---

## 2. 单元测试（135 个测试，`cargo test --lib`；item 10 后为 150 个，新增见 §13）

> 与 §3 一样，下表编号是**验证点**。少数验证点不是独立的 `#[test]`，而是靠代码结构
> 或人工检查确认的（例如 2.1.8 的内存 `zeroize`、2.3.12 的模块解耦）。
> 各小节标题里的“测试 / 验证点”两个数字分别对应 `cargo test` 的用例数与下方的验证点行数。

### 2.1 凭据保险库 `src/vault.rs`（11 个测试 / 12 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.1.1 | 新建 → 打开 → 读写命名凭证 | `vault::tests::create_open_roundtrip` | ✅ | 保存 `name=生产机` / `username=root` / `password=s3cret` 后重新打开，字段与 `display_label() == 生产机（root）` 均正确 |
| 2.1.2 | **主密码错误被拒绝** | `vault::tests::wrong_master_password_is_rejected` | ✅ | 用错误主密码打开 → 报错文本包含“主密码错误”，**且不泄露任何明文** |
| 2.1.3 | **明文不落盘** | `vault::tests::plaintext_never_hits_the_disk` | ✅ | 写入 `TOPSECRETPW` 后扫描整个 `vault.bin`，**找不到该字符串** |
| 2.1.4 | 凭据文件权限 0600 | `vault::tests::vault_file_is_0600` | ✅ | `mode & 0o777 == 0o600` |
| 2.1.5 | Argon2id 派生密钥 | `vault::tests::derive_key_is_deterministic_and_salt_dependent` | ✅ | 相同 (密码, salt, 参数) 派生结果一致；salt 不同则结果不同 |
| 2.1.6 | 文件头编解码 | `vault::tests::header_roundtrip` | ✅ | magic/版本/KDF 参数/salt/nonce 往返一致，密文部分为空 |
| 2.1.7 | 损坏文件不 panic | `vault::tests::corrupt_file_is_rejected_without_panic` | ✅ | 写入 `not a vault` → 返回 `Err`，无 panic |
| 2.1.8 | 内存清理 | `Drop for Vault`（`zeroize`） | ✅ | 密钥与明文凭据在 `Drop` 中被 `zeroize`；`Debug` 实现只输出路径与条目数，不输出内容 |
| 2.1.9 | **凭证 CRUD / 命名 / 重命名 / 用户名密码** | `vault::tests::credential_crud_named_rename_and_username_password` | ✅ | `add_credential` 生成 `cred-...` id；`rename` 保留 id/用户名/密码；空名与重名返回中文错误；`remove` 后可持久化重载验证 |
| 2.1.10 | **Credential JSON 兼容旧 `label`** | `vault::tests::credential_json_roundtrip_uses_name_and_accepts_legacy_label` | ✅ | 新格式序列化写 `name`/`username`、不写 `label`；旧 JSON `{label,password,key_passphrase}` 读取后 `name=原 label`、`username=""` |
| 2.1.11 | **旧格式凭据库读取 / 保存** | `vault::tests::legacy_vault_format_loads_and_can_be_resaved` | ✅ | 手工加密旧明文 JSON（按 host_id 为 key、只有 label/password/key_passphrase，及缺 label 条目）：可读取、旧条目缺名用 id 补齐、补 username 后保存重载仍可用、密文不含明文 |
| 2.1.12 | **Debug 不泄露秘密** | `vault::tests::database_debug_never_prints_secrets` | ✅ | `format!("{v:?}")` 不含测试密码与主密码，仅含 `entries` |

### 2.2 配置 `src/config.rs`（7 个测试 / 7 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.2.1 | TOML 序列化往返 | `config::tests::default_config_roundtrips_through_toml` | ✅ | `to_string_pretty` → `from_str` 后与原对象相等 |
| 2.2.2 | 保存 / 加载保留主机 | `config::tests::save_and_load_preserves_hosts` | ✅ | 写入 1 个主机 + 1 条 known_hosts，重新加载后字段一致 |
| 2.2.3 | 配置文件权限 0600 | `config::tests::saved_config_is_0600` | ✅ | `mode & 0o777 == 0o600` |
| 2.2.4 | 缺失文件返回默认配置 | `config::tests::load_missing_file_returns_default` | ✅ | 不报错，返回 `AppConfig::default()` |
| 2.2.5 | `user@host:port` 展示 | `config::tests::host_target_contains_user_host_port` | ✅ | `root@10.0.0.1:2222` |
| 2.2.6 | 默认密码提示正则 | `config::tests::default_pattern_matches_common_prompts` | ✅ | 命中 `user@host's password:` / `Password:` / `请输入密码：`，不命中 `hello world` |
| 2.2.7 | **旧配置带 `leader` 字段仍能加载** | `config::tests::legacy_leader_field_is_ignored_and_not_saved` | ✅ | 临时 `config.toml` 含 `[general] leader = "ctrl+o"` → 加载成功，其它字段（`sidebar_width = 40`）与主机保留；重新保存后输出不含 `leader` |

### 2.3 按键编码器 `src/keys.rs`（13 个测试 / 15 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.3.1 | ASCII 字符 | `plain_char_ascii` | ✅ | `a` → `[0x61]`，`Z` → `[0x5A]` |
| 2.3.2 | **UTF-8 多字节** | `plain_char_utf8_multibyte` | ✅ | `中` → `E4 B8 AD`；`é` → `C3 A9` |
| 2.3.3 | `Ctrl+字母` → C0 控制码 | `ctrl_letters_map_to_control_codes` | ✅ | `Ctrl+C` → `[3]`、`Ctrl+A` → `[1]`、`Ctrl+Z` → `[26]`、`Ctrl+C`（大写）同样 → `[3]` |
| 2.3.4 | `Ctrl+Alt` 组合 | `control_and_alt_combine_as_esc_prefix` | ✅ | `Ctrl+Alt+X` → `1B 18` |
| 2.3.5 | `Alt+键` 前置 ESC（**保留 Option/Alt 的 ESC 前缀编码**） | `alt_prefixes_escape` | ✅ | `Alt+B` → `1B 62`；`Alt+Up` → `1B 1B 5B 41` |
| 2.3.6 | **方向键遵循 `TermMode`** | `arrows_follow_term_mode` | ✅ | 普通模式 `ESC [ A`；`APP_CURSOR` 模式 `ESC O A`（Down/Right/Left 同理） |
| 2.3.7 | Home/End 遵循 keypad 模式 | `home_end_follow_keypad_mode` | ✅ | 普通 `ESC [ H` / `ESC [ F`；`APP_KEYPAD` 模式 `ESC O H` / `ESC O F` |
| 2.3.8 | 编辑 / 功能键 | `navigation_and_function_keys` | ✅ | Insert `ESC[2~`、Delete `ESC[3~`、PgUp `ESC[5~`、PgDn `ESC[6~`、F1 `ESC O P`、F5 `ESC[15~`、F12 `ESC[24~` |
| 2.3.9 | 控制键 | `control_keys` | ✅ | Enter `\r`、Tab `\t`、Shift+Tab `ESC[Z`、Backspace `7F`、Esc `1B` |
| 2.3.10 | 不支持的键返回 `None` | `unsupported_key_returns_none` | ✅ | `CapsLock` → `None`（不会被误发给远端） |
| 2.3.11 | bracketed paste | `bracketed_paste_wraps_text` | ✅ | `hi` → `1B[200~ hi 1B[201~` |
| 2.3.12 | 编码器与 SSH / TUI 完全解耦 | 模块结构 | ✅ | `src/keys.rs` 只依赖 `crossterm` + `alacritty_terminal::term::TermMode`，可独立单测 |
| 2.3.13 | **Command（SUPER）组合不发给远端** | `super_combos_are_not_forwarded` | ✅ | `Cmd+C` / `Cmd+V` / `Cmd+↑` 编码结果都是 `None`（不会误触发终端输入） |
| 2.3.14 | **按远端模式决定是否加粘贴标记** | `paste_is_wrapped_only_when_remote_enables_it` | ✅ | 普通模式 → 原始 `hi`；`BRACKETED_PASTE` 模式 → `1B[200~ hi 1B[201~` |

### 2.4 终端模拟与渲染 `src/term.rs`（18 个测试 / 19 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.4.1 | 普通文本渲染 | `renders_plain_text` | ✅ | 缓冲区 `(0,0)='h'`、`(4,0)='o'`；光标位于 `(0, 11)` |
| 2.4.2 | **宽字符（中文）** | `renders_utf8_and_wide_chars` | ✅ | `中` 落在第 0 列，占位格 `(1,0)` 为空；后面的 `a` 正确落在第 4 列 |
| 2.4.3 | **粗体 + 颜色** | `applies_bold_and_colors` | ✅ | `ESC[1;31m` → ratatui 单元格 `fg=Red` 且含 `Modifier::BOLD` |
| 2.4.4 | **反色（inverse）** | `inverse_swaps_colors` | ✅ | `ESC[31;44;7m` → 前景变 `Blue`、背景变 `Red`（互换） |
| 2.4.5 | **truecolor** | `truecolor_is_preserved` | ✅ | `ESC[38;2;10;20;30m` → `Color::Rgb(10,20,30)` |
| 2.4.6 | **alt screen** | `alt_screen_is_tracked` | ✅ | `ESC[?1049h` → `alt_screen()==true`；`ESC[?1049l` → 恢复 false |
| 2.4.7 | application cursor mode | `application_cursor_mode_is_visible` | ✅ | `ESC[?1h` → `TermMode::APP_CURSOR` 置位；`ESC[?1l` 复位 |
| 2.4.8 | resize | `resize_changes_geometry` | ✅ | `resize(40,10)` 后 `size()==(40,10)`，重绘不越界 |
| 2.4.9 | 可见行文本 | `visible_lines_reflect_content` | ✅ | `first\r\nsecond\r\n` → 第 0 行 `first`、第 1 行 `second` |
| 2.4.10 | 最后非空行（供密码提示检测） | `last_non_empty_line_finds_prompt` | ✅ | `login\r\nPassword: ` → 返回 `Password:` |
| 2.4.11 | **脏行优化（`Term::damage()`）** | `damage_tracks_dirty_rows` | ✅ | 首帧为全量损坏（`None`）；写入第 1 行后脏行集合含 `1`、不含 `4` |
| 2.4.12 | 回滚查看（含负增量修复） | `scroll_display_moves_viewport` | ✅ | `scroll_display(3)` 后 `display_offset>0`，视口出现 `line5`；`scroll_display(-2)` 正确前进到偏移 1；`scroll_to_bottom()` 复位 |
| 2.4.13 | **选区文本生成** | `selection_text_is_extracted` | ✅ | 在 `hello world` 上拖选第 0–4 列 → `selection_text() == Some("hello")` |
| 2.4.14 | **选区与拖动方向无关** | `selection_is_independent_of_drag_direction` | ✅ | 从右往左拖同样得到 `"hello"`（选区按左上→右下归一） |
| 2.4.15 | **跨行选区** | `selection_covers_multiple_lines` | ✅ | 跨两行拖选 → 文本以 `first` 开头、以 `second` 结尾 |
| 2.4.16 | **选区高亮绘制** | `selection_highlight_is_rendered` | ✅ | 选中的 3 个单元格含 `Modifier::REVERSED`，第 4 个没有 |
| 2.4.17 | 清除选区 | `clearing_selection_removes_highlight` | ✅ | `clear_selection()` 后 `selection_text()` 为 `None`，高亮消失 |
| 2.4.18 | **远端 bracketed paste 模式可见** | `bracketed_paste_mode_is_tracked` | ✅ | `ESC[?2004h` → `TermMode::BRACKETED_PASTE` 置位（决定粘贴是否加标记） |

### 2.5 应用状态机 `src/app.rs`（61 个测试 / 61 个验证点）

> 本轮新增 15 个测试：2.5.47–2.5.61（命名凭证管理 / 编辑器校验与掩码 / 删除被引用阻止策略 / 主机编辑器选凭证·内联新建 / 密码弹窗置顶且不自动发送 / 侧栏 p 与 P 新行为 / 旧 host_id 条目兼容 / 全局 C 与菜单入口 / 多主机共享引用），逐条见 §12.2。

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.5.1 | **单击只选中** | `single_click_selects_host` | ✅ | 点击第 2 行 → `selected_host==1`，**不产生动作** |
| 2.5.2 | **双击触发连接** | `double_click_connects` | ✅ | 500 ms 内两次按下 → 产生 1 个 `Action::Connect{host_id:"h1"}` |
| 2.5.3 | 超出时间窗口不算双击 | `double_click_outside_window_does_not_connect` | ✅ | 把上次点击时间改成 900 ms 前 → 不产生动作 |
| 2.5.4 | 双击不同主机不算双击 | `double_click_on_different_host_does_not_connect` | ✅ | 两次点击不同行 → 不产生动作 |
| 2.5.5 | 侧栏 `Enter` 连接 | `sidebar_enter_connects` | ✅ | 焦点在侧栏、`selected_host=1` → `Action::Connect{host_id:"h2"}` |
| 2.5.6 | **命令模式全局单键在任意焦点可用** | `command_mode_global_single_keys_work_from_any_focus` | ✅ | 焦点为终端 / 侧栏 / SFTP 时：`s`→`ToggleSftp`、`R`→`Reconnect`、`X`→`Disconnect`、`I`→`ImportSshConfig`、`?`→`Modal::Help`、`b` 切换 `sidebar_visible`、`q`→`quit=true` |
| 2.5.7 | **侧栏焦点主机管理单键** | `sidebar_single_keys_for_host_management` | ✅ | 侧栏焦点 `a/e/d/p/P` 分别产生 `NewHost` / `EditHost` / `DeleteHost` / `SetHostPassword` / `SetHostKeyPassphrase`；`j`/`k` 仍是上下选择 |
| 2.5.8 | **新会话切换键替代终端 Tab** | `new_session_switch_keys_replace_terminal_tab` | ✅ | 命令模式 `]` → `NextSession`、`[` → `PrevSession`；`Tab` 不再切会话而把焦点从终端循环到侧栏 |
| 2.5.9 | 主机草稿往返 | `host_draft_roundtrip` | ✅ | `HostConfig → HostDraft → HostConfig` 字段完全一致（含端口/认证方式/私钥路径） |
| 2.5.10 | **主机编辑框字段映射** | `editor_field_mapping_is_consistent` | ✅ | 字段 5（私钥路径）编辑不会写进备注字段；只读视图 `field_value()` 与 `field_value_at(i)` 在全部 7 个字段上一致（回归测试，修复过一个下标错位缺陷） |
| 2.5.11 | **密码提示不重复触发** | `password_prompt_is_not_repeated` | ✅ | 没有活动会话时 `detect_password_prompt()` 恒返回 `false`（不误弹窗） |
| 2.5.12 | **命令模式 `Ctrl+O` 不再进入 leader pending** | `ctrl_o_is_no_longer_leader_in_command_mode` | ✅ | 命令模式 `Ctrl+O` 返回空动作、不改侧栏/焦点/模式；随后 `b` 直接切换侧栏（无 pending 残留） |
| 2.5.13 | **旧 leader 序列不再生效** | `old_leader_sequences_no_longer_apply` | ✅ | `Ctrl+O` → `n` 不触发 `NewHost`、不退出；`q` 作为命令模式单键才设置 `quit=true` |
| 2.5.14 | **旧配置 `leader` 字段加载无报错** | `app_loads_config_with_legacy_leader_without_error` | ✅ | 带 `leader = "ctrl+o"` 的配置加载后 `App::new` 不产生错误状态；`b` 单键仍能折叠侧栏 |
| 2.5.15 | 非法回滚键被跳过并提示 | `invalid_scrollback_key_is_reported` | ✅ | `["pgup", "ctrl+"]` → 只剩 1 个合法键；状态栏提示含“无效的按键配置” |
| 2.5.16 | `Ctrl+Shift+C` 触发复制 | `ctrl_shift_c_triggers_copy` | ✅ | 产生 `Action::CopySelection` |
| 2.5.17 | `Ctrl+Shift+V` 触发粘贴 | `ctrl_shift_v_triggers_paste` | ✅ | 产生 `Action::PasteFromClipboard` |
| 2.5.18 | **macOS `Cmd+C` / `Cmd+V`** | `command_c_and_v_trigger_copy_and_paste` | ✅ | `SUPER+C` → 复制，`SUPER+V` → 粘贴 |
| 2.5.19 | `Ctrl+C` 不被当成复制 | `plain_ctrl_c_is_not_treated_as_copy` | ✅ | 纯 `Ctrl+C` 不产生 `Action::CopySelection`（仍原样发给远端当 SIGINT） |
| 2.5.20 | 没有选区时复制给出提示 | `copy_without_selection_reports_error` | ✅ | 错误信息含“没有选中的内容”（提示先拖选） |
| 2.5.21 | 没有会话时粘贴给出提示 | `paste_without_session_reports_error` | ✅ | 错误信息含“没有活动的会话” |
| 2.5.22 | 空剪贴板给出提示 | `paste_of_empty_clipboard_reports_error` | ✅ | 错误信息含“剪贴板是空的” |
| 2.5.23 | **默认回滚键组** | `default_scrollback_keys_are_local` | ✅ | `PgUp` / `Home` → `ScrollAction::Page`（本地回滚，不发给远端） |
| 2.5.24 | **Alt+方向键按行回滚** | `alt_arrows_scroll_by_line` | ✅ | `Alt+↑` / `Alt+↓` → `ScrollAction::Line`；普通 `↑` 不在任何组里（交给远端） |
| 2.5.25 | 回滚键可配置 | `scrollback_keys_are_configurable` | ✅ | `scrollback_keys=["ctrl+u"]`、`scroll_line_keys=["shift+up"]` → 命中新配置 |
| 2.5.26 | 回滚键默认在本地消费 | `scrollback_key_is_consumed_locally_by_default` | ✅ | 终端模式下 `PgUp` 不产生转发给远端的动作 |
| 2.5.27 | 鼠标拖选流程不 panic | `mouse_drag_selects_terminal_text` | ✅ | 按下 → 拖动 → 抬起三步走通，`mouse_anchor` 复位 |
| 2.5.28 | **新建主机完整流程（输入→Ctrl+S→保存→重载）** | `new_host_full_flow_saves_persists_and_selects` | ✅ | 从 `HostEditorModal::for_new_host` 开始逐键输入名称/主机/端口，编辑态按 Ctrl+S 产生 `SaveHost`；保存到临时 `config.toml` 后重新 `load` 含新主机、字段正确、id 不与 h1/h2 重复、`selected_host` 指向新下标、状态栏显示“主机已保存” |
| 2.5.29 | **Ctrl+S 编辑态不插入 `s`；其它 Ctrl/Alt 组合不插入字符** | `ctrl_s_while_editing_does_not_insert_s_and_other_ctrl_alt_combo_ignored` | ✅ | `Ctrl+A` / `Alt+X` 字段值不变且模态框保留；编辑态 `Ctrl+S` 关闭模态框并保存，主机名仍为 `example.com`（没有多出 `s`） |
| 2.5.30 | **主机保存校验（空主机 / 非法端口 / 空用户名）** | `host_editor_validation_keeps_modal_and_sets_error` | ✅ | 空主机、端口 `0`/`65536`/`abc`/空、空白用户名分别被拒；不产生 `SaveHost`，模态框保留且 `error` 含对应中文提示 |
| 2.5.31 | **主机编辑 Esc 两段语义** | `host_editor_esc_first_ends_editing_then_cancels` | ✅ | 编辑中首次 Esc 仅退出编辑并保留已输入内容；第二次 Esc 关闭模态框且无动作 |
| 2.5.32 | **编辑主机保留凭据引用** | `editing_host_preserves_credential_refs_in_config` | ✅ | `credential_ref` / `key_passphrase_ref` 经草稿往返与保存后仍保留，重新加载 `config.toml` 后引用一致 |
| 2.5.33 | **默认命令模式；i / Enter 进终端模式，Esc 回命令模式** | `default_mode_is_command_and_i_enters_terminal_esc_returns` | ✅ | 初始 `Mode::Command`；`i` 不产生动作并进入 `Terminal`；终端模式 `Esc` 不发送且回到 `Command`；终端焦点 `Enter` 同样进入 `Terminal` |
| 2.5.34 | 命令模式无语话时 Esc 无操作 | `command_mode_esc_without_session_is_noop` | ✅ | 没有活动会话时命令模式 `Esc` 返回空动作、模式不变 |
| 2.5.35 | **命令模式 h/l/←/→ 焦点导航** | `command_mode_h_l_arrow_move_focus_between_visible_panels` | ✅ | 终端↔侧栏；有 SFTP 时按 终端→侧栏→SFTP→终端 循环，反向 `h` 回退 |
| 2.5.36 | **Tab/Shift+Tab 统一可见面板循环（修复跳过侧栏 bug）** | `current_focus_cycle_tab_shift_tab_include_sidebar` | ✅ | sidebar+terminal 双向循环；sidebar+terminal+sftp 下 `Tab` 依次 终端→侧栏→SFTP→终端，`Shift+Tab` 反向 |
| 2.5.37 | 隐藏面板不进入循环 | `hidden_panels_are_skipped_in_focus_cycles` | ✅ | 侧栏隐藏只留 SFTP：终端↔SFTP；SFTP 也隐藏后 `Tab`/`Shift+Tab` 焦点保持终端 |
| 2.5.38 | 命令模式侧栏 `j/k/g/G/Enter` | `command_mode_sidebar_j_k_g_g_enter` | ✅ | 选中在 0/1 间移动、`G` 到底、`g` 到顶；`Enter` 产生 `Connect(h1)` 并进入终端模式、焦点到终端 |
| 2.5.39 | **命令模式 SFTP 导航与原快捷键保留** | `command_mode_sftp_navigation_and_shortcuts_preserved` | ✅ | `j/k/g/G` 移动选中；`h` 仍切换隐藏文件并刷新（不移焦点）；`u/d/n/r/x/f/.` 产生对应 `Sftp*` 动作；`l`/`←` 移动焦点；`Enter` 进入目录 |
| 2.5.40 | **终端模式 `Ctrl+O` 不拦截、单键不触发全局命令、剪贴板可用** | `terminal_mode_ctrl_o_and_clipboard_work` | ✅ | 终端模式 `Ctrl+O` 不切换侧栏、不改模式；`q`/`b` 不退出/不切侧栏；`Ctrl+Shift+C` 产生 `Action::CopySelection` |
| 2.5.41 | **主机管理单键不抢占其它焦点 / SFTP 原键位** | `host_management_keys_do_not_hijack_other_focuses_or_sftp_keys` | ✅ | 终端焦点 `a/e/d/p/P` 无动作；SFTP 焦点 `d`→`SftpDownload`、`x`→`SftpRemove`、`r`→`SftpRename`、`h` 仍切换隐藏文件且不移焦、`p/P` 不触发密码设置；全局 `R/X/I` 在 SFTP 下仍可用 |
| 2.5.42 | **状态消息存活期内保留、超时清空并强制重绘** | `status_is_kept_within_ttl_and_cleared_after_it` | ✅ | `Info` 在 `STATUS_TTL - 1ms` 时仍保留且不置 `force_redraw`；到 `at + STATUS_TTL` 时清空且 `force_redraw = true` |
| 2.5.43 | **Error 状态比 Info/Success 存活更久** | `error_status_lasts_longer_than_info_and_success` | ✅ | `STATUS_ERROR_TTL(8s) > STATUS_TTL(4s)`；Error 在 4s 时保留、8s 时清空 |
| 2.5.44 | 无状态消息时过期检查无副作用 | `expire_status_without_status_does_nothing` | ✅ | 返回 `false`、不置 `force_redraw` |
| 2.5.45 | **重复触发提示刷新计时** | `repeated_sftp_hint_refreshes_timer` | ✅ | 将旧提示时间回拨到临近过期后再调用 `set_sftp_needs_connection`，新时间刷新且立即过期检查不通过 |
| 2.5.46 | 未连接时按 `s` 产生 ToggleSftp 且不打开面板 | `unconnected_s_key_emits_toggle_sftp_and_does_not_open_panel` | ✅ | 无活动会话按 `s` → `Action::ToggleSftp`，`sftp_visible` 仍为 `false`、`sftp` 仍为 `None` |

### 2.6 SSH 与 SFTP 工具函数（8 个测试 / 7 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.6.1 | `~` 展开 | `ssh::tests::expand_tilde_keeps_absolute_paths` | ✅ | 绝对路径原样保留；`~/.ssh/id_ed25519` 展开到 home 下 |
| 2.6.2 | 主机密钥结论文案 | `ssh::tests::verdict_descriptions_are_readable` | ✅ | 三种结论各有清晰中文描述，且不含敏感信息 |
| 2.6.3 | `~/.ssh/config` 解析 | `ssh_config::tests::parses_entries` | ✅ | 正确解析 `Host/HostName/Port/User/IdentityFile`，注释与空行被忽略 |
| 2.6.4 | 通配符识别与跳过 | `ssh_config::tests::wildcards_are_detected_and_skipped` | ✅ | `Host *` 被识别为通配符并跳过；导入结果 2 个主机，认证方式为 `key_or_password` |
| 2.6.5 | 空输入 | `ssh_config::tests::empty_input_yields_nothing` | ✅ | 返回空列表，不 panic |
| 2.6.6 | 远程路径归一化 | `sftp::tests::normalize_handles_parent_and_current` | ✅ | `/a/b/../c`→`/a/c`、`/a/./b`→`/a/b`、`/..`→`/`、`a/b/../..`→`.` |
| 2.6.7 | 远程路径拼接 / 取名 / 取父目录 | `sftp::tests::join_remote_avoids_double_slash`、`remote_path_helpers` | ✅ | `/tmp` + `x` → `/tmp/x`；`/tmp/` + `x` → `/tmp/x`；`/a/b/c.txt` 的父目录为 `/a/b` |

### 2.7 可配置按键 `src/keybind.rs`（8 个测试 / 8 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.7.1 | `Ctrl+字母` 解析 | `parses_ctrl_plus_letter` | ✅ | `"ctrl+o"` → `Char('o') + CONTROL`，并能命中对应的按键事件 |
| 2.7.2 | **大小写不敏感** | `parsing_is_case_insensitive` | ✅ | `"CTRL+O"` 与 `"ctrl+o"` 解析结果完全相同 |
| 2.7.3 | 命名键与功能键 | `parses_space_and_named_keys` | ✅ | `space`/`pgup`/`pgdn`/`home`/`f5`/`alt+up` 均正确解析 |
| 2.7.4 | **非法配置给出清晰错误** | `invalid_config_has_clear_error` | ✅ | 缺少主键 / 未知修饰键 / 未知按键 / 空串，各有对应中文原因 |
| 2.7.5 | 修饰键**精确匹配** | `modifiers_must_match_exactly` | ✅ | `ctrl+o` 不命中 `Ctrl+Shift+O`、`Alt+Ctrl+O`、无修饰键的 `o` |
| 2.7.6 | 可读标签 | `label_is_readable` | ✅ | `Ctrl+O`、`Ctrl+Space`、`Alt+Up`、`PgUp` |
| 2.7.7 | 批量解析跳过坏条目 | `parse_specs_skips_broken_entries` | ✅ | 3 条输入 → 2 个可用键 + 1 条错误信息 |
| 2.7.8 | **回滚键组的单键 / 组合键解析** | `plain_single_keys_parse_for_scrollback_lists` | ✅ | `pgup` / `enter` 解析为无修饰 `KeySpec`；`shift+pgup` 带 Shift；`ctrl+alt+o`/`alt+o` 在通用解析中合法；`ctrl+nope` 仍报未知按键 |

### 2.8 剪贴板后端 `src/clipboard.rs`（6 个测试 / 7 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.8.1 | **后端可替换（trait）+ 读写调用** | `memory_clipboard_roundtrips` | ✅ | 注入假的 `MemoryClipboard`：写入 `"world"` 被记录，读出预置的 `"hello"` |
| 2.8.2 | 后端失败时有明确错误 | `failing_clipboard_reports_error` | ✅ | 假的失败后端 → `copy` / `paste` 都返回 `Err`（带中文原因） |
| 2.8.3 | **OSC 52 编码** | `osc52_is_base64_encoded` | ✅ | `\x1b]52;c;` 开头、`\x07` 结尾，内容是 base64（`hi` → `aGk=`） |
| 2.8.4 | OSC 52 支持 Unicode | `osc52_encodes_unicode` | ✅ | 中文按 UTF-8 编码后 base64 |
| 2.8.5 | **无显示环境不崩溃** | `system_clipboard_never_panics` | ✅ | 没有 `pbcopy`/`xclip`/`wl-copy` 时，`copy`/`paste` 或成功或返回明确错误，**不 panic** |
| 2.8.6 | Linux 命令优先级 | `linux_command_lists_are_prioritised` | ✅ | 复制/粘贴候选里都包含 `xclip`（Wayland 下优先 `wl-copy`/`wl-paste`） |
| 2.8.7 | 平台后端选择 | `cfg(target_os = "macos")` | ✅ | macOS 走 `pbcopy`/`pbpaste`；其它平台走 `wl-copy`/`xclip`/`xsel` + OSC 52 兜底（**Linux 测试不依赖 macOS 命令**） |

### 2.9 菜单定义 `src/menu.rs`（3 个测试 / 3 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.9.1 | 每个菜单都有菜单项 | `menu::tests::every_menu_has_items` | ✅ | 顶部 4 个菜单与主机 / SFTP 两个上下文菜单都不为空 |
| 2.9.2 | **顶部菜单覆盖需求命令** | `menu::tests::top_menus_cover_required_commands` | ✅ | 会话含重连/断开/退出；主机含新建/编辑/删除/导入/设置登录密码/设置私钥口令；视图含侧栏、SFTP、切换焦点；帮助含帮助说明 |
| 2.9.3 | **上下文菜单覆盖需求命令** | `menu::tests::context_menus_cover_required_commands` | ✅ | 主机右键含连接/编辑/删除/设置登录密码/设置私钥口令/复制地址；SFTP 右键含下载/上传/重命名/删除/新建目录/刷新/隐藏文件开关 |

---

## 3. 集成测试（70 个测试）

> 全部基于**本机临时 sshd**（见 §0 夹具说明）。
>
> 下表的编号是**验证点**，一个测试用例可能覆盖多个验证点（例如 3.1.2–3.1.4 都来自
> `public_key_auth_and_output_rendering` 这一个用例）；各小节标题里的“测试 / 验证点”
> 两个数字分别对应 `cargo test` 的用例数与下方的验证点行数。

### 3.1 SSH 连接与渲染 `tests/ssh_integration.rs`（5 个测试 / 9 个验证点）

| # | 功能点 | 测试方法 / 命令 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 3.1.1 | **私钥认证连接** | `cargo test --test ssh_integration public_key_auth_and_output_rendering` | ✅ | 用临时客户端密钥连接临时 sshd 成功；`echo WTUI_MARKER_1` 的回显出现在终端可见行中 |
| 3.1.2 | **远端中文渲染** | 同上 | ✅ | `printf '\344\270\255\346\226\207\n'` 输出 `中文`，屏幕可见行包含 `中文` |
| 3.1.3 | **颜色 / 粗体映射到 ratatui** | 同上 | ✅ | 遍历 TestBackend 单元格，找到符号 `R` 的格子满足 `fg==Color::Red && modifier 含 BOLD` |
| 3.1.4 | **宽字符占位正确** | 同上 | ✅ | `中文X` 渲染后，`中` 在第 x 列、第 x+1 列为占位空格，ASCII `X` 紧随其后不串行 |
| 3.1.5 | **resize 通知远端** | `cargo test --test ssh_integration resize_is_forwarded_to_remote` | ✅ | 初始 `stty size` → `24 80`；`term.resize(120,40)` + `window_change` 后 → `40 120` |
| 3.1.6 | **主机密钥 TOFU：首次放行** | `host_key_tofu_records_then_rejects_mismatch` | ✅ | 首次连接（无已知指纹）成功建立会话 |
| 3.1.7 | **主机密钥不一致：拒绝连接** | 同上 | ✅ | 第二次用伪造指纹连接 → 报错含“主机密钥校验失败”，**连接被拒绝**（而不是继续用） |
| 3.1.8 | 主机密钥结论文案 | `host_key_verdict_variants_are_described` | ✅ | 首次连接 / 校验通过 / 不一致 三种文案 |
| 3.1.9 | **错误私钥被拒** | `wrong_key_is_rejected` | ✅ | 使用不在 `authorized_keys` 中的密钥 → 报错含“认证失败”，且**不会**退化成索要密码（无挂起） |

### 3.2 SFTP `tests/sftp_integration.rs`（2 个测试 / 9 个验证点）

| # | 功能点 | 测试方法 / 命令 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 3.2.1 | **与 shell 复用同一条 SSH 连接** | `cargo test --test sftp_integration` | ✅ | 用会话里的 `handle` 打开 `sftp` 子系统成功（未新建 TCP 连接） |
| 3.2.2 | **列目录** | 同上 | ✅ | 列出家目录，目录在前、文件按名排序 |
| 3.2.3 | **隐藏文件开关** | `sftp_hidden_files_toggle` | ✅ | `list(home,false)` 不含 `.wtui-hidden`；`list(home,true)` 含 |
| 3.2.4 | **新建目录** | `sftp_upload_download_mkdir_rename_remove` | ✅ | `mkdir` 后重新列目录能看到新目录且 `is_dir==true` |
| 3.2.5 | **上传 + 内容逐字节比对** | 同上 | ✅ | 上传 `wtui-sftp-payload-中文`，下载回来 `assert_eq!(got, payload.as_bytes())` —— **字节完全一致** |
| 3.2.6 | **文件大小校验** | 同上 | ✅ | 列表中该文件 `size == payload.len()` |
| 3.2.7 | **重命名** | 同上 | ✅ | `rename` 后列表里出现 `renamed.txt` |
| 3.2.8 | **删除（文件）** | 同上 | ✅ | `remove` 后列表里不再出现 |
| 3.2.9 | **删除（目录）** | 同上 | ✅ | `remove` 目录成功 |

### 3.3 密码认证与密码弹窗 `tests/password_prompt.rs`（6 个测试 / 8 个验证点）

| # | 功能点 | 测试方法 / 命令 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 3.3.1 | **密码认证成功** | `cargo test --test password_prompt password_authentication_succeeds_with_correct_password` | ✅ | 临时用户 + 一次性口令 `wtui-once-9f2b7c` → 连接成功；测试结束删除该用户 |
| 3.3.2 | **密码错误被拒** | `password_authentication_fails_with_wrong_password` | ✅ | 错误口令 → 报错含“认证失败”，不挂起 |
| 3.3.3 | **远端提示密码 → 弹出凭据列表（绑定凭证置顶）** | `shell_password_prompt_pops_up_once_and_sends_correct_password` | ✅ | 远端执行 `printf 'Password: '; read -r x; echo GOT:$x`，App 检测到提示并弹出 `Modal::Credentials`；绑定凭证显示 `root@test（root）` 并置顶/默认选中，其它凭据随后、手动输入最后 |
| 3.3.4 | **同一提示只弹一次** | 同上 | ✅ | 再次触发检测（`dirty=true`）→ `detect_password_prompt()` 返回 `false` |
| 3.3.5 | **绑定命名凭证：凭证用户名 + 密码认证，协议层仍先弹窗** | `bound_named_credential_authenticates_with_credential_username_and_password` | ✅ | 临时 sshd + 临时用户：主机 `username` 故意写错，绑定凭证 `生产机` 的 `username` 为临时用户；连接任务发出 `NeedCredential` 后弹窗，`selected==0`、首项 `生产机（<user>）`，弹窗期间任务未完成（绝不自动发送）；用户显式选择后才用凭证用户名+密码认证成功 |
| 3.3.6 | **旧 host_id 凭据兼容认证** | `legacy_host_id_credential_still_authenticates_with_host_username` | ✅ | 凭据库 key 为 host id、条目无 username（只读 `legacy@oldhost` 名称）；有效用户名回退 `host.username`；弹窗显示名称、选中后认证成功 |
| 3.3.5 | **选中后发送正确密码** | 同上 | ✅ | 选中凭据后远端收到 `GOT:wtui-once-9f2b7c` |
| 3.3.6 | 提示正则行为 | `prompt_regex_matches_expected_lines` | ✅ | 命中 `Password:` / `user@host's password: ` / `请输入密码：` / `[sudo] password for root:`；不命中普通输出行与 `password is not asked here` |

### 3.4 界面 `tests/ui_tests.rs`（25 个测试 / 25 个验证点，ratatui `TestBackend`；item 10 后为 31 个，新增见 §13）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 3.4.1 | **侧栏显示主机名与 `user@host:port`** | `sidebar_shows_host_name_and_target` | ✅ | 屏幕缓冲区包含 `alpha`、`root@10.0.0.1:22`、`beta`、`admin@10.0.0.2:2222` |
| 3.4.2 | **状态栏内容** | `status_bar_shows_host_and_shortcut_hint` | ✅ | 包含 `主机`、`状态`、`?=帮助`、`b=侧栏`、`离线`（不再出现 `Ctrl+O`） |
| 3.4.3 | **双击连接（真实布局命中）** | `double_click_on_host_row_triggers_connect` | ✅ | 渲染一帧拿到真实主机行矩形 → 合成鼠标按下事件 → 第一次只选中、第二次产生 `Action::Connect{host_id:"h1"}` |
| 3.4.4 | 终端区域双击不误连 | `click_outside_host_list_does_not_connect` | ✅ | 在终端区双击 → 无动作 |
| 3.4.5 | **帮助弹窗内容** | `help_modal_renders_shortcut_list` | ✅ | 包含 `q 退出`、`b 开关侧栏`、`s 开关 SFTP`、`p 设置登录密码`、`P 设置私钥口令`、`PgUp`、`SFTP`、`Cmd+C`、`上一级`、`确认框`；不含 `leader` |
| 3.4.6 | **主机编辑弹窗字段** | `host_editor_modal_renders_fields` | ✅ | 包含 `名称`、`主机`、`私钥路径` |
| 3.4.7 | **远端输出上屏** | `remote_output_is_drawn_on_screen` | ✅ | 真实 sshd 会话里 `echo UI_MARKER_OK` 的输出出现在 TestBackend 屏幕缓冲区 |
| 3.4.8 | 侧栏可折叠 | `sidebar_can_be_folded` | ✅ | 命令模式按 `b` 后 `layout.sidebar == None`；再按 `b` 恢复 |
| 3.4.9 | 焦点切换 | `focus_switches_between_terminal_and_sidebar` | ✅ | 侧栏焦点下 `↓` 选中第 2 项、`Enter` 产生 `Action::Connect` |
| 3.4.10 | **旧配置带 leader 仍能加载并显示单键提示** | `legacy_leader_config_still_loads_and_shows_single_key_hint` | ✅ | 临时配置写 `leader = "ctrl+space"` → `AppConfig::load` 成功、启动无错误状态；状态栏显示 `?=帮助`，界面无 `leader` 字样 |
| 3.4.11 | **状态栏显示模式与焦点，焦点面板高亮** | `status_bar_shows_mode_and_focus` | ✅ | 初始状态栏含 `模式 命令` / `焦点 终端`；切换焦点侧栏、模式终端后显示 `侧栏` / `终端`，侧栏标题出现 `▶ 主机` |
| 3.4.12 | **帮助弹窗包含模式 / 原始 ESC / 会话切换说明** | `help_modal_documents_vim_modes_and_raw_esc` | ✅ | 帮助文本含“命令”“终端”“0x1b”“[ / ]”“Tab / Shift+Tab”“上一级”“确认框”，内容未被裁切 |
| 3.4.13 | **主机编辑错误行渲染** | `host_editor_error_is_rendered` | ✅ | `error = Some("主机地址不能为空")` 时弹窗显示“错误”与具体中文错误 |
| 3.4.14 | **真实会话下的模式编码、ESC、单键与 PgUp/PgDn** | `vim_modes_with_live_session_send_expected_bytes` | ✅ | 真实临时 sshd：命令模式 `Esc` 产生 `SendInput{bytes:[0x1b]}`；终端模式 `Esc` 不发送并回命令模式；`x` → `b"x"`、`Tab` → `b"\t"` 且焦点不变、`[` → `b"["`；终端模式 `Ctrl+O` → `b"\x0f"` 且侧栏不变；命令模式 `Ctrl+O` 无动作；命令模式 `b` 折叠/恢复侧栏；命令模式终端焦点 `PgUp`/`PgDn` → `ESC[5~`/`ESC[6~` 且不触发本地回滚；终端模式 `PgUp` 留在本地回滚（无动作、`display_offset` 增加）；命令模式 `k/j/g/G` 本地回滚并验证 `display_offset` |

| 3.4.15 | **超长状态消息截断，固定字段与右侧提示保留** | `status_bar_keeps_fixed_fields_and_hint_with_long_status` | ✅ | 120 列下长状态消息：固定字段均保留、右侧退化为紧凑提示 `?=帮助`，状态文本以 `…` 截断且不完整溢出；240 列下完整状态与 `?=帮助`/`q=退出` 完整显示 |
| 3.4.16 | **状态过期后界面恢复右侧提示** | `status_bar_restores_hint_after_status_expires` | ✅ | 有“已保存”时仍保留 `q=退出`；过期后状态消失，`?=帮助`/`q=退出` 仍在 |
| 3.4.17 | **未连接触发 SFTP 提示，过期后恢复** | `sftp_hint_when_unconnected_expires_and_restores_bar` | ✅ | 按 `s` → `ToggleSftp`、面板未开；显示“请先连接到一个主机”且固定字段/提示保留；存活期内仍在；过期后提示消失、右提示完整 |
| 3.4.18 | 窄窗口按原逻辑省略右提示不崩溃 | `narrow_status_bar_omits_hint_without_panicking` | ✅ | 80 列有状态消息时固定字段仍在、不显示 `q=退出` |
| 3.4.19 | **状态栏整行统一背景、右提示右对齐** | `status_bar_row_has_unified_background_and_right_aligned_hint` | ✅ | 120 列无状态：末行显示宽度恰为 120、以 `q=退出 ` 结尾；除固定字段标签底色外整行（含右提示与填充空格）背景均为 `Rgb(24,24,24)`，最右单元格为统一背景 |
| 3.4.20 | **无状态消息也填满整行背景** | `status_bar_without_status_fills_whole_row_with_background` | ✅ | 无状态消息时末行宽度恰为 120、固定字段与完整右提示齐全、最右单元格与整行背景统一 |
| 3.4.21 | **长状态消息 + 宽窗口单行不重叠** | `status_bar_long_status_stays_on_one_line_without_overlapping_hint` | ✅ | 120 列长中文消息：末行恰为 120 列，固定字段保留，消息以 `…` 截断，紧凑提示 ` ?=帮助 ` 右对齐，省略号列早于提示起始列，右提示区保持统一背景 |
| 3.4.22 | **窄窗口无右提示但整行背景一致** | `narrow_status_bar_omits_hint_but_keeps_whole_row_background` | ✅ | 80/90 列：末行宽度等于窗口宽度、无 `?=帮助`/`q=退出`、最右单元格为统一背景、整行无 Reset 缺口 |
| 3.4.23 | **CJK 宽度与极小宽度不 panic** | `status_bar_handles_cjk_messages_and_tiny_widths_without_panicking` | ✅ | 100 列中文长消息按显示宽度截断为 100 列并带 `…`、背景统一；宽度 0/1/2/3/5/10/40/90/91 渲染均不 panic，≥10 列时状态行填满整行 |

| 3.4.24 | **帮助更新凭证管理与掩码说明** | `help_modal_documents_credentials_management_and_masks` | ✅ | 帮助含 `C 凭证管理`、`p 设置登录密码`、`P 设置私钥口令`、`凭证管理：n 新建`，最后一行“确认框”仍可见 |
| 3.4.25 | **侧栏/主机编辑器使用凭证用户名和名称** | `sidebar_and_editor_use_credential_username_and_name` | ✅ | 主机 `username=stale` 但凭证用户名为 `deploy`：侧栏显示 `deploy@10.0.0.1:22` 不显示 `stale@...`；主机编辑器显示 `凭证` 字段与绑定名 `生产机`，未绑定显示 `（无）` |

> 说明：界面文本断言使用“按显示宽度跳过宽字符占位格”的提取函数（`tests/ui_tests.rs::lines`），
> 因此中文不会被误拆成 `主 机`。

### 3.5 鼠标菜单与弹窗点击 `tests/mouse_menu.rs`（32 个测试 / 32 个验证点，ratatui `TestBackend`；item 10 后为 35 个，新增见 §13）

> 全部基于真实布局：`TestBackend` 渲染一帧 → 读取 `App.layout` 记录的矩形 →
> 合成 crossterm 鼠标事件（`MouseEventKind::Down(Left/Right)`、`CONTROL` 修饰键）打在矩形中心 →
> 断言产生的 `Action` 与状态变化；每次交互后重新渲染更新布局。

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 3.5.1 | **菜单条只占 1 行且不遮挡状态栏** | `menu_bar_is_one_row_and_does_not_cover_status_bar` | ✅ | 屏幕包含 会话/主机/视图/帮助；`menu_bar.height==1`、终端从 y=1 开始、状态栏 y=23 且显示单键提示 `?=帮助` |
| 3.5.2 | **点击菜单条展开下拉，点击菜单项触发 Action** | `clicking_menu_bar_opens_dropdown_and_item_triggers_action` | ✅ | 点击“视图”菜单条 → 记录菜单弹层与 3 个菜单项矩形，屏幕出现下拉项；点击“显示/隐藏 SFTP”产生 `Action::ToggleSftp` |
| 3.5.3 | 主机菜单“新建”触发 `NewHost` | `host_menu_new_host_triggers_action` | ✅ | 点击“主机”→“新建”产生 `Action::NewHost`；下拉含导入/设置登录密码/设置私钥口令等项 |
| 3.5.4 | 会话菜单重连/断开/退出 | `session_menu_actions_and_quit` | ✅ | 分别产生 `Reconnect`、`Disconnect`；点击“退出”设置 `quit=true` |
| 3.5.5 | 视图菜单侧栏开关与切换焦点 | `view_menu_sidebar_toggle_and_cycle_focus_work_directly` | ✅ | 点击后 `sidebar_visible` 变为 false（重绘后 `layout.sidebar==None`）；切换焦点从终端循环到侧栏 |
| 3.5.6 | 帮助菜单打开帮助/关于弹窗 | `help_menu_opens_help_and_about_modals` | ✅ | “帮助/按键说明” → `Modal::Help`；“关于” → `Modal::Message` |
| 3.5.7 | **点击菜单外关闭且不穿透** | `clicking_outside_menu_closes_it_without_triggering_underlying_click` | ✅ | 菜单打开时点击主机行：菜单关闭、无动作、`selected_host` 保持 0（不误选主机） |
| 3.5.8 | 再次点击同一菜单名关闭 | `clicking_same_menu_title_toggles_menu_closed` | ✅ | 点击已展开的“帮助”菜单名 → `menu==None` |
| 3.5.9 | **Esc 关闭菜单** | `esc_closes_menu` | ✅ | 菜单打开时按 `Esc` → `menu==None`，无动作 |
| 3.5.10 | **键盘操作菜单** | `menu_keyboard_navigation_arrows_enter_and_left_right` | ✅ | `↓` 选中第二项、`Enter` 触发 `ToggleSftp`；`→` 从“会话”切到“主机”、`Enter` 触发 `NewHost` |
| 3.5.11 | **主机行右键菜单与“编辑”** | `host_row_right_click_opens_context_menu_and_edit_triggers_action` | ✅ | 右键第 2 行：选中 `selected_host==1`、菜单为 `HostContext`、锚点为点击坐标；点击“编辑”产生 `Action::EditHost` |
| 3.5.12 | 主机右键连接/删除 | `host_context_menu_connect_and_delete_trigger_actions` | ✅ | 右键主机 0 点“连接”产生 `Connect{host_id:"h1"}`；右键主机 1 点“删除”产生 `DeleteHost` |
| 3.5.13 | **Ctrl+左键等价右键** | `ctrl_left_click_on_host_row_is_equivalent_to_right_click` | ✅ | Ctrl+左键打开 `HostContext` 并选中主机；再次 Ctrl+左键不误触发连接；点击“设置登录密码”产生 `SetHostPassword` |
| 3.5.14 | **复制地址复用剪贴板** | `host_context_copy_address_uses_clipboard` | ✅ | 注入测试剪贴板：点击“复制地址”后剪贴板收到 `root@10.0.0.1:22`，状态栏显示“已复制地址…” |
| 3.5.15 | **SFTP 行右键菜单项触发动作** | `sftp_row_right_click_menu_items_trigger_file_actions` | ✅ | 右键 SFTP 行后依次点击 下载/上传/重命名/删除/新建目录/刷新，分别产生对应 `Action::Sftp*`（下载携带选中文件路径 `/home/user/a.txt`） |
| 3.5.16 | SFTP 右键选中行与隐藏文件开关 | `sftp_row_right_click_selects_row_and_toggles_hidden_files` | ✅ | 右键第 2 行更新 `panel.selected==1`；点击“隐藏文件开关”翻转 `show_hidden` 并产生 `SftpRefresh` |
| 3.5.17 | **确认框确定/取消可点击** | `confirm_modal_ok_and_cancel_buttons_are_clickable` | ✅ | 点击“确定”→ `Action::ConfirmAction(DeleteHost("h1"))` 且关闭；点击“取消”→ 无动作并关闭 |
| 3.5.18 | **凭据列表单击行即选中并确认** | `credentials_modal_row_click_selects_and_confirms` | ✅ | 点击“手动输入密码…”行 → `PickCredential(Manual)`；点击已保存凭据行 → `Vault("cred1")`；点击“取消” → `CancelCredential` |
| 3.5.19 | **主机编辑字段行与保存/取消按钮** | `host_editor_modal_rows_and_save_cancel_buttons_are_clickable` | ✅ | 7 个字段行可点；点击第 4 行后 `field==3` 且 `editing==false`；点击“保存”产生 `SaveHost{draft.username:"root",is_new:false}`；点击“取消”无动作关闭 |
| 3.5.20 | 文本输入与帮助弹窗按钮 | `text_input_and_help_modals_have_clickable_buttons` | ✅ | 输入框点击“确定”→ `SubmitTextInput{input:"mydir", target:SftpMkdir{session:3}}`；点击“取消”关闭；帮助弹窗点击“关闭”关闭 |
| 3.5.21 | 弹窗点击不穿透底层 | `clicks_outside_modal_do_not_leak_to_underlying_ui` | ✅ | 确认框打开时点击主机行：`selected_host` 不变、确认框仍在 |
| 3.5.22 | **resize 后菜单命中位置正确** | `menu_hit_rects_follow_terminal_resize` | ✅ | 100×24 打开视图菜单后缩到 60×16 重绘：弹层不越界，按新矩形点击仍触发 `ToggleSftp` |
| 3.5.23 | **resize 后模态框按钮位置正确** | `modal_button_rects_follow_terminal_resize` | ✅ | 确认框在 100×24 → 60×16 重绘后：模态框不越界，点击新的“确定”按钮仍触发确认动作 |
| 3.5.24 | **原有主机单击/双击回归** | `existing_host_click_and_double_click_still_work_with_menu_bar` | ✅ | 加入菜单条后单击只选中、双击仍产生 `Connect{host_id:"h1"}` |
| 3.5.25 | **原有滚轮/终端拖选回归** | `terminal_mouse_wheel_and_drag_are_not_intercepted_by_menu_features` | ✅ | 终端区滚轮产生 `Action::None`；按下/拖动/抬起流程通过且不误开菜单 |
| 3.5.26 | 上下文菜单项数量 | `host_and_sftp_context_menus_have_expected_item_count` | ✅ | 主机右键 6 项、SFTP 右键 7 项、会话 3 项、主机 6 项、视图 3 项、帮助 2 项 |
| 3.5.27 | **鼠标点击保存也执行校验** | `host_editor_mouse_save_validates_and_keeps_modal_on_error` | ✅ | 空主机点击“保存”→ 无 `SaveHost`、弹窗保留并显示“错误”中文提示；修正主机后再次点击“保存”→ 产生 `SaveHost` 并关闭 |

---

| 3.5.28 | **凭证管理鼠标：行选中 / 新建 / 编辑 / 删除按钮 / 确认 / 取消 / 被引用阻止** | `credential_manager_mouse_click_rows_buttons_and_delete_policy` | ✅ | 弹窗列出名称/用户名/密码 `已存***`/引用数且无明文；点击行切换选中；点击「删除」进入确认，点「取消」恢复列表；被引用凭证点「删除」显示 `1 台主机引用`/`无法删除` 且不进入确认；未引用凭证点「删除」→「删除」产生 `Action::DeleteCredential{id:"cred-2"}`；点「新建」打开编辑框、点「取消」回凭证管理 |
| 3.5.29 | **凭证编辑鼠标：掩码 / 校验错误 / 保存 / 编辑态清除开关** | `credential_editor_mouse_pwd_mask_validation_and_save` | ✅ | 新建弹窗 4 个字段行；点击密码行 + Enter 输入 `MOUSEPW123` 后屏幕只有 `**********`；空名称点「保存」保留弹窗并显示“凭证名称不能为空”；填好后点「保存」产生 `SaveCredential` 并持久化；编辑已有凭证 6 行含「清除已存密码 / 清除已存口令」、`留空保持原密码`，且不显示旧密码明文 |
| 3.5.30 | **主机编辑器点击凭证行打开选择列表并鼠标选择/内联新建** | `host_editor_credential_row_click_opens_chooser_and_mouse_selects` | ✅ | 主机编辑器 8 行；点击第 8 行打开选择列表（`生产（deploy）`、`新建凭证…`、`不使用凭证 / 手动输入`）；点击凭证行回到主机编辑器并同步 `credential_ref`/用户名/凭证名；点击「新建凭证…」行进入内联新建并预填用户名；点「取消」回主机编辑器 |
| 3.5.31 | **主机菜单凭证管理入口可点击** | `top_host_menu_has_manage_credentials_item` | ✅ | 主机下拉含 `凭证管理…`，点击产生 `Action::ManageCredentials` |
| 3.5.32 | **文本输入密码/口令掩码显示** | `password_text_input_modals_render_masked` | ✅ | `ManualPassword` 与 `SetHostKeyPassphrase` 的 `TextInputModal` 渲染为 `*` 串，屏幕不含明文；凭据选择列表显示 `生产（deploy）` 与 `手动输入密码…` |

---

## 4. 真实二进制 PTY 冒烟测试

| # | 步骤 | 结果 | 证据摘要 |
| --- | --- | --- | --- |
| 4.0a | **凭据库创建**（真实二进制，主密码提示 → 输入 → 建库） | ✅ | 日志：`PASS-0a 凭据库已创建（0600，文件内无明文主密码）`；文件权限 `0600`，扫描文件**找不到明文主密码** |
| 4.0b | **错误主密码被拒绝** | ✅ | 日志：`PASS-0b 错误主密码被明确拒绝`；第二次启动输入错误主密码 → 屏幕出现“主密码错误”，随后可用正确主密码解锁 |
| 4.1 | 启动临时 sshd（`127.0.0.1:<随机高位端口>`） | ✅ | 日志：`[pty-smoke] 临时 sshd 已启动：127.0.0.1:<port>` |
| 4.2 | 生成指向该 sshd 的 `config.toml`，用 **PTY** 启动真实二进制 `wtui --no-vault --config …`（40×120） | ✅ | — |
| 4.3 | **抓屏断言主机列表已渲染** | ✅ | 日志：`PASS-1 主机列表已渲染（能看到 smokehost）`；画面含 `┌ 主机 ─…┐` 与 `smokehost  root@127.0.0.1:…` |
| 4.4 | **鼠标点击菜单条**：发送 SGR 鼠标点击顶部“帮助”菜单展开下拉，再点击第一项“帮助/按键说明” | ✅ | 日志：`PASS-1b 顶部菜单条鼠标点击展开下拉并触发帮助弹窗`；抓屏出现帮助弹窗“全局快捷键”，随后 `Esc` 关闭 |
| 4.5 | **无 leader 单键新建主机并保存**：命令模式按 `b` 两次开关侧栏 → `l`（焦点到侧栏）→ `a` 打开“新建主机”，输入名称 `smoke2` / 主机 `10.1.2.3` / 端口 `2200`，在编辑端口时按 `Ctrl+S` | ✅ | 日志：`PASS-1c 新建主机已通过 Ctrl+S 保存并写入 config.toml（端口 2200）`；状态栏出现“主机已保存”，重新读取 `config.toml` 含 `name = "smoke2"`、`host = "10.1.2.3"`、`port = 2200`（没有多出 `s`） |
| 4.6 | **命令模式焦点与会话连接**：`g`（选第一台 smokehost）→ `Enter`（连接并进入终端模式） | ✅ | 日志：`PASS-2 已通过命令模式侧栏 Enter 连接（进入终端模式）`；状态栏出现“已连接到” |
| 4.7 | **模式切换**：终端模式按 `Esc` → 退回命令模式；再按 `i` → 进入终端模式 | ✅ | 日志：`PASS-2b 终端模式 Esc 退回命令模式`、`PASS-2c 命令模式 i 进入终端模式`；抓屏状态栏模式标签按预期变化 |
| 4.8 | 在终端模式执行 `echo PTY_SMOKE_OK`，**抓屏**验证 | ✅ | 日志：`PASS-3 远端输出已渲染到屏幕（PTY_SMOKE_OK）` |
| 4.9 | 退出（`Esc` 回命令模式 → `q`）并清理 | ✅ | 日志：`全部通过`；脚本 `finally` 中杀掉进程、结束 sshd、删除临时目录 |

命令：

```bash
python3 scripts/pty_smoke.py                     # 调试版（目标步骤 4.0a–4.9 全部通过）
python3 scripts/pty_smoke.py --binary target/release/wtui   # 发布版（同样通过）
```

---

## 5. `cargo test` 汇总

```text
     Running unittests src/lib.rs
running 135 tests
test result: ok. 135 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.67s

     Running unittests src/main.rs
running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/mouse_menu.rs
running 32 tests
test result: ok. 32 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.05s

     Running tests/password_prompt.rs
running 6 tests
test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.76s

     Running tests/sftp_integration.rs
running 2 tests
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.31s

     Running tests/ssh_integration.rs
running 5 tests
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.25s

     Running tests/ui_tests.rs
running 25 tests
test result: ok. 25 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.55s

   Doc-tests windterm_tui
running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

**item 9 时合计：205 个测试，205 通过，0 失败；item 10 最新合计：229 个测试，229 通过，0 失败（见 §13）。**

静态检查：

```
$ cargo clippy --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s)

$ cargo fmt --check
（无输出）
```

---

## 6. 需求条目对照表

| 需求 | 实现位置 | 测试覆盖 | 结论 |
| --- | --- | --- | --- |
| 1. 布局：左终端 + 右可折叠侧栏（主机名 + `user@host:port`） | `src/ui.rs::compute_layout` / `draw_sidebar` | 3.4.1、3.4.8、2.2.5 | ✅ |
| 2. 主机增删改 + 保存用户名/密码/私钥路径/口令 + 配置与凭据分离 + 导入 `~/.ssh/config` | `src/app.rs`（主机编辑弹窗）、`src/vault.rs`、`src/ssh_config.rs` | 2.2.2、2.2.3、2.1.3、2.6.3、2.6.4、3.4.6 | ✅ |
| 3. 双击连接（鼠标捕获、500 ms 判定，连接后进入终端模式）、Enter 连接、断开/重连、多会话切换（命令模式 `[` / `]`） | `src/app.rs::handle_mouse` / `handle_key`、`src/main.rs::exec_action` | 2.5.1–2.5.5、2.5.8、3.4.3、3.4.4、3.4.9、3.4.14、4.3–4.8 | ✅ |
| 4. 凭据加密保存（Argon2id + AEAD、0600、无明文、无密码也能用） | `src/vault.rs`、`src/main.rs::unlock_vault` | 2.1.1–2.1.8 | ✅ |
| 5. 密码弹窗（协议层 + 远端 shell 提示、可配置正则、覆盖 sudo/su/嵌套 ssh、绝不自动发送、Esc 取消、不重复弹） | `src/app.rs::detect_password_prompt` / `open_credential_picker` / `apply_credential`、`src/main.rs` | 3.3.3–3.3.6、2.2.6、2.5.6 | ✅ |
| 6. 终端渲染（alacritty_terminal、damage 脏行、颜色/样式/宽字符/alt screen/光标、resize + window-change、回滚） | `src/term.rs` | 2.4.1–2.4.12、3.1.2–3.1.5 | ✅ |
| 7. 键盘输入编码（字符/Ctrl/方向键随 TermMode/Home/End/PgUp/PgDn/F1-F12/Alt/UTF-8/bracketed paste/复制粘贴），冲突键设计与 README | `src/keys.rs`、`README.md` §4 | 2.3.1–2.3.14、3.4.5 | ✅ |
| 8. SFTP 浏览器（展开收起、家目录、`..`、切目录、隐藏文件开关、上传/下载/新建/重命名/删除（确认）/刷新、复用同一连接、进度） | `src/sftp.rs`、`src/ui.rs::draw_sftp` | 3.2.1–3.2.9、2.6.6–2.6.7 | ✅ |
| 9. 状态栏 / 错误提示（当前主机、连接状态、当前目录、焦点、模式、快捷键；连接失败/认证失败/主机密钥不一致清晰提示不崩溃；TOFU） | `src/ui.rs::draw_status`、`src/main.rs::handle_ssh_event`、`src/ssh.rs` | 3.4.2、3.4.11、3.1.7、3.1.9、3.3.2、2.6.2 | ✅ |
| 10. **去掉 leader，改为命令模式单键**（全局 `?` `q` `b` `s` `R` `X` `I`；侧栏 `a` `e` `d` `p` `P`；旧配置 `leader` 字段忽略；状态栏 / 帮助 / README 更新；Ctrl+O 不再被拦截） | `src/app.rs::handle_command_key` / `handle_sidebar_command_key` / `handle_terminal_command_key`、`src/config.rs`、`src/ui.rs`、`README.md` §4.1–4.3 | 2.2.7、2.5.6–2.5.7、2.5.12–2.5.14、2.5.41、3.4.2、3.4.5、3.4.8、3.4.10、3.4.14、4.5–4.6、4.9 | ✅ |
| 11. **真正的复制 / 粘贴**（鼠标拖选 + 高亮；`Ctrl+Shift+C/V` 与 `Cmd+C/V`；剪贴板后端可替换；macOS `pbcopy`、Linux `wl-copy`/`xclip`/`xsel`、失败退 OSC 52；粘贴按远端 bracketed paste 模式决定是否加标记；无显示环境不崩溃） | `src/clipboard.rs`、`src/term.rs`、`src/app.rs`、`src/main.rs::exec_action` | 2.4.13–2.4.18、2.8.1–2.8.7、2.5.16–2.5.22、2.3.14 | ✅ |
| 12. **可配置回滚键**（本地回滚键组 / 是否同时发给远端 / 行滚动键组；MacBook 无 PgUp/PgDn 时可用） | `src/config.rs`、`src/app.rs::scroll_action`、`README.md` §4.6 | 2.5.23–2.5.26、2.7.1–2.7.7 | ✅ |
| 13. **macOS 适配**（Command/SUPER 组合不误触发终端输入编码；Option/Alt 的 ESC 前缀保留；README “macOS 说明”章节；跨平台可编译，Linux 测试不依赖 macOS 命令） | `src/keys.rs`、`src/clipboard.rs`、`README.md` §4.7 | 2.3.5、2.3.13、2.8.5–2.8.7、2.5.18–2.5.19 | ✅ |
| 14. **顶部菜单条 + 下拉菜单**（会话 / 主机 / 视图 / 帮助；覆盖层 Clear + 边框；鼠标点击执行、方向键 + Enter、Esc 关闭、点击外部关闭；与命令模式单键不冲突） | `src/menu.rs`、`src/app.rs::handle_mouse` / `handle_menu_key` / `activate_menu_item`、`src/ui.rs::draw_menu_bar` / `draw_menu_dropdown` | 2.9.1–2.9.3、3.5.1–3.5.10、4.4 | ✅ |
| 15. **右键上下文菜单**（主机行：连接/编辑/删除/设置登录密码/设置私钥口令/复制地址；SFTP 行：下载/上传/重命名/删除/新建目录/刷新/隐藏文件开关；crossterm `MouseButton::Right`；Ctrl+左键等价入口；复制地址复用剪贴板后端） | `src/menu.rs`、`src/app.rs::handle_mouse` / `open_host_context_menu` / `open_sftp_context_menu` / `copy_host_address`、`src/ui.rs::draw_menu_dropdown` | 2.9.3、3.5.11–3.5.16、3.5.26 | ✅ |
| 16. **弹窗内可点击控件**（确认框确定/取消；凭据列表单击行即选中并确认，含手动输入行；主机编辑字段行与保存/取消按钮；文本输入确定/取消；帮助/关于关闭按钮；点击弹窗外不穿透） | `src/app.rs::handle_modal_mouse`、`src/ui.rs::draw_modal`（返回 `ModalLayout` 按钮/行矩形） | 3.5.17–3.5.21 | ✅ |
| 17. **命中测试与坐标 / resize**（菜单条 / 菜单项 / 弹窗按钮 / 弹窗行矩形记录在 `Layout` 中；终端 resize 后按新尺寸重算） | `src/app.rs::Layout` / `ModalLayout`、`src/ui.rs::compute_layout` / `draw_modal` | 3.5.22、3.5.23 | ✅ |
| 18. **外层终端兼容说明**（README 鼠标操作列表、右键被 macOS Terminal.app 截走时用菜单条或 Ctrl+左键替代、外层终端鼠标捕获取代原生拖选） | `README.md` §4.2、§4.5、§4.7、§4.8、§7、§9 | 文档核对 | ✅ |
| 19. **修复“创建新主机”**（编辑态模态框不再丢、`Ctrl+S` 编辑态保存且不插入 `s`、其它 Ctrl/Alt 不插字符、保存校验空主机/端口 1–65535/用户名并显示中文错误、新建后 `selected_host` 指向新主机、保存成功状态栏提示） | `src/app.rs::handle_modal_key` / `HostDraft::validate` / `App::save_host`、`src/main.rs::exec_action`、`src/ui.rs::draw_modal` | 2.5.28–2.5.31、3.4.13、3.5.27、4.5 | ✅ |
| 20. **编辑已有主机保留凭据引用**（`credential_ref` / `key_passphrase_ref` 随草稿往返与保存保留） | `src/app.rs::HostDraft::from_host` / `to_host` / `App::save_host` | 2.5.32、2.5.9 | ✅ |
| 21. **焦点切换修复**（可见面板统一循环、隐藏面板跳过、修复有 SFTP 时跳过侧栏；Tab/Shift+Tab、h/l、←/→ 一致；状态栏与面板标题显示焦点/模式） | `src/app.rs::visible_panels` / `move_focus` / `cycle_focus` / `handle_command_key`、`src/ui.rs::draw_status` / `draw_sidebar` / `draw_sftp` | 2.5.35–2.5.37、2.5.8、3.4.11、4.6 | ✅ |
| 22. **Vim 式命令 / 终端模式**（默认命令模式；命令模式 h/l/j/k/g/G/i/Enter/Esc/`[`/`]`/Tab/单键；终端模式按键发远端、Esc 回命令模式不发、命令模式 Esc 发原始 `0x1b`；终端模式 Ctrl+O 发 0x0f；命令模式终端焦点 PgUp/PgDn 发远端；帮助/README 按键表更新） | `src/app.rs::Mode` / `handle_command_key` / `handle_terminal_mode_key` / `handle_terminal_command_key`、`src/ui.rs::draw_modal`（帮助）、`README.md` §4.1–4.5、`scripts/pty_smoke.py` | 2.5.33–2.5.34、2.5.38–2.5.40、3.4.12、3.4.14、4.7–4.8 | ✅ |
| 23. **本轮 item 6：移除 leader 键机制**（删除 `leader_pending` / `handle_leader_key` / `parse_leader` / `DEFAULT_LEADER` 与配置 `[general] leader`；旧配置仍可加载；真实 Tab / 真实 PgUp/PgDn 方式文档化并测试） | `src/app.rs`、`src/config.rs`、`src/keybind.rs`、`src/ui.rs`、`README.md` §4、`scripts/pty_smoke.py`、`docs/TEST_REPORT.md` §9 | 2.2.7、2.5.6–2.5.7、2.5.12–2.5.14、2.5.41、3.4.2、3.4.5、3.4.8、3.4.10、3.4.14、4.5–4.6、4.9、§9 | ✅ |
| 25. **本轮 item 10：键盘发现性、上下文帮助、列表过滤、退出确认**（单一绑定表 `src/keymap.rs`；底部动态快捷键提示栏；`?` 上下文帮助与滚动；侧栏/SFTP `/` 过滤与鼠标映射；有会话时退出确认；文档/脚本更新） | `src/keymap.rs`、`src/lib.rs`、`src/app.rs`、`src/ui.rs`、`src/main.rs`、`tests/ui_tests.rs`、`tests/mouse_menu.rs`、`scripts/pty_smoke.py`、`README.md`、`docs/TEST_REPORT.md` | §13 | ✅ |
| 24. **本轮 item 9：独立命名凭证体系**（凭证 = 名称 + 用户名 + 密码/可选口令，可多主机共享引用；名称唯一、非空校验；旧 `label`/host_id 凭据库兼容；凭证管理界面 `C`/菜单入口 + 键盘鼠标新建/编辑/重命名/删除与被引用阻止；主机编辑器凭证字段选择/内联新建/不使用；连接时凭证用户名优先 + 密码；密码提示列表 `名称（用户名）`、绑定凭证置顶/默认选中、绝不自动发送；密码/口令输入全掩码；侧栏 `p`/`P` 与新模型协同；README 与测试报告更新） | `src/vault.rs`、`src/app.rs`、`src/ui.rs`、`src/menu.rs`、`src/ssh.rs`、`src/main.rs`、`README.md`、`docs/TEST_REPORT.md` | 2.1.9–2.1.12、2.5.47–2.5.61、3.3.5–3.3.6、3.4.24–3.4.25、3.5.28–3.5.32、§12 | ✅ |

---

## 7. 已知限制与未覆盖项（如实记录）

| # | 项目 | 说明 |
| --- | --- | --- |
| 7.1 | 主机密钥“更新指纹”交互 | 指纹不一致时**正确拒绝**连接（已测），但没有“信任新指纹”的图形化入口，需要手工编辑 `config.toml` 的 `[known_hosts]` |
| 7.2 | SFTP 本地文件选择 | TUI 下没有文件选择器，上传采用“输入本地路径”，下载默认落到 `~/Downloads`（两者都有单元/集成测试覆盖，但没有图形化文件浏览器） |
| 7.3 | 剪贴板**读取**没有兜底 | 复制失败时可以退到 OSC 52（写给外层终端）；但**读取**没有等价方案 —— 没有 `pbcopy`/`pbpaste`、`wl-paste`、`xclip`、`xsel` 的环境里粘贴会明确报错（不崩溃） |
| 7.4 | `PgUp`/`PgDn`/`Home` 在终端模式下默认被本地回滚占用 | 可在 `config.toml` 里改键组，或用 `send_scrollback_to_remote = true` 让它们既本地回滚也发给远端；命令模式终端焦点下按 `PgUp`/`PgDn` 直接发送真实按键（无需 leader） |
| 7.5 | 多主机并发连接的 UI | 支持多会话与命令模式 `[` / `]` 切换（已测切换逻辑），但未做“每个会话独立滚动历史/独立状态栏”的复杂布局 |
| 7.6 | 端口转发 / ssh-agent / 串口 | 未实现（不在 MVP 需求内） |
| 7.7 | 真实双击 / 拖选的鼠标事件注入 | 自动化测试用**合成鼠标事件**打到真实布局坐标上（3.4.3、2.5.27、3.5.x）；PTY 冒烟测试已通过 SGR 鼠标序列验证“点击菜单条 → 下拉项 → 打开帮助弹窗”（4.4），但**没有**在 PTY 里注入 SGR 鼠标拖选 / 右键序列做端到端验证 |
| 7.8 | macOS 上 `Cmd+C`/`Cmd+V` 可能被外层终端截走 | Terminal.app 等终端会先处理 `Cmd+C`（当成发 `SIGINT`）。此时请用 `Ctrl+Shift+C`/`Ctrl+Shift+V`（已在 README §4.7 说明） |
| 7.9 | macOS 剪贴板后端未在真机验证 | 本次改动在 Linux 上完成与验证；macOS 分支（`pbcopy`/`pbpaste`）通过 `cfg(target_os = "macos")` 编译期选择，**未在 macOS 真机上跑过测试** |
| 7.10 | macOS Terminal.app 可能截走右键 | 外层终端可能先处理右键/双指事件；此时请用顶部菜单条对应命令或 **Ctrl+左键** 打开上下文菜单（README §4.8 已说明，测试中 Ctrl+左键等价路径已覆盖） |
| 7.11 | 鼠标捕获接管外层终端原生拖选 | `EnableMouseCapture` 生效时，外层终端原生拖选/右键菜单被本程序接管；复制请用内置拖选 + `Ctrl+Shift+C`/`Cmd+C`，需要原生选择时多数终端可按住 `Shift` 拖选（取决于外层终端） |
| 7.12 | 弹窗字段的字符输入仍依赖键盘 | 不提供系统输入法/文本框控件；批次 C 已让 `TextInput`/`MasterPassword` 支持 `←`/`→`/`Home`/`End` 字符光标、光标处插入/退格、点击输入行定位与掩码 `▏` 标记；主机/凭据等表单字段文字仍通过键盘输入（详见 §27） |
| 7.13 | 模式与鼠标的既定取舍 | 鼠标左键单击终端只把焦点移到终端，**不强制切换**到终端模式（保持原行为）；双击主机或侧栏 `Enter` 连接后才进入终端模式；命令模式下 SFTP 焦点保留 `h` 作为隐藏文件开关，因此从 SFTP 离开请用 `l`/`→`/`Tab`/`Shift+Tab` |
| 7.14 | 凭证删除策略 | 被主机引用（`credential_ref` 或旧式 `key_passphrase_ref`）的凭证**阻止删除**并提示引用台数，需要先解除主机绑定；未引用凭证删除带确认 |
| 7.15 | 凭证名称/用户名约束 | 名称非空且要求唯一；用户名非空（旧格式条目读取时 `username` 为空，连接回退 `host.username`，编辑保存前需补填用户名）；密码/口令仍为可选项以支持仅密钥主机 |
| 7.16 | 旧凭据库迁移方式 | 旧格式条目读取时兼容（`label`→`name`，缺名用 id 补齐，`username` 补空），**不会**在启动时批量重写文件；第一次编辑保存后写成新格式，原 id 保留 |
| 7.17 | 凭证列表滚动 | 凭证管理 / 主机凭证选择 / 密码提示列表一次绘制所有条目，条目数超过弹窗高度时未实现滚动（既有密码提示列表同样的已知限制） |
| 7.18 | PTY 冒烟未覆盖凭证管理新流程 | 凭证管理/编辑/选择的新流程由单元测试 + `mouse_menu.rs` / `ui_tests.rs` 覆盖；`scripts/pty_smoke.py` 保持原有真实二进制流程（未启用凭据库 `--no-vault`），未新增交互式主密码下管理凭证的 PTY 脚本步骤 |

---

## 8. 结论

在 Debian 12 / rustc 1.100.1 环境下：

* `cargo build --release` ✅
* `cargo test` → **229 passed / 0 failed** ✅（item 10 最新；item 9 时为 205）
* `cargo clippy --all-targets` → **0 warning** ✅
* `cargo fmt --check` → **通过** ✅
* `python3 scripts/pty_smoke.py`（调试版与发布版）→ **通过** ✅

需求中的 MVP 功能点全部实现并有对应测试；本轮新增的“macOS 键盘与剪贴板适配”
（可配置 leader、真正的复制/粘贴、可配置回滚键、macOS 适配与文档）也都有对应验证点；
§7 中列出的限制项均为**已知取舍**，未发现被隐瞒的失败用例，
也没有任何测试被跳过（`ignored` 数量为 0）。

本轮新增的“鼠标点击的 GUI 式菜单”（顶部菜单条 + 下拉菜单、主机 / SFTP 右键上下文菜单、
Ctrl+左键替代入口、弹窗可点击控件、resize 后命中测试更新、外层终端兼容说明与文档）也都有对应验证点。

最新一轮修复了“创建新主机”（编辑态模态框保持、`Ctrl+S` 不再插入 `s`、凭据引用保留、保存校验与中文错误、
新建后自动选中）和焦点切换 / Vim 式键盘模式（命令 / 终端模式、统一可见面板循环、原始 ESC 与会话切换键、
状态栏与面板焦点显示），并新增 17 个测试（13 个 `app.rs` 单元测试、4 个 `ui_tests.rs` 集成测试）与 1 个
`mouse_menu.rs` 测试，同时更新了旧测试的会话切换 / 隐藏面板焦点语义和 PTY 冒烟脚本。

**本轮（item 6）** 移除了 leader 键机制，所有原 leader 功能改为命令模式单键，并更新配置兼容性、
帮助 / 状态栏 / README、测试与 PTY 冒烟脚本；`cargo test` 共 **163 个测试全部通过**
（`--lib` 111 个 + 集成 52 个），`cargo clippy --all-targets -- -D warnings` 0 warning，
`cargo fmt --check` 通过，`cargo build --release` 成功，`scripts/pty_smoke.py` 调试版与发布版均通过。
详细映射与变更计数见 §9。

**本轮（item 7）** 修复未连接主机时 SFTP 提示永久占用状态栏的问题：状态消息按类型自动过期
（Info/Success 4 秒、Error 8 秒），事件循环每轮调用 `expire_status` 自动清空并重绘；
状态栏右侧快捷键提示不再被状态消息挤掉，超宽的状态文本按 Unicode 显示宽度截断并加省略号；
未连接按 `s` 仍不打开 SFTP 面板，只显示可过期的临时提示。`cargo test` 共 **172 个测试全部通过**
（`--lib` 116 个 + 集成 56 个），`cargo clippy --all-targets -- -D warnings` 0 warning，
`cargo fmt --check` 通过，`cargo build --release` 成功。详细说明见 §10。

**本轮（item 8）** 把底部状态栏重写为单一 `Line` / 单一 `Paragraph` 整体绘制：固定字段、状态消息与
右侧快捷键提示合并到同一条 `Line`，中间用填充空格把提示顶到最右，整行统一背景 `Rgb(24,24,24)`
连续填满，删除原来的左右分块 `Rect` 与第二个 `Paragraph`；窄窗口（≤90 列）省略右提示、状态过期逻辑
保持不变的规则全部保留。`cargo test` 共 **177 个测试全部通过**（`--lib` 116 个 + 集成 61 个），
`cargo clippy --all-targets -- -D warnings` 0 warning，`cargo fmt --check` 通过，
`cargo build --release` 成功，`scripts/pty_smoke.py` 通过。详细说明见 §11。

---

## 9. 本轮变更（item 6：去掉 leader，全部改为命令模式单键）

### 9.1 改动摘要

* **移除 leader 机制**：删除 `App.leader_pending` / `App.leader` / `App.leader_error` / `leader_label()`、
  `handle_leader_key()`、`keybind::parse_leader()`、`config::DEFAULT_LEADER` 与 `GeneralConfig.leader`。
  旧配置里的 `[general] leader = "..."` 由 serde 忽略，不会导致加载失败，保存后不再写出（2.2.7、2.5.14、3.4.10）。
* **`Ctrl+O` 不再被拦截**：命令模式忽略（归入带修饰组合键规则）；终端模式作为普通 `Ctrl+O` 发送
  `0x0f`（3.4.14、2.5.12）。
* **全局单键（命令模式任意焦点）**：`?` 帮助、`q` 退出、`b` 侧栏开关、`s` SFTP 开关、`R` 重连、
  `X` 断开、`I` 导入 `~/.ssh/config`。焦点切换沿用 `h`/`l`/`←`/`→`/`Tab`/`Shift+Tab`；
  会话切换沿用 `[` / `]`；`i`/`Enter` 进终端模式；命令模式 `Esc` 发原始 `0x1b`。
* **侧栏焦点单键**：`a` 新建、`e` 编辑、`d` 删除（沿用确认框）、`p` 登录密码、`P` 私钥口令；
  `j`/`k`/`g`/`G` 导航不变。SFTP 焦点原有 `u d n r x h f . Enter` 全部保留（`d`/`x`/`r`/`h` 不抢占）。
* **真实按键**：
  * 真实 Tab：终端模式 `Tab` 直接发送 `\t`；命令模式 `Tab` 是焦点循环。
  * 真实 PgUp/PgDn：命令模式终端焦点下 `PgUp`/`PgDn` 直接发 `ESC[5~` / `ESC[6~`（3.4.14）；
    终端模式下 `PgUp`/`PgDn`/`Home` 默认仍为本地回滚，可回命令模式发送、或 `send_scrollback_to_remote = true`、
    或改 `scrollback_keys`。
* **界面与文档**：状态栏右侧提示改为 `?=帮助  b=侧栏  s=SFTP  q=退出`（空间不足时退化为 `?=帮助`，且不与左侧状态消息重叠）；
  欢迎语 / 侧栏空状态 / 帮助弹窗 / README（§2 配置、§3 界面、§4 按键、§4.7 macOS、§7 功能、§9 限制、§10 测试）
  去除全部 leader 说明并列出新单键表；`scripts/pty_smoke.py` 流程改为无 leader 的
  `b`（侧栏开关）→ `l`（焦点到侧栏）→ `a`（新建主机）→ `g` → `Enter` 连接 → `Esc` → `i` → 远端输出 → `Esc` → `q`。
* **保留项**：复制/粘贴全局键（`Ctrl+Shift+C/V`、`Cmd+C/V`）、可配置回滚键与
  `send_scrollback_to_remote`、SSH / SFTP / 凭据库 / 鼠标菜单 / 弹窗确认语义均未改动。

### 9.2 单键映射表

| 范围 | 按键 | 原 leader 功能 | 新单键 |
| --- | --- | --- | --- |
| 全局（命令模式任意焦点） | `?` | `<leader> ?` 帮助 | 显示帮助弹窗 |
| 全局 | `q` | `<leader> q` 退出 | 退出程序 |
| 全局 | `b` | `<leader> h` 侧栏开关 | 显示 / 隐藏主机侧栏 |
| 全局 | `s` | `<leader> s` SFTP 开关 | 显示 / 隐藏 SFTP |
| 全局 | `R` | `<leader> r` 重连 | 重连当前会话 |
| 全局 | `X` | `<leader> x` 断开 | 断开当前会话 |
| 全局 | `I` | `<leader> i` 导入 | 导入 `~/.ssh/config` |
| 焦点切换 | `h`/`l`/`←`/`→`/`Tab`/`Shift+Tab` | `<leader> f` 循环焦点 | 沿用统一循环（隐藏面板跳过） |
| 侧栏焦点 | `a` | `<leader> n` 新建主机 | 新建主机 |
| 侧栏焦点 | `e` | `<leader> e` 编辑主机 | 编辑选中主机 |
| 侧栏焦点 | `d` | `<leader> d` 删除主机 | 删除选中主机（确认框） |
| 侧栏焦点 | `p` | `<leader> p` 登录密码 | 设置登录密码 |
| 侧栏焦点 | `P` | `<leader> k` 私钥口令 | 设置私钥口令 |
| 终端焦点（命令模式） | `PgUp` / `PgDn` | `<leader> PgUp/PgDn` | 直接发送真实 `ESC[5~` / `ESC[6~` |
| 终端模式 | `Tab` | `<leader> Tab` 真实 Tab | 直接发送真实 `\t` |
| 终端模式 | `Ctrl+O` | 被 leader 拦截 | 普通 `Ctrl+O` 发 `0x0f`；命令模式忽略 |

### 9.3 测试变更计数

* 本轮 `cargo test` 实跑：**163 passed / 0 failed**。
  * `cargo test --lib`：**111**（上轮 109，+2：`config.rs` 6→7，`app.rs` 40→41；`keybind.rs` 8→8，移除
    `leader_requires_ctrl_only` 后新增 `plain_single_keys_parse_for_scrollback_lists`）。
  * 集成测试：**52**（`mouse_menu.rs` 27、`ui_tests.rs` 14、`password_prompt.rs` 4、`ssh_integration.rs` 5、
    `sftp_integration.rs` 2；用例数与上轮相同，但 `ui_tests.rs` 与 `mouse_menu.rs` 的断言已改为新单键 / 无 leader）。
* 被替换 / 更新的旧测试（未简单删除）：
  * `leader_default_is_ctrl_o`、`leader_toggles_sidebar`、`leader_q_quits`、
    `old_default_leader_is_still_configurable`、`invalid_leader_falls_back_to_default_with_error`
    → 替换为 `command_mode_global_single_keys_work_from_any_focus`、`sidebar_single_keys_for_host_management`、
    `host_management_keys_do_not_hijack_other_focuses_or_sftp_keys`、`ctrl_o_is_no_longer_leader_in_command_mode`、
    `old_leader_sequences_no_longer_apply`、`app_loads_config_with_legacy_leader_without_error`；
  * `current_focus_cycle_tab_shift_tab_and_leader_f_include_sidebar` → `current_focus_cycle_tab_shift_tab_include_sidebar`；
  * `leader_and_clipboard_work_in_terminal_mode` → `terminal_mode_ctrl_o_and_clipboard_work`；
  * `keybind::tests::leader_requires_ctrl_only` → `plain_single_keys_parse_for_scrollback_lists`；
  * `status_bar_shows_configured_leader` → `legacy_leader_config_still_loads_and_shows_single_key_hint`；
  * `sidebar_can_be_folded`、`vim_modes_with_live_session_send_expected_bytes` 等改为用 `b` / `Ctrl+O` 转发 /
    命令模式 `PgUp`/`PgDn` 新语义断言。
* 新增验证点：旧配置 `leader` 字段忽略且保存不再写出（2.2.7）；各焦点下全局单键归属（2.5.6）；
  侧栏主机管理单键（2.5.7、2.5.41）；命令模式 `Ctrl+O` 非 leader 与旧序列失效（2.5.12–2.5.13）；
  真实会话下终端 `Ctrl+O` → `0x0f`、命令 `Ctrl+O` 忽略、`b` 开关侧栏、命令模式 `PgUp`/`PgDn` 发远端（3.4.14）。
* 质量检查（本轮实跑）：
  * `cargo clippy --all-targets -- -D warnings`：0 warning；
  * `cargo fmt --check`：通过；
  * `cargo build --release`：成功；
  * `python3 scripts/pty_smoke.py`（debug 与 `target/release/wtui`）：全部通过（4.0a–4.9）。

---

## 10. 本轮变更（item 7：状态消息自动过期与状态栏布局修复）

### 10.1 改动摘要

* **状态消息自动过期**：`StatusKind::ttl()` 定义存活时长（`Info`/`Success` = 4 秒 `STATUS_TTL`，
  `Error` = 8 秒 `STATUS_ERROR_TTL`）；新增 `App::expire_status(now: Instant)`，超出存活期时清空
  `status` 并置 `force_redraw = true`。`main.rs` 事件循环在 60ms `select!` 之后每轮调用
  `app.expire_status(Instant::now())`，无需输入即可自动消失并重绘。
* **所有状态消息统一过期**：连接中、已保存、复制/粘贴、错误提示等所有 `set_status` 写入的消息都走同一
  过期逻辑；重复触发同一提示只更新时间（重新计时），不改变业务行为。
* **状态栏布局**：右侧快捷键提示只按左侧固定字段（主机/状态/目录/焦点/模式）计算可用宽度，
  不再被状态消息挤掉。无状态消息时保持原逻辑（放得下则完整提示，否则紧凑提示，<=90 列省略）；
  有状态消息时若完整状态+完整提示放得下则两者都完整显示，否则退化为紧凑提示 `?=帮助` 并保留右提示，
  状态文本按 Unicode 显示宽度截断并追加 `…`；绘制区域限制在右提示左侧，不覆盖固定字段或提示；
  窄窗口沿用原逻辑省略右提示。
* **未连接按 `s`**：`main.rs::toggle_sftp` 在无活动会话时不打开 SFTP、不切换 `sftp_visible`，
  调用 `App::set_sftp_needs_connection()` 写入临时 Info 提示“请先连接到一个主机”；菜单
  `MenuCommand::ToggleSftp` 与鼠标路径最终同样走 `Action::ToggleSftp → toggle_sftp`，行为一致。

### 10.2 新增测试

* 单元测试（`src/app.rs`，+5）：2.5.42–2.5.46（存活期保留/超时清空与重绘、Info/Success 与 Error 时长差异、
  无状态无副作用、重复触发刷新计时、未连接 `s` 产生 ToggleSftp 且不开面板）。
* 界面测试（`tests/ui_tests.rs`，+4）：3.4.15–3.4.18（长状态截断且固定字段/右提示保留、
  过期后提示恢复、未连接 SFTP 提示出现与过期消失、窄窗口省略提示不崩溃）。
* 计数：`cargo test` 实跑 **172 passed / 0 failed**（`--lib` 116、`mouse_menu.rs` 27、`ui_tests.rs` 18、
  `password_prompt.rs` 4、`ssh_integration.rs` 5、`sftp_integration.rs` 2）。

---

## 11. 本轮变更（item 8：状态栏整体单行绘制）

### 11.1 改动摘要

* **单一 Line / 单一 Paragraph**：`src/ui.rs::draw_status` 不再拆成左侧 `left_area` + 右侧 `hint_area`
  两个 `Rect` / 两个 `Paragraph`。固定字段 spans、状态消息（含 `"  "` 分隔符、按类型着色的前景色）
  与右侧快捷键提示合并进同一个 `Line`，只调用一次 `frame.render_widget(Paragraph, area)` 覆盖整个 `area`。
* **统一背景与右对齐**：整条 `Paragraph` 使用统一 `style(Style::default().bg(STATUS_BG))`
  （`STATUS_BG = Color::Rgb(24, 24, 24)`），右提示 span 只指定 `fg(Color::DarkGray)` 继承同一背景；
  计算已用显示宽度后用 `Span::raw(" ".repeat(padding))` 把右提示顶到最右，整行宽度恰为 `area.width`，
  无缺口、不换行、不溢出。无状态消息时同样填满整行背景。
* **宽度规则（Unicode 显示宽度）**：保留 `UnicodeWidthStr` / `truncate_to_width` 与既有条件——
  窄窗口（`area.width <= 90`）省略右提示；宽度足够时优先完整提示 ` ?=帮助  b=侧栏  s=SFTP  q=退出 `，
  有状态消息且完整提示放不下时退化为紧凑提示 ` ?=帮助 `，仍预留 1 列间隔；状态消息按剩余宽度截断并追加 `…`；
  固定字段标签保留原前景/背景配色。`area.width == 0 || area.height == 0` 直接返回，极小宽度安全裁剪不 panic。
* **未改动**：状态消息自动过期（item 7 的 `App::expire_status` / TTL）、业务逻辑、SSH/SFTP 行为均未改动。
* **文档**：`README.md` 状态栏表格与测试计数同步为整体绘制的说明及 177 个测试 / `ui_tests` 23 个。

### 11.2 新增测试

* 界面测试（`tests/ui_tests.rs`，+5）：3.4.19–3.4.23
  （整行统一背景与右对齐提示、无状态消息整行背景、长状态消息单行不重叠、窄窗口无提示仍整行背景、
  CJK 宽度与极小宽度不 panic）。
* 计数：`cargo test` 实跑 **177 passed / 0 failed**（`--lib` 116、`mouse_menu.rs` 27、`ui_tests.rs` 23、
  `password_prompt.rs` 4、`ssh_integration.rs` 5、`sftp_integration.rs` 2）；原 172 个测试全部保持通过。
* 质量检查（本轮实跑）：
  * `cargo clippy --all-targets -- -D warnings`：0 warning；
  * `cargo fmt --check`：通过；
  * `cargo build --release`：成功；
  * `python3 scripts/pty_smoke.py`：全部通过。

---

## 12. 本轮变更（item 9：独立命名凭证体系）

### 12.1 改动摘要

* **命名凭证模型（`src/vault.rs`）**：
  * `Credential` 新增 `name`（serde `alias = "label"`，兼容旧条目）与 `username`，保留 `password: Option<String>`、
    `key_passphrase: Option<String>`；`display_label()` 派生 `名称（用户名）`（无用户名时仅名称）。
  * 新增 `Vault::username` / `key_passphrase` / `name_exists` / `rename` / `add_credential`（生成 `cred-<nanos>` 唯一 id）/
    `generate_credential_id`；打开旧库时缺失 `label` 的条目用条目 id 补 `name`，`username` 默认空；
    加密格式（Argon2id + ChaCha20-Poly1305、0600、`zeroize`）不变，明文不入日志/报错/git。
  * 名称唯一性在校验层（`CredentialEditorModal` 保存与 `Vault::rename`）强制：trim 后非空且不能与其他凭证重名。
* **凭证管理界面（`src/app.rs` / `src/ui.rs` / `src/menu.rs`）**：
  * 新增模态框：`CredentialManagerModal`（列表：名称、用户名、密码/口令是否已存、引用主机数；`n` 新建、`e`/`Enter` 编辑、
    `d` 删除、`Esc` 关闭；鼠标行点击与「新建 / 编辑 / 删除 / 关闭」按钮、删除确认「删除 / 取消」按钮）、
    `CredentialEditorModal`（名称/用户名/密码/私钥口令；编辑已有凭证增加「清除已存密码」「清除已存口令」开关；
    密码与口令在字段值与渲染中始终显示为 `*` 掩码，编辑留空 = 保持原值；校验名称非空、用户名非空、名称唯一，
    中文错误保留模态框；`Ctrl+S` 保存、`Esc` 先结束编辑再返回、鼠标字段行可点、保存/取消按钮可点）、
    `CredentialChooserModal`（主机编辑器「凭证」字段：已有凭证 `名称（用户名）` + 「新建凭证…」+
    「不使用凭证 / 手动输入」；键盘/鼠标选择，内联新建保存后自动回到主机编辑器并绑定/填用户名）。
  * 入口：顶部 **主机** 菜单新增「凭证管理…」（`MenuCommand::ManageCredentials`），命令模式全局单键 **`C`**
    （任意焦点可用，终端模式下仍是普通输入发给远端）；`Action::ManageCredentials` 打开管理弹窗。
  * 删除策略：被主机引用（`credential_ref` 或 `key_passphrase_ref`）的凭证**阻止删除**并提示「该凭证被 N 台主机引用，
    无法删除…」；未被引用凭证进入确认框，确认后 `Action::DeleteCredential` 持久化删除。
* **主机编辑器集成**：
  * `HOST_FIELDS` 增加第 8 个字段「凭证」（`HOST_CREDENTIAL_FIELD = 7`），显示已绑定凭证名（`HostEditorModal::for_existing`
    传入）或「（无）」；按 `Enter` 或鼠标点击该行打开凭证选择列表。
  * 选择已有凭证：`draft.credential_ref = Some(id)`，`draft.username` 自动同步为凭证用户名（非空时），保存写入
    config.toml 的 `credential_ref`；内联新建凭证保存后自动绑定并填用户名；选「不使用凭证 / 手动输入」清空引用。
  * `HostDraft::validate`：绑定凭证时不再强制主机单独填写用户名；未绑定凭证仍校验用户名非空。
  * 编辑已有主机打开时从凭据库解析并显示绑定凭证名（`main.rs::Action::EditHost`）。
* **连接流程与密码提示（`src/app.rs` / `src/ssh.rs` / `src/main.rs`）**：
  * `App::prepare_host_for_connect`：绑定凭证的 `username` 非空时优先于 `host.username`；`do_connect` 使用解析后的
    host 与 `key_passphrase_for_host`（优先绑定凭证的 `key_passphrase`，回退旧 `host.key_passphrase_ref`）。
  * 私钥口令读取修正为 `Vault::key_passphrase`（并保留旧 host_id 条目的 `key_passphrase` 字段兼容）。
  * **绝不自动发送**：`do_connect` 仍不自动带凭据密码；协议层 `SshEvent::NeedCredential` 的回复改为
    `Option<CredentialReply { username, password }>`，用户从弹窗显式选择后才发送用户名（凭证用户名非空时覆盖主机用户名）+ 密码。
  * 密码提示列表：只列有密码凭证，显示 `名称（用户名）`；当前主机绑定的凭证置顶并默认选中，手动输入最后且输入框掩码；
    同一提示不重复弹；shell 提示发送密码+回车，协议层使用凭证用户名+密码。`CredentialReply` / `ConnectRequest`
    的 `Debug` 对密码脱敏。
  * 侧栏 `p`：打开当前主机绑定凭证的编辑框（未绑定则新建命名凭证并绑定）；不再写入 host_id 旧式条目；
    旧 host_id 条目仍能读取、编辑并原地保存。侧栏 `P`：写入口令到绑定凭证 / 已有旧 ref 条目，或新建 `cred-...` 条目
    并写 `host.key_passphrase_ref`（不写 host_id 条目）；文本输入框掩码。菜单 / 右键菜单的「设置登录密码 / 设置私钥口令」仍可达并按新模型工作。
  * 状态栏 / 侧栏展示有效用户名（按绑定凭证解析）。

### 12.2 新增测试明细

* **vault（`src/vault.rs`，+4）**：见 2.1.9–2.1.12（凭证 CRUD/命名/重命名/唯一性、JSON 新旧格式兼容、
  旧格式凭据库加密读取并重存、Debug 脱敏）。
* **应用状态机（`src/app.rs`，+15）**：
  * `credential_manager_create_edit_rename_and_password_masking`：管理器 n 新建、字段编辑、密码字段值掩码、
    保存生成 `cred-...`、管理列表/持久化重载、编辑重命名保持 id 与密码。
  * `credential_editor_validation_and_duplicate_name_errors`：空名称/空用户名/重名中文错误并保留模态框，
    编辑自身不算重名，密码掩码展示。
  * `credential_delete_blocked_when_referenced_and_allowed_otherwise`：引用计数、被引用阻止删除与提示、
    未引用确认/取消/确认删除动作。
  * `credential_edit_updates_password_clear_toggle_and_syncs_hosts`：改用户名同步主机并写 config、密码留空保持、
    显式清除密码/口令开关。
  * `host_editor_choose_existing_credential_syncs_username_and_ref`：凭证字段 Enter 打开选择列表、选已有凭证同步用户名/凭证名、
    保存 config `credential_ref`、重新打开显示绑定名/未绑定「（无）」、选择不使用清空。
  * `host_editor_inline_new_credential_binds_after_save`：内联新建预填主机名/用户名、保存到 vault 后回主机编辑器并绑定新凭证、
    再保存主机写入 config。
  * `host_draft_validate_allows_empty_username_only_with_credential`：绑定凭证时主机用户名校验放宽。
  * `credential_picker_shows_name_username_orders_bound_first_and_never_autosends`：列表名称（用户名）、无密码凭证不列入、
    绑定凭证置顶且默认选中、打开弹窗时 oneshot 未收到回复、选择后回复用户名+密码。
  * `unified_password_roundtrip_through_oneshot`：协议层回复字段与 Debug 脱敏。
  * `sidebar_p_edits_bound_credential_or_creates_named_credential_not_host_id_entry`：未绑定 p 新建凭证并绑定、
    不写 host_id 条目；已绑定 p 编辑同一凭证更新密码。
  * `legacy_host_id_credential_still_works_and_edits_in_place`：旧 host_id 条目 fallback 用户名、p 打开并预填主机用户名、
    留空保持旧密码并原地保存。
  * `key_passphrase_uses_bound_credential_and_keeps_legacy_ref`：绑定凭证口令优先、新命名条目 ref、旧 host_id 口令条目可读可更新、
    不写 host_id 新条目。
  * `global_c_key_triggers_manage_credentials_from_any_focus`：终端/侧栏/SFTP 焦点 `C` 产生 `ManageCredentials`；
    终端模式 `C` 不触发管理命令。
  * `host_menu_has_manage_credentials_command`：主机菜单命令映射。
  * `credential_can_be_shared_by_multiple_hosts_and_rename_keeps_references`：两主机共享凭证引用数 2、重命名引用不变、
    改用户名两台主机同步持久化、删除提示 2 台引用。
* **集成 / 界面测试**：
  * `tests/mouse_menu.rs`（+5）：3.5.28–3.5.32（凭证管理鼠标、凭证编辑鼠标/掩码/校验、主机编辑器凭证行点击/选择/内联新建、
    主机菜单凭证管理、手动密码/私钥口令文本输入掩码）。
  * `tests/ui_tests.rs`（+2）：3.4.24–3.4.25（帮助凭证管理说明、侧栏有效用户名与主机编辑器凭证名/（无）显示）。
  * `tests/password_prompt.rs`（+2）：3.3.5–3.3.6（临时 sshd 下绑定命名凭证用凭证用户名+密码认证且先弹窗不自动发送；
    旧 host_id 凭据兼容认证），并更新 shell 提示测试验证绑定凭证置顶/默认选中与 `名称（用户名）` 展示。

### 12.3 测试计数与质量检查（本轮实跑）

* `cargo test`：**205 passed / 0 failed**
  * `--lib`：**135**（vault 11、app 61、term 18、keys 13、keybind 8、config 7、clipboard 6、menu 3、sftp 3、ssh 2、ssh_config 3）
  * 集成：**70**（`mouse_menu.rs` 32、`ui_tests.rs` 25、`password_prompt.rs` 6、`ssh_integration.rs` 5、`sftp_integration.rs` 2）
  * 原有 177 个测试全部保留通过（仅更新了 `mouse_menu.rs` 中因新增凭证字段/菜单项导致的预期计数：主机编辑行 7→8、
    主机菜单项 6→7，以及密码提示标签更新为 `名称（用户名）`；测试用例数净增 28）。
* `cargo clippy --all-targets -- -D warnings`：**0 warning**
* `cargo fmt --check`：通过
* `cargo build --release`：通过（`target/release/wtui`，13 MB，36.77s）
* `python3 scripts/pty_smoke.py`（调试版）与 `--binary target/release/wtui`（发布版）：全部通过（PASS-0a–PASS-3）
* README 已更新命名凭证模型、配置示例、快捷键表（`C`、侧栏 `p`/`P` 新行为）、凭证管理与编辑弹窗、主机编辑器凭证字段、
  密码提示弹窗（`名称（用户名）`/置顶/不自动发送/掩码）、已知限制与测试计数。

### 12.4 遗留 / 已知限制

* 凭证列表（管理 / 选择 / 密码提示）未实现滚动，条目很多时受弹窗高度限制（见 §7.17）。
* 旧凭据库条目按需在编辑保存时迁移，不自动批量重写（见 §7.16）。
* 被引用凭证不能直接删除，需先解除主机绑定（见 §7.14）。
* 凭据密码仍遵守“绝不自动发送”：即使主机已绑定凭证，协议层认证仍弹出选择列表并默认选中绑定凭证，需要用户显式确认。
* `scripts/pty_smoke.py` 未新增交互式凭据管理步骤（`--no-vault` 流程保持原样，见 §7.18）。



---

## 13. 本轮变更（item 10：键盘发现性、上下文帮助、列表过滤、退出确认）

### 13.1 改动摘要

* **单一按键绑定表（`src/keymap.rs`）**：
  * 按上下文声明绑定表：命令模式（终端 / 侧栏 / SFTP 焦点）、终端模式、过滤输入、菜单与各类模态框；
    每条绑定含 `display`、`keys`（可多个别名，如 `j/↓`）、`intent`、`label`、`shown`/`enabled` 谓词、`priority` 与 `hidden`。
  * 命令模式 / 焦点按键由绑定表统一解析并派发；字母区分大小写；SFTP 焦点下 `h` 覆盖为隐藏文件开关；
    `Ctrl`/`Alt`/`Cmd` 组合在命令模式仍被忽略（剪贴板组合除外）；终端模式除 Esc / 回滚键 / 复制粘贴外仍全部发给远端。
  * 提供 `bindings_for` / `context_for` / `key_bar_items` / `build_key_bar` / `help_lines` 等接口供提示栏与帮助共用。
* **底部动态快捷键提示栏（`src/ui.rs`）**：
  * 位于状态栏上方 1 行，单一 `Line` / `Paragraph` 整行绘制、统一背景 `Rgb(30,30,38)`；
  * 按当前上下文动态生成：命令模式按焦点、终端模式（Esc / 回滚键 / 复制粘贴）、过滤输入、菜单、模态框；
  * 只显示 `shown` 绑定，`enabled == false` 的项略暗（无活动会话时 `R`/`X` 等）；SFTP 隐藏时不显示 SFTP 文件键；
  * 宽度 ≤80 列只保留高优先级项；任意宽度超出时按 Unicode 宽度截断并追加 `…`；
  * 布局新增 `Layout.key_bar`（状态栏上方 1 行），主体高度 = 总行数 − 3，终端 / 侧栏 / SFTP 与鼠标命中矩形随布局更新。
* **上下文帮助（`?`）**：
  * 命令模式 `?`（及菜单「帮助/按键说明」）打开的帮助内容由绑定表按当前焦点 / 模式生成，分节显示全局快捷键、
    当前上下文、其他面板 / 模式与手册式说明；标题显示 `帮助 [起始-结束/总行数]`；
  * 支持 `j`/`k`/`↑`/`↓`/`PgUp`/`PgDn`/`g`/`G`（含 `Home`/`End`）滚动，`Esc`/`Enter`/`q` 或点击「关闭」关闭并复位；
  * 终端模式下 `?` 仍编码发给远端，不打开帮助。
* **列表过滤（`/`）**：
  * 侧栏 / SFTP 焦点按 `/` 开启过滤输入（优先于命令模式单键）；终端焦点按 `/` 仅给状态栏短提示；
  * 支持可打印字符、光标左右 / Home / End、Backspace / Delete、`Ctrl+U` 清空；`Enter` 确认保留结果与焦点，`Esc` 清空退出；
  * 标题显示 `过滤: 词 (匹配数/总数)`；无匹配显示“无匹配项”；
  * 不区分大小写子串匹配：主机匹配名称 / 地址 / 用户名 / 备注，SFTP 匹配文件名；过滤后选中第一个匹配项；
  * `j`/`k`/`g`/`G`/`Enter`/`a`/`e`/`d`/`p`/`P`、SFTP 快捷键与鼠标单击 / 双击 / 右键（`Layout.host_rows` / `sftp_rows` 映射原始下标）
    均作用于过滤后的可见条目；无匹配时操作不作用于隐藏条目；切换焦点保留过滤，SFTP 进入目录 / 返回上级 / 刷新 / 切换隐藏文件清空过滤。
* **退出确认**：
  * `App::active_session_count()` 统计存活会话 + 连接中 / 待认证会话（`connecting`）；
  * 有会话时命令模式 `q` 与菜单「会话 → 退出」弹出确认框 `当前有 N 个活动会话，确定退出？`（`ConfirmAction::Quit`），
    `Enter`/`y` 确认退出，`Esc`/`n`/「取消」留在界面；按钮支持鼠标点击；无会话时仍立即退出；`Ctrl+C` 行为不变。
  * `main.rs` 在连接开始递增 / Ready 与 ConnectFailed 递减 `connecting`；SFTP 列目录 / 主页事件与开关面板清空过滤。
* **文档与脚本**：更新 `README.md`（界面说明与行数、按键表、新 4.9 节、已知限制、测试计数、项目结构）；
  `scripts/pty_smoke.py` 末尾按 `q` 后等待确认框并发送 `y`（新增 PASS-4）。

### 13.2 新增测试明细（+24，合计 229）

* **`src/keymap.rs`（+7，`cargo test --lib` 150）**：
  * `keymap_contexts_have_no_duplicate_key_conflicts`：全部 11 个上下文解析后的绑定无重复按键冲突；
  * `key_bar_order_matches_binding_table`：宽终端提示栏顺序与绑定表（`shown` 过滤后）一致；
  * `hidden_bindings_are_not_in_key_bar_or_help`：终端焦点隐藏的 `/` 不出现在提示栏与当前上下文帮助；
  * `help_covers_all_non_hidden_bindings`：各命令焦点 / 终端模式 / 过滤上下文的帮助覆盖其所有非隐藏绑定；
  * `key_bar_narrow_width_truncates_with_ellipsis`：40/60/80 列均不超宽、带 `…` 且不显示低优先级项，1 列不 panic；
  * `key_bar_enabled_predicate_dims_without_session`：无活动会话时 `R` 标记不可用并略暗；
  * `keymap_distinguishes_case_sensitive_letters`：`p` / `P` 大小写严格区分。
* **`src/app.rs`（+8，`cargo test --lib` 150）**：
  * `sidebar_filter_filters_selection_and_actions_target_visible_host`：过滤输入优先于单键、光标编辑、Enter/Esc、首项选中、
    名称/地址/用户名/备注不区分大小写匹配、无匹配不操作隐藏主机、Ctrl+U；
  * `sidebar_filter_selection_walks_only_visible_matches`：过滤后 j/G/g 只在可见匹配间移动；
  * `sftp_filter_filters_selection_and_clears_on_dir_and_refresh`：SFTP 过滤输入优先级、大小写不敏感、目录/刷新清空、可见项导航与 Enter/x 操作、无匹配、Esc 恢复；
  * `filter_persists_across_focus_switch_and_does_not_trigger_on_terminal_focus`：切焦点保留过滤、终端焦点 `/` 只提示；
  * `quit_requires_confirmation_when_sessions_are_connecting`：连接中会话 `q` 弹确认框、Esc/n 取消、y 产生 `ConfirmAction::Quit` 并置退出；
  * `menu_session_quit_uses_confirmation_when_sessions_exist`：菜单退出有会话时确认、无会话时立即退出；
  * `question_mark_in_terminal_mode_is_forwarded_not_help`：终端模式 `?` 不打开帮助；
  * `help_scroll_keys_update_scroll_and_close_resets`：j/PgDn/PgUp/G/g 滚动与 Esc 复位。
* **`tests/ui_tests.rs`（+6，共 31）**：
  * `key_bar_is_single_styled_line_and_follows_context`：key bar 在状态栏上方 1 行、不遮挡终端、统一背景，按终端 / 侧栏 / SFTP / 终端模式 / 菜单 / 确认框变化（120 列侧栏含 `a/e/p/P//`）；
  * `key_bar_narrow_terminal_truncates_with_ellipsis_and_high_priority`：40/60/80 列填满整行、`…`、高优先级、统一背景；
  * `context_help_is_generated_from_keymap_and_scrolls`：帮助分节与当前焦点、小窗口滚动位置变化与复位；
  * `sidebar_filter_ui_shows_title_count_no_match_and_restores_with_esc`：`过滤: bet (1/2)`、隐藏未匹配、无匹配项、Esc 恢复；
  * `sftp_filter_ui_clears_when_entering_directory`：SFTP 过滤标题与匹配、进入目录清空过滤恢复列表；
  * `quit_confirmation_modal_renders_message_and_cancel_stays`：退出确认文案、按钮与 Esc 留在界面；
  * 并在 `vim_modes_with_live_session_send_expected_bytes` 中补充终端模式 `?` 转发与有活动会话 `q` 确认流程。
* **`tests/mouse_menu.rs`（+3，共 35）**：
  * `filtered_sidebar_mouse_rows_map_to_original_hosts`：过滤后单击 / 双击 / 右键映射到 beta 原始下标；
  * `filtered_sftp_mouse_rows_map_to_original_entries`：过滤后 SFTP 行映射到 docs 原始下标；
  * `quit_confirmation_buttons_are_clickable`：退出确认框「取消」/「确定」鼠标点击。
* **原有 205 个测试全部保留通过**（仅新增断言/测试文件均无删减）。
* **`scripts/pty_smoke.py`**：真实二进制流程新增 PASS-4（有活动会话时 `q` 弹出确认框，`y` 确认退出），调试版全流程通过。

### 13.3 测试计数与质量检查（本轮实跑）

* `cargo test`：**229 passed / 0 failed**
  * `--lib`：**150**（原有 135 + keymap 7 + app 8）
  * 集成：**79**（`mouse_menu.rs` 35、`ui_tests.rs` 31、`password_prompt.rs` 6、`ssh_integration.rs` 5、`sftp_integration.rs` 2）
* `cargo clippy --all-targets -- -D warnings`：**0 warning**
* `cargo fmt --check`：通过
* `cargo build --release`：通过
* `python3 scripts/pty_smoke.py`（debug）：PASS-0a–PASS-4 全部通过

### 13.4 遗留 / 已知限制

* 命令模式按键绑定表内置，暂不支持用户自定义改键（回滚键组仍可配置）。
* 提示栏窄终端（≤80 列）只保留高优先级项并省略其余；完整键位需按 `?` 查看。
* 列表过滤仅支持不区分大小写的子串匹配，不支持正则 / 模糊匹配；终端焦点不支持过滤。
* 上下文帮助按折行后的行数滚动，窗口极窄时滚动步进按折行行计算；帮助为只读，菜单 / 模态框不参与上下文帮助生成。

---

## 14. 阶段 0（基础修复与骨架）变更与测试

实现日期：2026-12-18。代码基线：master `6bac466`。本轮只实现路线图阶段 0（S0-1 … S0-6），
不包含 R1–R14 的功能 UI/逻辑；原有 229 个测试全部迁移保留并通过，本轮后共 **282 个自动化测试**。

### 14.1 改动摘要

| 条目 | 实现内容 |
| --- | --- |
| S0-1 路径规则 | 删除 `src/lib.rs` `/tmp` 硬编码；`--config` 父目录（无父目录 `.`、须有非空文件名、拒绝尾 `/` 与目录）/ `XDG_CONFIG_HOME` 非空 / 直接读 `HOME`（`$HOME/.config/windterm-tui`，macOS 同样）优先级与中文错误；`vault.bin` 显式优先否则 `<配置根目录>/vault.bin`；`forwards.toml` 路径常量/函数；README/打包文档/`pty_smoke.py` 路径隔离 |
| S0-2 主机密钥与事件 | `SshEvent` 重构为 `HostKeyAccepted / Ready / Output / CredentialRequest / Disconnected`（全部带 `session_id + attempt`）；`HostKeyAccepted` 在每跳认证成功时发出，携带 presented fingerprint 与 `Accepted/Matched`；`SshFailure` 完整枚举、中文脱敏 `Display`；`ClientHandler::disconnected` 映射 Keepalive/Inactivity/IO/ReceivedDisconnect 并经去重终态器回传；App 收到后更新 `known_hosts` 与 `last_connected_at`，通过显式配置路径合并保存一次；`~/.ssh/config` 导入后保存；无配置路径静默跳过 |
| S0-3 会话记录与状态机 | 新增 `src/session.rs`：`SessionId=u64`、`SessionState`、`SessionRecord`（`term` 从 `SshSession` 移入）、`SessionConn`、`SessionCreds`（Zeroizing）；`connecting` 删除改为记录派生；`X` 主动断开（≤2s close→取消任务/流→Disconnected 保留内容）；`w` 关闭移除记录并清理任务/SFTP；`R` 对 Live 先关闭、对 Failed/Disconnected 新 attempt（清空终端）；`Output` 仅在当前 attempt 且合理状态写入；凭据队列 `VecDeque` 一次一个模态框、取消会话丢弃请求；终端区占位（连接中/等待认证/重连中/已断开/失败+错误+`R 重试`）与只读保留 |
| S0-4 连接核心 | 拆分 `connect_direct` / `connect_over_stream` / `connect_with_options`；`GuardedStream` 同时 poll 取消与 deadline 定时器并在触发时 shutdown 底层流；握手超时/取消覆盖无 banner 与 banner 后卡 kex；移除 300s 凭据硬超时，凭据队列取消中止；`CredentialAnswer`、`SessionCreds` 使用 `Zeroizing`；`GeneralConfig` 新增 `connect_timeout_secs=15`、`keepalive_interval_secs=30`、`keepalive_max_misses=3` |
| S0-5 按键匹配与覆盖 | `keybind.rs` 唯一匹配器（`effective_upper/lower`、非字母忽略 Shift、非 Shift 修饰键精确相等）、`KeySpec` 保留字母大小写、`shift+r`→大写规范化、`KeyChord`；`keymap.rs` 删除 `spec_matches`、迁移大写静态绑定与 `Ctrl+Shift+C/V`；新增 `IntentId`、`KeyOverrides`、`ResolvedBinding`、`resolve_bindings`/`resolve_table` 与同上下文冲突检测；提示栏/帮助/命令派发消费解析结果 |
| S0-6 测试夹具 | `tests/common`：sshd 显式 `AllowTcpForwarding yes` / `GatewayPorts no` / `Subsystem sftp`、密钥/配置 0600、端口失败最多重试 5 次；`TestUser` 随机用户名后缀 + 一次性随机密码（`/dev/urandom`）且 Drop 清理；`127.0.0.1:0` listener 与 echo server 辅助；集成测试同步到新事件模型 |

### 14.2 新增 / 更新测试明细（+53，合计 282）

**测试套件计数（实跑）**

| 套件 | 数量 | 说明 |
| --- | --- | --- |
| `cargo test --lib` | **192** | 原 150 + 42（路径规则、会话/事件、GuardedStream、按键语义与覆盖冲突等） |
| `cargo test --bin wtui` | **5** | 原 0 + 5（会话关闭/断开/重连、导入保存、vault 口令存入 SessionCreds） |
| `tests/ssh_integration.rs` | **8** | 原 5 + 3（GuardedStream 超时/取消、事件模型端到端、连接失败单次终态） |
| `tests/sftp_integration.rs` | **2** | 迁移到新事件模型 |
| `tests/password_prompt.rs` | **6** | 迁移到 `CredentialRequest`/`CredentialAnswer`、随机 TestUser/密码 |
| `tests/ui_tests.rs` | **34** | 原 31 + 3（Pending/Auth/Reconnecting 占位、Disconnected 只读+原因、Failed 占位+错误+`R 重试`） |
| `tests/mouse_menu.rs` | **35** | 迁移到新凭据目标/会话记录（原行为全部保留） |
| **合计** | **282** | 原 229 全部保留通过 |

**主要新增用例**

* `src/lib.rs`（11）：`explicit_config_uses_parent_directory_as_root`、`relative_config_without_parent_uses_dot`、`relative_config_in_subdirectory_uses_that_parent`、`explicit_vault_wins_over_derived_vault`、`config_with_trailing_slash_is_rejected`、`config_pointing_at_directory_is_rejected`、`config_without_filename_is_rejected`、`config_file_may_not_exist_yet`、`xdg_config_home_nonempty_wins_over_home`、`xdg_empty_or_missing_falls_back_to_home`、`missing_home_and_xdg_returns_clear_error`。
* `src/config.rs`（+2）：`connection_timeout_and_keepalive_defaults_roundtrip`、`last_connected_at_is_ignored_for_equality_and_serialized_when_set`。
* `src/session.rs`（3）：记录初始状态/空终端、`SessionCreds` Debug 脱敏、状态/退出确认口径。
* `src/ssh.rs`（+7）：`failure_display_is_chinese_and_sanitized`、`credential_answer_debug_masks_secret`、`attempt_terminator_fires_only_once`、`tcp_accept_without_banner_times_out_and_closes_socket`、`stalled_kex_after_banner_times_out_and_closes_socket`、`stalled_kex_cancellation_closes_socket_and_exits_internal_task`、`credential_request_has_no_hard_timeout_and_cancels_on_drop`。
* `src/keybind.rs`：大小写真值表（`r`/`R`/`shift+r` × 4 事件形态加 4×2 effective 真值表）、`boundary_ctrl_r_and_question_mark`（`"CTRL+R"`/`"Ctrl+shift+r"`/`"?"`）、`modifier_names_are_case_insensitive_but_letters_are_not`、`key_chords_normalize_and_restrict_modifiers`。
* `src/keymap.rs`（+4）：`intent_ids_are_unique_stable_and_cover_command_bindings`、`resolve_bindings_default_matches_static_tables`、`overrides_replace_all_aliases_in_keybar_help_and_matching`、`override_conflicts_detected_against_defaults_and_other_overrides`、`static_uppercase_bindings_use_canonical_chords_and_clipboard_matches_both_forms`；重复键检查改为语义冲突检查。
* `src/app.rs`：`host_key_accepted_updates_known_hosts_and_saves_once_with_explicit_path`、`host_key_accepted_without_config_path_skips_save_without_crashing`、`output_and_disconnected_follow_attempt_and_state_rules`、`pending_session_removal_aborts_task_clamps_active_and_cleans_sftp`、`credential_queue_cancelled_on_session_removal_and_next_request_shown_after_modal`、`removing_pending_record_aborts_task_cancels_stream_and_ignores_late_events`、`pending_cancel_and_close_key_emit_expected_actions`、`reconnect_key_enabled_for_failed_and_disconnected_records`、`key_overrides_affect_command_mode_dispatch`、`ctrl_shift_lowercase_c_and_v_trigger_copy_and_paste`、`credential_request_none_cancels_and_records_credentials`；凭据弹窗/回环测试迁移到 `CredentialAnswer`。
* `src/main.rs`（5）：`close_session_removes_pending_record_and_cleans_up`、`disconnect_keeps_record_with_readonly_state`、`reconnect_resets_attempt_and_term_for_failed_record`、`do_connect_stores_vault_key_passphrase_in_session_creds_for_reconnect`、`import_ssh_config_persists_to_explicit_config_path`。
* `tests/ssh_integration.rs`（+3）：`echo_server_helper_roundtrips_and_shuts_down`、`event_model_persists_host_key_and_marks_remote_close_failed`、`connect_failure_emits_single_structured_disconnected`；`host_key_tofu_records_then_rejects_mismatch` 验证 `HostKeyAccepted(Accepted)`→`Known` 再连 `Matched`→错误指纹 `HostKeyMismatch`。
* `tests/ui_tests.rs`（+3）：`pending_and_authenticating_empty_terminals_show_centered_placeholders`、`disconnected_session_keeps_content_read_only_and_shows_reason`、`failed_empty_terminal_shows_error_and_retry_hint`。

### 14.3 阶段 0 验收实跑结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **282 passed / 0 failed**（192 lib + 5 bin + 35 mouse + 6 password + 2 sftp + 8 ssh + 34 ui） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 clippy warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过（输出为空） |
| 发布构建 | `cargo build --release` | ✅ 通过 |
| PTY 冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ 通过：PASS-0a/0b/1/1b/1c/2/2b/2c/3/4（临时 HOME/XDG_CONFIG_HOME 与 `--config/--vault` 隔离，无真实用户目录写入） |

### 14.4 与方案的差异 / 遗留

1. `GuardedStream` 取消错误使用 `ErrorKind::ConnectionAborted`（超时 `TimedOut`）：方案示例的 `Interrupted` 会被 tokio `read_exact` 自动重试，导致 russh 内部任务忙循环无法退出；实测改为 `ConnectionAborted` 后超时/取消均立即关闭 socket 并退出任务。
2. 阶段 0 SFTP 仍为现有单例面板（`SessionRecord` 无 `sftp_gen`）；每会话 `SftpRuntime` / generation 属 R5（§7.2）。
3. 阶段 0 新增 `w` 关闭会话（移除记录/任务/SFTP）与 `X` 断开保留只读记录的区分；R3 的会话栏、数字切换与 `w` 确认框留待 R3。
4. `HostConfig.last_connected_at` 已加入并忽略相等比较；`GeneralConfig` 保活字段已加入但保活/自动重连行为留 R2（阶段 0 非主动断落 `Failed`，可 `R` 手动重连）。
5. `[keybindings]` 配置解析与设置 UI 留 R8；阶段 0 只提供统一匹配器、`IntentId`、`KeyOverrides`、`resolve_bindings` 与冲突检测脚手架（默认空覆盖输出与既有完全一致）。
6. 已知既有 Cargo manifest 提示：`Cargo.toml` 的 `package.homepage` 与 `package.repository` 相同产生 cargo warning（非 clippy 失败），本轮未改动依赖清单。

---

## 15. 阶段 1（R1 跳板机 / R14 代理 / R2 保活重连 / R3 会话栏）变更与测试

实现日期：2026-12-18。代码基线：阶段 0 后 master `6404e64`。按 `docs/ROADMAP.md`（v3.1，§7 优先）
依次完成 R1、R14、R2、R3 四项，每项独立 commit；未实现阶段 2+（转发/R4、SFTP 增强/R5、CLI/R9、改键/R8 等）。

提交记录（本地 master，未 push）：

| 顺序 | Commit | 内容 |
| --- | --- | --- |
| 0 | `faff4ee` | chore: 删除 `Cargo.toml` 与 `repository` 重复的 `homepage`，消除 cargo manifest 警告 |
| 1 | `dd9b358` | feat(r1): 跳板机 ProxyJump 与 `~/.ssh/config` 增强导入 |
| 2 | `552632a` | feat(r14): HTTP/SOCKS5 代理支持与代理凭据管理 |
| 3 | `db61ac9` | feat(r2): 保活、连接超时、自动重连与凭据复用 |
| 4 | `12d3762` | feat(r3): 可见会话栏、会话切换与关闭管理 |

### 15.1 改动摘要

| 条目 | 实现内容 |
| --- | --- |
| R1 跳板机 | `HostConfig.proxy_jump` 与 `validate_proxy_jump` / `resolve_proxy_jump`（自引用、缺失、循环、多跳中文错误）；主机编辑器「跳板机」字段与键盘/鼠标选择框；`ConnectRequest.jump`、`JumpConnect`、`JumpHandle`（随 `SshSession`/`SessionRecord` 存活与清理）；跳板与目标共用连接核心、`role=Jump` 凭据请求标题“跳板机 <name>”、`direct-tcpip` 通道；两跳各自 `HostKeyAccepted` 持久化 `host:port` 指纹，跳板不匹配带角色与名称；`~/.ssh/config` 支持 Host 多模式/通配符、HostName/Port/User/IdentityFile/ProxyJump/ProxyCommand，单跳 `user@host[:port]`/别名解析/`none`，按 host+port+user 创建或复用跳板机（KeyOrPassword），不覆盖已有 `proxy_jump`，跳过并报告多跳/嵌套/ProxyCommand，导入后保存 |
| R14 代理 | 新模块 `src/proxy.rs`：严格 URL 解析（`http://` 80、`socks5://`/`socks5h://` 1080 远端解析、【::】 IPv6、禁止任何 `@`/userinfo 且错误不回显原串）；HTTP CONNECT（Basic、16 KiB 响应头上限、非 200 中文错误、407 结构化认证）；SOCKS5（无认证 0x00 / 用户名密码 0x02 子协商、ATYP 1/4/3、中文 reply code）；`HostConfig.proxy_url`/`proxy_auth_ref`、`GeneralConfig.ssh_proxy`/`ssh_proxy_auth_ref`；代理认证引用计入引用计数/删除阻止/凭证管理展示与校验；`proxy_connect_plan` 按“主机 proxy_url > general.ssh_proxy > 直连”和“主机 proxy_auth_ref > general.ssh_proxy_auth_ref”解析，缺失 ref 凭证给出中文错误；无 ref 时 `Modal::ProxyAuth`（`role=Proxy`，同时输入用户名+密码，仅存 `SessionCreds`，每 attempt 最多交互重试 1 次）；ProxyJump 仅跳板机走代理，目标 `proxy_url` 忽略并状态栏提示；`--proxy` CLI 留 R9 并文档说明；代理 URL/秘密不进入日志、错误或配置 |
| R2 保活/超时/重连 | `build_client_config` 映射：`keepalive_interval_secs=0` → 关闭保活 + `inactivity_timeout=600s`；开启 → `keepalive_interval=Some` + `keepalive_max_misses.max(1)` + 无空闲超时（README 写明 russh `alive_timeouts > keepalive_max`，即 N 表示第 N+1 次超时）；`KeepaliveTimeout`/`InactivityTimeout` 经 `ClientHandler::disconnected` 映射；连接超时只覆盖网络/代理/握手，不限制凭据等待；`GeneralConfig.auto_reconnect`/`auto_reconnect_max_attempts`（0 关闭，1 最多重试 1 次）及校验；不可重试分类（认证/主机密钥/代理/配置/取消）；可取消 2 秒定时器 `AppEvent::ReconnectDue`、`Reconnecting`、同 SessionId attempt+1、清空终端/保留占位、耗尽落 `Failed` 保留最后错误；`X`/`w`/退出不自动重连并取消定时任务；手动 `R` 重置自动计数并 attempt+1（Live 先有界关闭）；自动重连仅复用 `SessionCreds`（密码/私钥口令/跳板/代理），缺失时重新发 `CredentialRequest`，不静默读取未选择过的 vault 密码；重连成功 SFTP 重载与转发重启预留钩子 |
| R3 会话栏/会话管理 | `GeneralConfig.session_bar`（默认 true）；顶部菜单条下方 1 行会话栏（无记录、关闭配置或总高度 < 8 行自动隐藏）；chip `[n] name 符号 ✕` 按状态区分颜色与符号、活动高亮；宽度不足先保证活动 chip 可见，其余截断 `…`/省略；`Layout.session_chips`（chip 主体 + `close_rect`）随 resize 重算；鼠标单击 chip 切换（含非 Live 占位）、点 `✕` 或右键/Ctrl+左键“关闭会话”等价 `w`；命令模式 `1`–`9` 选第 N 条（keymap/help/keybar，IntentId `select_session`），终端模式数字照常发远端；`[`/`]` 保留并复用切换逻辑；`w` 对 Pending/Authenticating/Connected/Reconnecting 先确认，Failed/Disconnected 直接移除；确认后主循环有界关闭并清理记录/终端/任务/凭据请求/SFTP 单例、clamp active；切换显示对应记录终端或占位；SFTP 仅活动 Live 可用（非 Live 隐藏/禁用/焦点回终端，返回 Live 重载）；状态栏主机/状态/目录跟随活动记录；Session 菜单增加“关闭会话”；退出确认统计 Pending/Authenticating/Connected/Reconnecting |
| 额外修复 | `Cargo.toml` 删除与 `repository` 重复的 `homepage` 字段；`cargo build` / clippy 无 manifest warning |

### 15.2 测试套件计数（实跑）

| 套件 | 数量 | 说明 |
| --- | --- | --- |
| `cargo test --lib` | **230** | 阶段 0 的 192 + 38（代理解析/校验/引用、跳板校验与导入、keepalive 映射/断开原因/自动重连状态、会话栏/数字切换/关闭确认、退出确认口径等） |
| `cargo test --bin wtui` | **14** | 阶段 0 的 5 + 9（跳板、代理忽略警告、重连定时器/取消/恢复状态、手动 R 重置计数、不静默加载 vault 密码、关闭清理/确认/循环切换） |
| `tests/jump_integration.rs` | **3** | 双 sshd 经跳板执行命令 + 双 TOFU 持久化 + 句柄存活；跳板密码 `role=Jump` 提示；跳板指纹不匹配角色/名称 |
| `tests/proxy_integration.rs` | **6** | 模拟 HTTP CONNECT/SOCKS5：经代理连真实 sshd；Basic/407 交互重试一次/取消/不循环；非 200、大响应头、超时；SOCKS5 无认证/用户密码/错误码/域名；ProxyJump 仅跳板机走代理并忽略目标代理；userinfo 拒绝脱敏与 App 计划优先级 |
| `tests/keepalive_integration.rs` | **4** | 真实 sshd 短保活（1s×2）不误断；连接超时不误杀密码凭据等待；加密私钥口令凭据请求且不被超时中止；自动重连状态流转到 Connected、重置自动计数并复用新会话 |
| `tests/ssh_integration.rs` | **8** | 迁移新字段并保留既有覆盖（key 认证/resize/TOFU/GuardedStream 超时取消/事件模型） |
| `tests/sftp_integration.rs` | **2** | 保留既有 SFTP 上传/下载/目录操作 |
| `tests/password_prompt.rs` | **6** | 保留既有密码认证/凭据请求/命名凭证与随机 TestUser |
| `tests/ui_tests.rs` | **39** | 阶段 0 的 34 + 5：会话栏显隐/高度/resize；符号颜色/活动高亮/截断/活动优先；鼠标点击切换与 ✕ 关闭/右键关闭；非 Live 隐藏 SFTP 与返回 Live 重载动作；切换显示各自终端/占位；终端模式数字转发 |
| `tests/mouse_menu.rs` | **37** | 阶段 0 的 35 + 2：跳板机选择框鼠标操作；代理认证模态框鼠标输入/提交/取消；菜单项计数更新（Session 4 项 + SessionContext 1 项） |
| **合计** | **349** | 原有测试全部保留通过；另有 doc-test 0 个 |

### 15.3 新增 / 更新测试明细

* **`src/proxy.rs`（4）**：`parse_http_socks_and_default_ports`、`parse_rejects_userinfo_without_echoing_secret`、`parse_rejects_bad_schemes_ports_paths_and_bare_ipv6`、`proxy_auth_debug_masks_password`。
* **`src/config.rs`（+5）**：`proxy_jump_validation_rejects_self_missing_cycle_and_multi_hop`、`proxy_jump_roundtrips_and_is_part_of_equality`、`proxy_config_fields_roundtrip_and_equality`、`auto_reconnect_config_defaults_roundtrip_and_validation`、`session_bar_default_true_and_roundtrip`。
* **`src/ssh_config.rs`（+6）**：`parse_reads_proxy_jump_and_proxy_command`、`import_single_jump_with_explicit_user_host_port_creates_jump_host`、`import_jump_alias_resolves_hostname_port_user_and_dedupes`、`import_does_not_overwrite_existing_proxy_jump`、`import_jump_none_leaves_proxy_jump_empty`、`import_skips_multi_hop_and_proxy_command_with_report`；并扩展多模式/通配符用例。
* **`src/ssh.rs`（+3 及相关适配）**：`keepalive_client_config_mapping`、`failure_auto_reconnectable_classification`、`handler_disconnect_maps_keepalive_and_inactivity_timeouts`。
* **`src/app.rs`（+14 及适配）**：跳板选择与保存校验、`jump_credential_prompt_title_and_storage_use_jump_role`、代理草稿/userinfo 校验、`proxy_auth_modal_enters_username_password_and_stores_only_in_session_creds`、`proxy_auth_modal_cancel_replies_none_and_submit_stores_session_creds`、`proxy_plan_priority_auth_ref_and_session_creds`、`proxy_auth_ref_counts_toward_ref_count_and_blocks_delete`、`host_editor_proxy_credential_chooser_sets_proxy_auth_ref`、`auto_reconnect_schedules_retries_and_exhausts`、`auto_reconnect_disabled_zero_or_non_retryable_fails_without_retry`、`auto_reconnect_records_sftp_reload_and_clears_sftp_panel`、`digit_keys_select_nth_session_in_command_mode`、`close_session_key_confirms_active_states_and_directly_removes_terminal_states`、`session_menu_and_chip_context_menu_request_close_for_target`、`switch_to_non_live_clears_sftp_singleton_and_moves_focus_to_terminal`、`quit_confirmation_counts_only_active_task_states`，以及凭据队列多请求/取消测试。
* **`src/keymap.rs`（+1）**：`digit_session_binding_is_in_keybar_help_and_matches_1_to_9`。
* **`src/main.rs`（+9）**：`import_ssh_config_with_jump_creates_jump_entry_and_saves`、`do_connect_warns_when_target_proxy_url_is_ignored_with_jump`、`auto_reconnect_timer_sends_due_event_and_can_be_aborted`、`reconnect_due_starts_new_attempt_and_resets_state`、`disconnect_and_manual_reconnect_cancel_timer_and_reset_auto_counter`、`do_connect_does_not_auto_load_vault_password_for_reconnect`、`close_session_by_id_aborts_tasks_cleans_sftp_and_clamps_active`、`confirm_close_session_action_removes_record`、`switch_active_session_cycles_and_wraps`。
* **集成测试**：见 15.2 三个新文件；`tests/ssh_integration.rs` / `password_prompt.rs` / `ui_tests.rs` / `jump_integration.rs` / `proxy_integration.rs` / `keepalive_integration.rs` 中的测试密码均为一次性随机值或临时密钥，不打印秘密。
* **`scripts/pty_smoke.py`**：新增 PASS-2d（连接后会话栏显示 `[1] smokehost`）与 PASS-3b（活动会话按 `w` 弹出关闭确认，Esc 取消后仍可 `q` 退出）。

### 15.4 阶段 1 验收实跑结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **349 passed / 0 failed**（230 lib + 14 bin + 3 jump + 4 keepalive + 37 mouse + 6 password + 6 proxy + 2 sftp + 8 ssh + 39 ui + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过（输出为空） |
| 发布构建 | `cargo build --release` | ✅ 通过（无警告） |
| PTY 冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ 通过：PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3b/4（临时 HOME/XDG_CONFIG_HOME 与 `--config/--vault` 隔离） |

### 15.5 与方案的差异 / 遗留

1. **`--proxy` CLI 选项未实现**：按路线图属 R9 CLI 模式；当前代理仅通过 `host.proxy_url` / `general.ssh_proxy` 配置，README/配置注释已写明。
2. **ProxyJump 仅单跳**：不支持链式多跳；`~/.ssh/config` 多跳/嵌套/ProxyCommand 跳过并报告。`HostKeyMismatch` 新增 `name: Option<String>`（跳板不匹配显示名称）；`HostDraft`/主机编辑器新增代理 URL/代理凭证/跳板三个字段（共 11 字段）。
3. **代理握手**：HTTP 仅 CONNECT + Basic，响应头最大 16 KiB；`socks5://` 与 `socks5h://` 都按域名交代理远端解析（不做本地 DNS 特例）；无 `proxy_auth_ref` 时每个尝试最多交互重试 1 次；代理凭据只存内存 `SessionCreds`，不落盘。
4. **keepalive 语义**：按 russh 实现 `alive_timeouts > keepalive_max`，`keepalive_max_misses=N` 表示第 N+1 次未响应才超时（README 已写明）；`interval=0` 时关闭保活并使用 600 秒 `inactivity_timeout`。
5. **自动重连**：固定 2 秒延迟、不指数退避；仅复用 `SessionCreds`，缺失时重新弹凭据请求，不自动读取未选择过的 vault 密码；SFTP 重连恢复沿用单例面板（重连前可见则 Ready 后重新打开）；`on_session_reconnected_hooks` 为 R4 转发预留空钩子。
6. **R3 SFTP 单例**：阶段 1 未实现 §7.2 的每会话 `SftpRuntime`（属 R5）；切换会话清理旧面板，返回 Live 且此前开启时重载（回 home 重新列目录），非 Live 时 SFTP 隐藏/禁用并收回焦点；关闭会话清理面板与客户端。
7. **会话栏**：`Layout.session_bar` 为 `Option<Rect>`，`Layout.session_chips: Vec<SessionChipHit>`（`session_id/index/rect/close_rect`）；宽度不足时活动 chip 始终保留（可能重排到最左），其余按顺序截断/省略，行尾有空余列时绘制 `…`。
8. **主程序状态**：`close_session_by_id` / `switch_active_session` 帮助函数在 `main.rs`（含真实 SFTP 重载异步流程）；`ConfirmAction::CloseSession(SessionId)` 与 `Action::CloseSession { session }` 统一走有界关闭 + 清理流程。

---

## 16. 阶段 2 R4 端口转发变更与测试

实现日期：2026-12-18。按 `docs/ROADMAP.md` §2.4/§3 R4/§7.5 实现 Local / Remote / Dynamic SOCKS5（无认证）端口转发；不含 R5 及阶段 3+。

### 16.1 改动摘要

| 方面 | 实现内容 |
| --- | --- |
| 规则配置 `forwards.toml` | `src/forward.rs`：`PortForwardRule` / `ForwardsFile`（`src::lib::forwards_path_for` 已存在路径），缺文件返回空；原子保存（写 `forwards.toml.tmp` + 0600 + rename）；校验 id 非空唯一、host_id 存在、bind_addr/target_host 非空、端口 1..=65535（local/remote 目标端口；dynamic 忽略目标） |
| Local 引擎 | `start_local`：`TcpListener::bind`，accept 循环每连接独立 `tokio::spawn` + `watch` 取消；`channel_open_direct_tcpip(target_host, target_port, "127.0.0.1", 0).await?.into_stream()` 后 `copy_bidirectional`；停止时取消 accept 并等待 task 退出、连接任务经 watch 取消；`ForwardStats` 错误计数/最后错误/1s 限流日志 |
| Dynamic SOCKS5 | 同一监听 + SOCKS5 无认证服务端：纯函数 `parse_greeting` / `select_socks_method` / `parse_socks_request` / `encode_socks_reply` 与 `SocksState` 状态机；仅 0x00（未含回 0xFF 并关闭）；CONNECT IPv4/域名/IPv6；BIND/UDP 回 0x07；未知 atyp 回 0x08；direct-tcpip 失败映射为正确应答码（0x00/0x01..0x08）；成功后双向复制 |
| Remote 引擎 / handler | `start_remote`：`tcpip_forward(bind_addr, bind_port)`（固定端口 0 返回按请求端口；端口 0 使用远端返回的分配端口）；`ForwardRegistry` 按 `session_id + bind_addr/bind_port → target` 注册（锁内 clone 查找，不跨 await 持锁）；`ClientHandler` 注入 `Arc<StdMutex<ForwardRegistry>>`（目标连接注入主 registry，跳板连接独立空 registry，`connect_with_options` 默认空 registry，新增 `connect_with_options_in_registry`）；实现 russh 0.66.1 实际签名 `server_channel_open_forwarded_tcpip`：匹配 `reply.accept().await` 后 spawn 连接 target 双向复制，无匹配 `reply.reject(russh::ChannelOpenFailure::AdministrativelyProhibited).await`；地址匹配 connected_port 相等且空/`0.0.0.0`/`::` 通配、其余精确比较；`stop` 移除注册并 best-effort `cancel_tcpip_forward` |
| 生命周期 / 绑定 | 启动规则优先“活动且 Connected 且匹配 host_id”，否则该 host 第一条 Connected 会话，无则状态栏“请先连接主机（…）”；同规则不重复实例；会话断开/`X`/`w`/`R` 重连前/退出自动停止；重连（自动或手动 `R`）Connected 后重启 `auto_start` 或重连前运行的规则（失败置错误态并中文提示）；启动失败（端口占用/远端拒绝）置 `Error(原因)` 非运行态并状态栏中文错误 |
| UI / 键位 / 菜单 | 顶部新增「转发」菜单（端口转发管理…、全部启动、全部停止，追加在帮助之后以保持既有菜单点击坐标）；`Modal::PortForward` 列表（名称/类型/绑定→目标/主机/状态）、`PortForwardEditor` 表单（8 字段含主机选择列表、类型循环、自动启动开关、中文校验错误）、`ForwardHostChooser`；a/e/d/↑↓/j/k/Enter/Space/Esc/q 与鼠标按钮/行点击；新增 keymap 上下文 `ModalForward/ModalForwardEditor/ModalForwardHost`，进入提示栏与 `?` 帮助 |
| 主循环 | 启动加载 `forwards.toml`；事件循环处理转发动作并在退出后停止全部监听；`close_session_by_id` / `disconnect_active` / `reconnect_active` / `SshEvent::Disconnected` / `Ready` 接入停止与恢复；`spawn_connect_task` 注入主 `forward_registry` |

### 16.2 新增测试明细

* `src/forward.rs`（9）：`forwards_file_roundtrip_and_0600`、`rule_validation_rejects_bad_fields`、`rule_display_and_id_generation`、`registry_matches_session_port_and_address`、`socks5_greeting_accepts_no_auth_and_rejects_others`、`socks5_connect_ipv4_domain_ipv6`、`socks5_rejects_bind_udp_and_unknown_atyp`、`socks5_reply_codes_and_errors`、`stats_record_errors_and_rate_limit_last_error`。
* `tests/forward_integration.rs`（6）：`local_forward_forwards_concurrent_connections_and_stops`、`dynamic_forward_socks5_no_auth_and_error_replies`、`remote_forward_allocates_port_and_rejects_unmatched_channel`、`local_forward_reports_port_in_use_in_chinese`、`app_forward_auto_start_close_and_reconnect_restores_rules`、`app_forward_start_requires_connected_host`。
* `tests/forward_ui.rs`（8）：`forward_menu_exists_with_labeled_items_and_actions`、`forward_modal_lists_rules_statuses_and_keyboard_toggle`、`forward_modal_mouse_buttons_and_rows`、`forward_editor_fields_validation_type_cycle_and_host_chooser`、`forward_editor_validation_errors_are_chinese_and_dynamic_skips_target`、`forward_editor_mouse_click_selects_opens_host_chooser_and_save_button`、`forward_editor_saves_to_forwards_toml_and_manager_shows_it`、`forward_modal_keys_are_in_keymap_keybar_and_help`。
* `src/keymap.rs`：新上下文加入重复键冲突检查列表。

### 16.3 阶段 2-R4 验收实跑结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **372 passed / 0 failed**（239 lib + 14 bin + 6 forward_integration + 8 forward_ui + 3 jump + 4 keepalive + 37 mouse + 6 password + 6 proxy + 2 sftp + 8 ssh + 39 ui + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |

### 16.4 与方案的差异 / 遗留

1. 规则文件校验按方案要求端口 1..=65535，因此 `forwards.toml` 不能声明 Remote `bind_port=0`；引擎 `forward::start_forward` 支持 Remote 端口 0（远端分配并记录 `actual_port`），供后续 CLI/测试使用。
2. Remote 注册表在 `tcpip_forward` 成功后写入；理论上远端在回复与注册之间有极短竞态窗口，正常 sshd 在回复后立即接受连接，测试未触发。
3. 启动失败状态保存在 `ForwardStatus::Error(reason)`（非运行态，可再次启停）；用户手动停止清空错误并清除重连恢复标记。
4. 顶部“转发”菜单追加在“帮助”之后（保持既有鼠标菜单坐标与 pty_smoke 点击位置不变）。

---

## 17. 阶段 2 R5 SFTP 实用增强变更与测试

实现日期：2026-12-18。实现基线：R4 提交 `ed1e805`。按 `docs/ROADMAP.md` §2.3/§2.5/§3 R5/§7.2/§7.5 实现每会话 SFTP 运行时、传输队列与取消重建、原子临时文件、递归上传/下载、覆盖确认、本地浏览器、进度显示与通用滚动窗口；不含阶段 3+。R5 作为独立提交落在 master（不 push）。

### 17.1 改动摘要

| 方面 | 实现内容 |
| --- | --- |
| `src/sftp.rs` | 重构为 `Arc<SftpSession>` 包装（`inner()` 暴露底层会话；`list`/`mkdir`/`remove`/`rename`/`exists`/`rename_replace`/`mkdir_all`/`home` 均为 `&self` 可并发调用）；保留旧 `SftpClient` 兼容接口（委托 `transfer::compat_upload_file` / `compat_download_file`，`tests/sftp_integration.rs` 保持通过）；路径规范化/拼接/父目录/文件名与 `~` 展开；3 个路径/展开单测更新 |
| `src/transfer.rs`（新） | 传输引擎（无 UI 依赖）：`CHUNK_SIZE=32KiB`、`MAX_DEPTH=32`、`CLOSE_TIMEOUT=2s`；`plan_upload`（同步扫描、根符号链接报错、嵌套符号链接跳过计数、深度校验、目录父先序）/ `plan_download`（`symlink_metadata` + `FileType::Symlink` 跳过、`Box::pin` 递归、深度上限）；`scan_conflicts`；原子临时路径 `remote_temp_path` (`.<name>.wtui-tmp.<rand>`) / `remote_backup_path` (`.<name>.wtui-bak.<rand>`) / `local_temp_path` (`.<name>.wtui-part.<rand>`)；`remote_ensure_dir`、`remote_replace_file`（`posix_rename` `Ok(true)` 原子；`Ok(false)`/错误回退备份替换并失败回滚）、`remote_rename_replace`；`upload_one`/`download_one` 每 32KiB 块 `biased select!` 监听 `watch` 取消，同任务 `timeout(2s, file.close())` 消费 `File`（超时 Drop `close_nowait`），取消/失败仅删临时文件；下载临时文件 `OpenOptions.mode(0o600)`、已有目标沿用权限、本地 rename；`execute_plan` 逐级建目录/逐文件处理 `skip_existing` 策略/进度回调/中文完成与取消消息；`TempTracker`、`BatchOverwrite{Ask,OverwriteAll,SkipAll}`、`TransferOutcome{ Done, Cancelled, Failed }`（含 `cleanup_remote`）；5 个单测 |
| `src/scrolling.rs`（新） | 通用 `ScrollWindow { offset, height, total }`：`new`/`update`/`ensure_visible`/`visible_range`/`is_visible`/`row_of`/`index_at_row`/`position_label` 与 `window_for`；选中项保持可见、offset 收敛、空/零高度安全；3 个单测 |
| `src/app.rs` | 每会话 `HashMap<SessionId, SftpRuntime>`（`generation`、`session: Option<Arc<SftpSession>>`、cwd、entries、selected、filter、show_hidden、busy、pending_ops、message、queue、scanning/scan_job/scan_abort、pending_plan、active、batch_policy、rebuilding），`sftp_resume_cwd`、`overwrite_pending`、`next_transfer_id`；`app.sftp`/`sftp_client`/`sftp_filter` 单例移除。`SftpEvent` 新事件：`Listed/ListFailed/OperationDone/OperationFailed/ScanDone/ScanFailed/TransferProgress/TransferDone/TransferFailed/TransferCancelled`（均带 session/generation，传输事件带 task_id）；`handle_sftp_event` 校验 generation（丢旧事件）、任务 id、busy 复位、覆盖确认弹窗/切会话取消、批次策略记忆与清空、完成后自动推进队列。新增 `open_local_browser`/`local_browser_*`（条目读 `symlink_metadata` 不跟随链接、路径绝对/`~`/相对、过滤移动、隐藏开关保持选择、`UploadLocalPath` 动作）、`open_sftp_session`（真实 `open_sftp`、`Arc<SftpSession>`、generation 递增、`spawn_initial_list` 原 cwd 失败回退 home + 提示）、`spawn_sftp_list`/`sftp_enter_dir`/`sftp_refresh`/`submit_sftp_mkdir`/`submit_sftp_remove`/`submit_sftp_rename`（目标存在先弹覆盖确认）/`submit_rename_now`/`sftp_move_selection`；`start_local_upload`/`start_download` 入队；`advance_transfer_queue` 每会话串行：拉队首 → 后台扫描冲突 → 无冲突/批次策略直接开始，有冲突弹 `OverwriteConfirm`；`start_transfer_task` 创建 `ActiveTransfer`（取消 sender、JoinHandle、TempTracker、oneshot 结果）并 spawn `execute_plan`、事件带 session/generation/task_id；`resolve_overwrite`（覆盖/全部覆盖/跳过/全部跳过/取消，重命名覆盖确认复用）；`stop_sftp_runtime`（移除 runtime、保存 resume cwd、中止扫描、取消并等待/超时 abort 活动任务、清理本地/远端临时文件、收回焦点）；`cancel_active_transfer`（递增 generation、丢弃旧 `Arc`、等待 2600ms/abort、清理临时、重开 SFTP、清理残留、重列 cwd、推进队列）；`handle_key` 中仅命令模式 SFTP 焦点且有活动传输时 Esc 返回 `SftpCancelTransfer`；新增 `Action::UploadLocalPath/ResolveOverwrite/SftpCancelTransfer`；`OverwriteConfirmModal`/`OverwriteChoice`/`LocalBrowserModal`/`LocalEntry`/`ActiveTransfer` 等（无秘密字段） |
| `src/ui.rs` | SFTP 面板按活动会话 runtime 渲染：标题 `▶ SFTP {cwd} 过滤计数 [位置/总数]`，顶部消息行保留错误/提示，底部进度/队列行（方向/文件名/`[i/n]`/字节/百分比/`Esc 取消`），列表用 `ScrollWindow`；本地浏览器模态框（路径栏第 0 行映射哨兵 `usize::MAX`、过滤/隐藏状态行、可见条目第 3 行起、错误/提示/按键提示、4 个按钮）；覆盖确认模态框（消息、最多 8 个冲突文件、5 个按钮）；凭据选择 / 凭据管理 / 主机凭证选择 / 跳板机选择 / 转发管理 / 转发主机选择 / 侧栏主机列表全部改用 `ScrollWindow`（固定上限 8 行或侧栏内部高度，标题 `[位置/总数]`，行命中矩形映射回原始下标）；输入提示/帮助文案更新 |
| `src/main.rs` | 事件循环 `AppEvent::Sftp` 交由 `App::handle_sftp_event(ev, app_tx).await`；启动/动作执行接入：`Action::SftpUpload` 打开本地浏览器、`SftpDownload` 解析选中条目与 `download_dir`（缺失回退 HOME 提示）并调用 `start_download`、`UploadLocalPath` → `start_local_upload`、`ResolveOverwrite` → `resolve_overwrite`、`SftpCancelTransfer` → `cancel_active_transfer`、`SftpEnterDir/Refresh/Mkdir/Rename/Remove` 使用 runtime API（重命名/删除确认流程保留）；`ToggleSftp` 仅隐藏面板保留 runtime；`Ready` 按重载标记 + `sftp_visible` 调 `open_sftp_session`；`Disconnected` / `disconnect_active` / `reconnect_active` / `close_session_by_id` / `ConfirmAction::DisconnectSession` 调 `stop_sftp_runtime` 并保存重连恢复标记；旧 `SftpPanel`/单例辅助函数移除 |
| keymap / 菜单 | 新增 `Context::ModalOverwrite` / `Context::ModalLocalBrowser`，`MODAL_OVERWRITE`（Enter/y、a、s、p、Esc/n）与 `MODAL_LOCAL_BROWSER`（j/k/g/G/Enter/Space/Bksp/./h///p/Esc）进入统一绑定表、key bar 与 `?` 帮助；SFTP 右键上传标签改为「上传（本地文件…）」；菜单/空格键/按钮与鼠标映射 |
| 安全 | 传输/本地浏览器/覆盖确认状态均不包含任何密码/口令/认证秘密；错误/状态/快照仅含路径、文件名、字节数与中文原因；无新依赖 |

### 17.2 新增测试明细（R5 新增 37 个，阶段 2 累计新增 60 个）

* `src/transfer.rs`（5）：`temp_paths_are_sibling_hidden_names`、`plan_upload_file_and_recursive_with_symlink_and_depth`、`transfer_job_display_and_direction`、`temp_tracker_tracks_and_takes`、`conflict_set_contains_all`。
* `src/scrolling.rs`（3）：`selected_keeps_visible_and_clamps`、`window_for_scrolls_and_maps_rows`、`ensure_visible_handles_height_larger_than_total`。
* `tests/transfer_integration.rs`（5，真实临时 sshd）：`recursive_upload_download_atomic_replace_and_policy`、`cancel_large_upload_preserves_target_and_rebuild_works`、`cancel_large_download_preserves_local_target_and_cleans_temp`、`remote_rename_replace_overwrites_existing_and_cleans_backup`、`plan_upload_missing_path_returns_chinese_error`。
* `tests/sftp_ui.rs`（15）：`local_browser_navigation_filter_hidden_path_and_symlink`、`local_browser_mouse_rows_double_click_path_and_buttons`、`local_browser_scrolling_maps_visible_rows_to_original_indices`、`local_browser_missing_download_dir_falls_back_to_home_with_notice`、`overwrite_confirm_keys_and_buttons_render_and_emit_choices`、`overwrite_confirm_cancelled_on_session_switch_and_close`、`sftp_progress_footer_and_esc_cancel_only_when_active_transfer`、`sftp_runtime_generation_drops_stale_events_and_syncs_busy`、`switching_sessions_preserves_per_session_sftp_state_and_filter`、`credential_manager_long_list_scrolls_and_mouse_maps_original_rows`、`credential_chooser_credentials_and_host_choosers_scroll_long_lists`、`sftp_panel_long_list_scrolls_and_mouse_maps_visible_rows`、`transfer_failure_cancel_and_scan_failure_messages_are_retained_in_chinese`、`sidebar_long_host_list_scrolls_and_mouse_maps_visible_rows`、`port_forward_long_list_scrolls_and_maps_visible_rows`。
* `tests/sftp_workflow.rs`（7，真实临时 sshd + App 级事件泵）：`app_upload_download_recursive_overwrite_confirm_and_batch_policy`、`app_rename_confirm_and_directory_operations`、`esc_cancels_large_upload_rebuilds_sftp_cleans_temp_preserves_target_and_advances_queue`、`stop_sftp_runtime_cancels_cleans_and_reconnect_resumes_cwd_or_falls_back_home`、`overwrite_confirm_cancelled_on_session_switch_preserving_runtime_and_retry`、`switching_two_live_sftp_runtimes_preserves_state_and_transfer_continues`、`sftp_focus_esc_sends_raw_esc_when_no_active_transfer_and_terminal_mode_unchanged`。
* `src/main.rs`（新增 2）：`toggle_sftp_hides_panel_but_keeps_runtime_for_session`、`exec_action_sftp_upload_opens_local_browser_and_download_queues_selected_file`；扩展 `disconnect_keeps_record_with_readonly_state`（断开保存重载标记与 resume cwd、停止旧 runtime）与 `close_session_by_id_aborts_tasks_cleans_sftp_and_clamps_active`（关闭保存 resume cwd）。
* 既有测试更新：`src/app.rs` / `tests/ui_tests.rs` / `tests/mouse_menu.rs` / `src/keymap.rs` 改用 `SftpRuntime` 运行时注入；会话切换测试改为验证保留 runtime 不销毁；帮助测试放大渲染高度以完整覆盖新增 R5 帮助小节；`tests/common/mod.rs` 的 sshd 就绪检测增加 50ms 后二次确认进程存活与端口可连（降低并行测试端口竞争导致的偶发连接拒绝）。
* `scripts/pty_smoke.py`：新增 PASS-3c / PASS-3d（真实二进制打开 SFTP 面板切到 SFTP 焦点、按 `u` 打开本地浏览器并校验路径栏/隐藏文件/按钮，再关闭恢复）。

### 17.3 阶段 2-R5 验收实跑结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **409 passed / 0 failed**（247 lib + 16 bin + 6 forward_integration + 8 forward_ui + 3 jump + 4 keepalive + 37 mouse + 6 password + 6 proxy + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh + 5 transfer_integration + 39 ui + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（含 PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4，全部通过） |

阶段 2 合计新增测试：R4 23 个（349→372）+ R5 37 个（372→409）= **60 个**（≥50 目标）。

### 17.4 与方案的差异 / 遗留

1. **重命名覆盖确认**与传输覆盖确认共用 `OverwriteConfirmModal` / `ResolveOverwrite`：跳过/全部跳过在重命名场景等价“跳过重命名”，取消关闭确认；覆盖/全部覆盖执行 `rename_replace`。
2. **覆盖确认取消按钮**：`p` 跳过当前、`Enter/y` 覆盖当前、`a` 全部覆盖、`s` 全部跳过、`Esc/n` 取消；批次级“全部覆盖/全部跳过”记忆保存在 `SftpRuntime.batch_policy`，队列清空/下一个批次开始时复位；取消单个任务不写入批次策略。
3. **本地浏览器初始目录**复用 `config.general.download_dir`（缺失回退 `$HOME` 并在弹窗提示 `notice`），而不是固定 `$HOME`；路径栏/过滤/隐藏文件开关状态属于模态框本地状态，不持久化。
4. **取消流程同步等待**：`cancel_active_transfer` 在 App 协调者内等待任务完成（上限约 2.6s，任务内 close 上限 2s）并重建 SFTP，期间界面阻塞但保证不会用旧 generation 继续操作；超时则 `AbortHandle` 强制中止并依赖 `File` Drop `close_nowait`，随后新会话尽力删除跟踪到的临时路径。
5. **按钮“跳过”**：方案文字选项为“覆盖/全部覆盖/跳过/取消”，实现额外提供“全部跳过”按钮与 `s` 键（与方案键位 `s` 对应），并保留 `p` 作为跳过当前键。
6. **滚动窗口上限**：模态框/本地浏览器列表一次最多显示 8 行（标题 `[位置/总数]`），SFTP 列表与侧栏按实际面板高度显示；鼠标命中矩形仅记录可见窗口内行并映射回原始下标，窗口外行不可点击。帮助弹窗沿用既有 `help_scroll` 机制（同样显示位置/总数）。
7. **SFTP 面板隐藏**：`s` 隐藏面板仅设 `sftp_visible=false` 并保留 runtime/队列/活动传输；切换会话到非 Live 时同样只隐藏不销毁，切回 Live 复用 runtime（无 runtime 时才由主循环按需 `open_sftp_session`）；`X`/断开/关闭/退出才停止 runtime 并保存 resume cwd。
8. **R4 阶段遗留的旧测试语义调整**：原“切换非 Live 会话清理 SFTP 单例”改为“保留各会话 runtime，仅隐藏/禁 SFTP 与收回焦点”；原 `switching_sessions_hides_sftp...` 不再期望 `ReloadSftpForActive`（runtime 已存在），仅在无 runtime 时为 Live 会话返回重载动作。
9. **未实现（明确留待后续）**：SFTP 并行传输/断点续传/限速、远程任意目标路径选择、本地浏览器写权限/新建/删除本地文件、SOCKS5 认证转发、CLI 非交互命令（R9）、`[keybindings]` 配置解析与界面（R8）。

---

## 18. 阶段 3（R6 搜索 / R12 滚轮与响铃 / R11 URL）变更与测试

实现日期：2026-12-18。阶段 3 按 R6 → R12 → R11 顺序实现（每项独立 commit 落在 master，未 push），不含阶段 4+。完整测试明细如下；总测试数由阶段 2 的 409 增至 **461（+52）**。

### 18.1 改动摘要

| 方面 | 实现内容 |
| --- | --- |
| R6 `src/search.rs`（新） | `SearchMatch { line, col_start, col_end }`（`col_end` 不含）；`find_matches`/`search_terminal` 直接扫描网格全部历史 + 当前屏幕（alt screen 仅当前屏幕 `0..rows`），行坐标用 `Line`（历史为负），跳过 `WIDE_CHAR_SPACER` 并把宽字符映射为两列，行尾空白裁剪、大小写不敏感（Unicode 小写展开映射回原始字符下标）非重叠单行子串匹配；`scroll_delta_to_reveal` 计算把目标行滚入视口的增量；`SearchState`（active/editing/query/cursor/matches/current）支持输入编辑（插入/Backspace/Delete/左右/Home/End/清空）、`set_matches_bottom_most`、`next_match`/`prev_match` 循环、`match_label`（`第 k/n 个匹配`/`无匹配`）、`highlight_at`（Match/Current） |
| R6 App / UI / keymap / 菜单 | `App.search: SearchState`；`start_search`/`exit_search`/`refresh_search`/`reveal_current_search_match`/`handle_search_key`；`handle_key` 在过滤之后、模式之前优先消费搜索按键（输入态 Esc/Enter/Backspace/Delete/左右/Home/End/Ctrl+U/字符；导航态 n/N/Esc，Backspace 回输入态）；实时增量搜索定位最底部匹配并滚动到视口，状态栏 Info 同步计数/无匹配；`start_search` 要求有活动会话并结束列表过滤输入；切换/关闭活动会话关闭搜索；`draw_search_bar` 占用提示栏行显示 `搜索: <query▏>` 与右侧计数（窄宽度截断）；`TerminalState::render_with_search` 叠加高亮：普通匹配黄底黑字、当前匹配额外 `REVERSED | BOLD`，宽字符占位格同样着色；查询变化/清除/退出设置 `force_redraw`；`Intent::SearchScrollback`/`IntentId::SearchScrollback`、全局绑定 `f`（`shown=focus_terminal`，SFTP 上下文过滤以保证 `f` 仍为 `SftpRefresh`）、`?` 帮助与提示栏同步；菜单「视图→搜索回滚」；README 更新 |
| R12 配置 | `GeneralConfig.wheel_scroll_lines`（默认 3，serde default+skip，1..=50）、`wheel_gesture_quiet_ms`（默认 145，0..=1000）、`bell_enabled`（默认 true）；`validate()` 中文错误；App 启动校验并在状态栏报告非法值且回退 App 生效默认值（3/145） |
| R12 `src/input.rs`（新） | `WheelDirection`、`WheelBatch::lines(lines_per_step)`、`MAX_WHEEL_BATCH_STEPS=12`、`WheelReducer`：`push`（同方向静默窗口内累计；反向或旧手势静默已到则输出旧批次并开启新手势）、`flush_due`（静默到点输出）、`interrupt`（按键/非滚轮鼠标立即结束输出）、`take_batch` 裁剪累计步数至 12；访问器 `is_pending`/`pending_direction`/`pending_steps`/`quiet_ms`/`set_quiet_ms` |
| R12 App/主循环/UI | App 字段 `wheel_reducer`/`wheel_target`/`wheel_scroll_lines`/`wheel_gesture_quiet_ms`/`bell_enabled`/`bell_last_shown`；`handle_mouse_at` 滚轮走 `handle_wheel_scroll`（目标 Terminal/Modal/Sidebar/Sftp/Ignore，跨区域先结束旧手势；终端向主提示栏返回 `[Action::None]`），非滚轮鼠标事件与任意按键 `interrupt_wheel`；`apply_wheel_batch`：终端 `scroll_display(±steps × wheel_scroll_lines)`，弹窗列表（凭据/管理/选择/跳板/转发管理/主机选择/URL 选择/本地浏览器按过滤可见项）/帮助滚动/侧栏/SFTP 选中移动；`poll_wheel(now)` 由主循环每 tick 调用；`TerminalState` `BellListener` 置位由 `poll_bell(now)` 消费全部会话标志，`bell_enabled` 时状态栏 Info `🔔 响铃`（1 秒节流合并：显示后 1 秒内只消费不重复显示），禁用时仅消费；不发声；主循环同时调用 `poll_wheel`/`poll_bell` |
| R12 `src/term.rs` | 本地 `pub struct BellListener { pub flag: Arc<AtomicBool> }` 实现 `EventListener`（仅 `Event::Bell` 置位）；`Term<BellListener>`，每 `TerminalState` 独立 `bell_flag`；`BellListener::new`/`new_flag`/`flag`/`take`；`TerminalState::bell_flag`/`bell_pending`/`take_bell`/`consume_bell` |
| R11 `src/url.rs`（新） | `UrlSpan`/`UrlMatch`/`ViewportUrl`；`strip_ansi_and_controls`（CSI/OSC/单字符转义与其它控制字符，制表/换行转空格）；`trim_url_trailing`（尾部 `.,;:!?'"\`*` 与中文标点、不配对右括号按配对计数裁剪）；`find_url_spans`（正则识别 `http/https/ssh/sftp://` 与 `mailto:`，排除前导 ASCII 字母数字/下划线，清理后校验 scheme 后有目标内容，返回字符列范围）；`find_urls` 按行扫描并按 URL 去重保留首次出现；`ViewportUrl::contains_cell`；`OpenerPlan`/`opener_plan_with`/`opener_plan`/`build_command`（`WTUI_OPENER` 覆盖，macOS `open`/Linux `xdg-open`，`Command::new(program).args([url])` 不经过 shell，stdio 置空）；`open_url`/`open_url_with_timeout`/`open_url_with_plan` 轮询 `try_wait` 异步有界等待（默认 `OPEN_TIMEOUT=2s`，超时 kill+wait），非零退出返回程序名+退出码/信号原因，spawn/等待失败中文原因；`sanitize_status_text` |
| R11 term/App/UI/主循环 | `TerminalState::visible_urls` 按视口行扫描网格（宽字符列映射、控制字符转空格、行尾裁剪）并调用 `find_url_spans` 映射到视口列范围；`App.viewport_unique_urls`/`open_url_from_viewport`/`url_at_viewport_cell`/`on_url_open_result`；`Modal::UrlChooser(UrlChooserModal { urls, selected })` 滚动列表（↑/↓/j/k、Enter、Esc、鼠标行点击、滚轮）；命令模式终端焦点 `o`（全局绑定 `shown=focus_terminal`）与 `IntentId::OpenUrl`；`Action::OpenUrl` 由主循环 `tokio::spawn` 调 `url::open_url` 并发 `AppEvent::UrlOpenResult`；成功 `已打开 <URL>` Success，失败复制 URL 到现有剪贴板并提示 `已复制（无法打开：<原因>）`（剪贴板失败提示两者），状态/错误文本清理控制字符；`handle_mouse` 记录 Ctrl+左键命中（仅命令模式终端区域），Drag 标记已拖动保持拖选，Up 未拖动且同单元格返回 `Action::OpenUrl`；模态/菜单/终端模式不触发；`PendingUrlClick`/`url_press`；切换会话清除候选；README/帮助/提示栏同步 |
| 安全 / 兼容 | URL 打开参数数组不经 shell、`WTUI_OPENER` 单程序路径；错误/状态文本清理控制字符；无新依赖；旧配置缺省字段默认兼容；R6/R12/R11 互不破坏既有键位（SFTP `f` 仍刷新、终端模式 `f`/`o` 照常发送、命令模式 Ctrl+O 仍忽略） |

### 18.2 新增测试明细（+52，合计 461）

* **R6（+16）**
  * `src/search.rs`（9）：`empty_query_returns_no_matches`、`case_insensitive_and_multiple_matches_on_one_line`、`wide_characters_map_to_grid_columns`、`long_wrapped_lines_are_matched_per_grid_line`、`history_lines_use_negative_line_coordinates`、`alt_screen_only_scans_current_screen`、`scroll_delta_reveals_lines_above_and_below_viewport`、`search_state_editing_and_navigation`、`no_match_label`。
  * `src/app.rs`（5）：`search_keyboard_state_transitions_input_navigation_and_escape`、`search_navigation_cycles_and_escape_preserves_scroll_and_clears`、`search_no_match_shows_status_and_keeps_search_open`、`search_guard_sftp_f_refreshes_and_terminal_mode_f_is_remote`、`search_menu_item_starts_search`。
  * `tests/ui_tests.rs`（2）：`search_bar_highlights_matches_distinguishes_current_and_escape_clears`、`search_no_match_shows_hint_in_bar_and_status`；扩展 `vim_modes_with_live_session_send_expected_bytes` 验证终端模式 `f` 发送远端与命令模式 `f` 打开搜索。
* **R12（+17）**
  * `src/config.rs`（1）：`wheel_and_bell_config_defaults_roundtrip_and_validation`。
  * `src/input.rs`（7）：`same_direction_accumulates_until_quiet_timeout`、`quiet_boundary_zero_ms_flushes_immediately`、`quiet_elapsed_between_events_flushes_old_and_starts_new`、`reverse_direction_flushes_old_gesture_and_starts_new`、`keyboard_or_non_wheel_mouse_interrupt_flushes`、`batch_steps_are_capped_at_twelve`、`set_quiet_ms_updates_window`。
  * `src/term.rs`（3）：`bell_listener_sets_flag_only_for_bell_event`、`terminal_bell_flag_is_set_by_bel_byte_and_consumed`、`bell_flags_are_independent_per_terminal`。
  * `src/app.rs`（5）：`wheel_gesture_merges_applies_lines_and_quiet_flush`、`wheel_keyboard_interrupt_and_batch_cap`、`wheel_uses_configured_speed_and_invalid_values_fallback`、`wheel_in_modal_moves_list_selection_and_sidebar_moves_selection`、`bell_poll_status_throttle_and_disabled_consumes_only`。
  * `tests/ui_tests.rs`（1）：`bell_status_is_rendered_in_status_bar`。
* **R11（+19）**
  * `src/url.rs`（11）：`recognizes_supported_schemes_and_ignores_others`、`trims_trailing_punctuation_and_unpaired_brackets`、`strips_ansi_and_control_characters_and_returns_column_ranges`、`multiple_matches_on_one_line_have_correct_ranges`、`find_urls_is_per_line_and_deduplicates`、`no_urls_on_plain_text_or_bad_schemes`、`viewport_url_contains_cell_checks_row_and_columns`、`opener_plan_uses_override_or_platform_default_without_shell`、`open_url_env_fake_opener_receives_single_arg_without_shell`、`open_url_reports_nonzero_exit_spawn_failure_and_timeout`、`env_override_parse_handles_non_utf8_and_empty`。
  * `src/term.rs`（2）：`visible_urls_map_wide_char_columns_and_rows`、`visible_urls_only_scans_viewport_and_cleans_trailing_punctuation`。
  * `src/app.rs`（3）：`open_url_key_opens_single_or_lists_multiple_and_dedupes`、`ctrl_click_url_opens_without_drag_and_keeps_drag_selection`、`url_open_result_success_fallback_clipboard_and_sanitizes_text`。
  * `tests/ui_tests.rs`（3）：`url_chooser_modal_renders_and_click_row_opens`、`ctrl_click_on_terminal_url_opens_and_drag_keeps_selection`、`terminal_key_bar_shows_search_and_url_hints`。
* **既有测试更新**：`tests/mouse_menu.rs` 视图菜单项数 3→4；`src/keymap.rs` 绑定表新增 `f`/`o` 后既有提示栏/帮助/冲突测试自动覆盖并通过。

### 18.3 阶段 3 验收实跑结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **461 passed / 0 failed**（293 lib + 16 bin + 6 forward_integration + 8 forward_ui + 3 jump + 4 keepalive + 37 mouse + 6 password + 6 proxy + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh + 5 transfer_integration + 45 ui + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过） |

阶段 3 新增测试拆分：R6 16 个（409→425）+ R12 17 个（425→442）+ R11 19 个（442→461）= **52 个**（≥35 目标）。

### 18.4 与方案的差异 / 遗留

1. **R6 绑定位置**：`f` 放在 `GLOBAL_COMMAND` 并以 `shown = focus_terminal` 控制显示，同时在 `Context::CommandSftp` 过滤该全局绑定（与既有全局 `h` 被 SFTP 隐藏文件开关覆盖一致），从而在 SFTP 焦点保留 `f` 刷新且 120 列终端提示栏仍能完整显示 `? 帮助`；`f`/`o` 在侧栏/SFTP 不显示提示。导航态 `n` 从当前（初始为最新）循环到列表下一个（末尾回绕到最早），`N` 反向；Backspace 可从导航态回到输入态（额外便利）。搜索栏右侧与状态栏均显示匹配计数（状态栏 Info 4 秒过期）；搜索栏不支持鼠标点击定位输入。新输出到达时不会自动重算已有匹配网格坐标，需重新输入查询词刷新。菜单“搜索回滚”追加在视图菜单末尾（菜单项数 3→4，既有按命令名查找的测试自动适配）。
2. **R12 滚轮与响铃**：单批上限 12 步按累计原始滚轮步数裁剪（`min(steps,12) × wheel_scroll_lines` 行），而非限制最终行数；滚轮批次在静默窗口到点后的主循环 tick 应用（循环 tick 约 60ms，因此最多比静默窗口多等一个 tick）；`wheel_gesture_quiet_ms=0` 时边界立即输出；非法 `wheel_scroll_lines`/`wheel_gesture_quiet_ms` 在启动状态栏报中文错误并在 App 内回退默认值（不重写 `config.general` 字段）；原代码只有终端区滚轮，本阶段补充了模态列表/侧栏/SFTP/帮助的滚轮移动以兼容“滚轮滚动列表”语义；响铃 1 秒节流为“显示后 1 秒内只消费不重复显示”，首次立即显示，禁用时仍消费清除标志；`poll_bell` 遍历全部会话避免非活动会话响铃丢失。
3. **R11 URL**：`o` 为全局命令模式绑定（任意焦点可用，侧栏/SFTP 提示栏与帮助同步显示，终端模式不触发）；视口多个 URL 使用新增 `Modal::UrlChooser` 复用 `ScrollWindow` 与行点击；Ctrl+左键仅在命令模式终端区域且未发生 Drag 事件、释放位置与按下单元格一致时打开，拖动保持文本选区；模态/菜单/终端模式不触发；`WTUI_OPENER` 仅作为程序路径（不解析附带参数）；`find_url_spans` 返回全部出现位置供点击命中，`find_urls` 按 URL 全局去重保留首次出现；清理尾部标点/不配对括号，仅剩 scheme 的结果被丢弃；不识别 OSC 8 超链接、裸域名或 `ftp://`；opener 失败/非零退出/超时回退复制原始 URL 到现有剪贴板，状态/错误文本清理 ANSI/控制字符；`open_url_with_plan` 以 10ms 间隔轮询 `try_wait` 实现非阻塞有界等待（默认 2s，超时 kill+wait）；`WTUI_OPENER` 环境变量测试单元测试内部用 `tokio::sync::Mutex` 串行。
4. **未实现（留阶段 4+）**：R9 CLI、`--proxy` 命令行、R15 macOS 真机清单、R8 自定义键/片段、R7 凭据与导出、R13 分组排序、R10 WindTerm 导入等；阶段 3 未新增 pty_smoke 专用步骤（保持既有全部 PASS），相关逻辑由单元/界面/真实进程测试覆盖。

---

## 19. 阶段 4（R13 主机组织 / R8 键位与片段 / R7 凭据与配置维护 / R10 WindTerm 导入逻辑）变更与测试

实现日期：2026-12-18。阶段 4 按 R13 → R8 → R7 → R10 顺序实现（每项独立 commit 落在 master，未 push），不含阶段 5 R9 CLI 重构。总测试数由阶段 3 的 461 增至 **535（+74）**。

### 19.1 改动摘要

| 方面 | 实现内容 |
| --- | --- |
| R13 配置 / 模型 | `HostConfig` 新增 `group` / `tags` / `favorite`（serde default + skip 空值）；`GeneralConfig.host_sort`（默认 `"manual"`，skip 默认，校验 `manual/name/recent`）；`parse_tags` 逗号分隔 trim 去空保序去重；`HostDraft` 增加分组/标签/收藏字段（`HOST_FIELDS` 14 项，编辑器 Enter/Space 切换收藏） |
| R13 App / 侧栏 / 排序过滤 | `host_matches_filter`：空白分词，含任意 `group:`/`tag:`/`is:` 前缀即按 AND 逐 token（`group:` 精确忽略大小写、`tag:` 任一标签精确、`is:fav` 仅收藏、普通 token 子串匹配名称/地址/有效用户名/备注/分组/标签）；无前缀保持整串 trim 子串；`filtered_host_indices` 收藏置顶 + `manual/name/recent` 稳定排序；`visible_hosts` 视图映射与 `rebuild_visible_hosts`/`set_host_sort`；`delete_host` 同步删除引用转发规则并保存；`mark_host_connected` 更新 `last_connected_at` 并在 SSH Ready 时保存；侧栏渲染 `★`、`[分组]`、`#标签` 并按 Unicode 宽度截断；鼠标/键盘选中按可见顺序映射回真实下标；非法 `host_sort` 启动状态栏报错并回退 `manual` |
| R8 配置 / 片段模型 | `AppConfig.keybindings: BTreeMap<String,String>`（`[keybindings]`，空不写出）与 `snippets: Vec<Snippet>`（`[[snippets]]`，空不写出）；新增 `src/snippet.rs`：`Snippet { name, payload, send_newline=true }`、`validate_snippet(s)`（名称非空唯一、内容无 NUL）、`encode_snippet`（bracketed paste 先包裹 payload 再单独 `\r`；普通模式 payload+可选 `\r`）、`display_name`/`preview` |
| R8 keymap / 菜单 / App / UI | `Intent::SendSnippet` / `IntentId::SendSnippet("send_snippet")` 加入 `ALL`，全局绑定 `S`；`parse_keybindings` 解析 intent/键名并按顺序做冲突检测，未知/非法/冲突忽略并中文错误；`IntentId::parse` 支持 `set_password`/`set_key_passphrase`/`focus_next`/`focus_prev`/`enter_terminal`/`filter` 别名；`context_for` 覆盖新模态；会话菜单新增「快捷命令片段…」；`Modal::Snippets`/`SnippetEditor` 列表与三字段编辑（名称/内容/发送回车）支持键盘/鼠标/滚动窗口、新建/编辑/删除/发送、持久化失败回滚；`S` 打开列表，`Enter` 发送到当前活动 Connected 会话，无会话提示「请先连接到一个主机」；启动/保存时校验并状态栏报告非法绑定/片段；提示栏/帮助/README 同步 |
| R7.1 主机密钥确认 | `HostKeyConfirmModal` + `hostkey_queue`：`HostKeyMismatch`（目标/跳板，带名称/旧指纹/新指纹）标记 Failed 后入队并在无模态框时逐个展示；`trust_host_key_mismatch` 校验 known_hosts 仍等于旧指纹（否则报已过期）→ 更新并保存配置（失败回滚）→ 标记该 SessionId 已信任 → 新 attempt Pending 并返回 `Action::ReconnectTrusted` 重连一次；`decline_host_key_mismatch` 保持 Failed；同 SessionId 再次不匹配不再弹框；主循环调用 `show_next_hostkey_confirm`；UI 渲染指纹/警告/角色与队列，鼠标按钮可点击 |
| R7.2 修改主密码 | 菜单「主机 → 修改主密码…」；`ChangeMasterPasswordModal` 三字段（旧/新/确认）掩码；`open_change_master_password` 阻止未启用/锁定；`submit_change_master_password` 校验旧密码、新密码非空且两次一致；`Vault::change_master_password` 用新随机 salt + Argon2id 重加密，写同目录 0600 `vault.bin.tmp` + fsync → 旧文件 `.bak` 0600 → rename → fsync 目录，失败清理临时文件并保留原文件，内存旧密钥清零；成功状态栏「主密码已修改」；模态 UI/键盘/鼠标完整 |
| R7.3 自动锁定 | `GeneralConfig.vault_auto_lock_secs`（默认 0，校验 ≤86400，非法回退 0 并状态栏报错）；`Clock` trait + `SystemClock` 注入；任意键/鼠标/粘贴 `touch_activity` 刷新；主循环 `check_auto_lock`；`lock_vault` 丢弃 vault（zeroize）、清空全部会话 `SessionCreds` 并标记 `creds_cleared_by_lock`、关闭凭据/密码/代理/改密模态框并把凭据请求重新排队、保留无关模态框用于解锁后恢复、显示 `Modal::Locked`（掩码输入主密码）；活 SSH 会话不断开；`submit_vault_unlock` 解锁后恢复模态框并显示排队凭据请求；锁定期间禁止打开凭据管理/选择/主机密码编辑/私钥口令设置/修改主密码/导出/导入；`show_next_credential_request` 锁定期间不显示；`on_ssh_disconnected` 主机密钥队列与 `r7_integration` 验证真实会话保持 |
| R7.4 加密导出/导入 | 新增 `src/export.rs`：`EXPORT_MAGIC = "WTEX1"`、`ExportPayload`（配置/凭据/转发）、`ExportedCredential`/`ExportPayload`/`PendingExport`/`PendingImport` Debug 脱敏；Argon2id + ChaCha20-Poly1305 外层加密，默认与限制参数（m≤256MiB、t≤10、p≤4）、16 MiB 上限、tamper/magic/长度校验；`write_export_file` 0600 临时文件+fsync+`.bak`+rename+清理；`read_export_file` 大小校验；`plan_merge` 合并规则（凭据 id 新增/覆盖、重名 `原名 (imported N)`、主机覆盖与悬空引用清理、`proxy_url` userinfo 拒绝、proxy_jump 缺失/自引用/循环/多跳清理报告、转发按 id 合并/无效 host_id 跳过、known_hosts 导入优先计数、general 字段与 `SECURITY_FIELDS` 报告、keybindings/snippets 整体替换）；`atomic_commit`/`atomic_commit_with_fault` 多文件 0600 临时文件+`.bak` 顺序 rename 失败回滚与清理；App 导出/导入模态框（路径/导出密码/确认/导入密码，掩码与 `Zeroizing<String>`）、覆盖确认、合并确认框 `confirm_text()`、确认后原子提交 config/vault/forwards 并 `apply_merged_config`；未启用 vault 导出仅配置+转发、含凭据包导入要求 vault 已解锁；导入无配置路径报错 |
| R10 `src/windterm.rs` | 新增 `HostCandidate`、`ImportSummary`、`MAX_WINDTERM_INPUT_BYTES = 16 MiB`、`parse_windterm_sessions(text) -> (Vec<HostCandidate>, Vec<String>)`、`parse_windterm_file`、`import_into_config<C: AsRef<[HostCandidate]>>(cfg, candidates) -> ImportSummary`；递归扫描兼容数组/对象键/嵌套 `profiles/*/terminal/user.sessions` 等形状；缺失字段默认并中文警告、类型异常容错不崩溃、未知字段只报字段名；只提取名称/地址/端口/用户名/认证方式/私钥路径；**敏感字段（password/passwd/passphrase/passcode/secret/credential/encrypted/cipher/token/密码/口令/加密等）绝不读取值、不解密、不复制**，仅计数并在警告与摘要提示「请绑定 wtui 凭证」；host+port+user 去重；导入生成新 `windterm-<纳秒>-<序号>` id 不覆盖已有主机并报告已存在/重复/无效/敏感字段计数；输入超 16 MiB/Bad JSON/嵌套深度/会话数上限安全处理；CLI 子命令留待阶段 5 R9 |
| 安全 / 兼容 | 所有秘密输入掩码且不落配置/日志/状态栏/错误；导出凭据明文仅在外层 AEAD 与已解锁内存；临时文件 0600；R7/R8/R13/R10 均无新增外部依赖；旧配置缺省字段全部兼容；`S` 新绑定遵循既有 keymap 优先级，提示栏/帮助覆盖同步；R10 不写任何日志 |

### 19.2 新增测试明细（+74，合计 535）

按套件增量：**lib 293 → 356（+63）**、**mouse_menu 37 → 40（+3）**、**ui_tests 45 → 51（+6）**、新增 **r7_integration 2 个（+2）**；bin 与其他集成套件数量不变。

* **R13（+13）**
  * `src/config.rs`（2）：`r13_host_group_tags_favorite_roundtrip_and_defaults`、`r13_host_sort_defaults_roundtrip_and_validation`。
  * `src/app.rs`（9）：`r13_parse_tags_trims_drops_empty_and_dedupes`、`r13_host_draft_roundtrip_and_editor_fields`、`r13_sidebar_filter_prefixes_and_old_behavior`、`r13_sidebar_filter_matches_credential_effective_username`、`r13_visible_hosts_sorting_favorites_and_stability`、`r13_invalid_host_sort_in_config_falls_back_to_manual_with_error_status`、`r13_sorted_view_keyboard_navigation_and_enter_use_original_mapping`、`r13_delete_host_removes_referencing_forwards_and_saves`、`r13_mark_host_connected_updates_timestamp_and_saves_config_only`。
  * `tests/ui_tests.rs`（2）：`r13_sidebar_renders_favorite_group_tags_and_truncates_safely`、`r13_sidebar_sorted_view_row_click_maps_to_original_host`。
* **R8（+19）**
  * `src/snippet.rs`（5）：`snippet_serde_defaults_and_roundtrip`、`snippet_validation_rejects_empty_duplicate_and_nul`、`encode_snippet_bracketed_sends_wrap_then_separate_cr`、`encode_snippet_plain_sends_payload_and_optional_cr`、`snippet_preview_sanitizes_control_chars`。
  * `src/keymap.rs`（1）：`r8_parse_keybindings_valid_invalid_conflicts_and_aliases`。
  * `src/config.rs`（1）：`r8_app_config_keybindings_and_snippets_roundtrip`。
  * `src/app.rs`（7）：`r8_app_loads_keybindings_and_help_keybar_show_overrides`、`r8_invalid_keybindings_and_conflicts_reported_and_ignored`、`r8_invalid_snippets_on_load_reported_in_status`、`r8_save_config_validates_keybindings_and_snippets`、`r8_snippet_crud_validation_and_persistence`、`r8_snippet_send_without_session_and_keyboard_open`、`r8_snippet_list_keyboard_flows`。
  * `tests/mouse_menu.rs`（2）：`r8_snippet_list_and_editor_are_clickable`、`r8_session_menu_snippet_item_opens_list`。
  * `tests/ui_tests.rs`（3）：`r8_snippet_list_and_editor_render_with_scroll_window`、`r8_key_bar_and_help_include_snippet_and_override_keys`、`r8_snippet_send_chunks_follow_bracketed_paste_and_newline`。
* **R7（+34）**
  * `src/config.rs`（1）：`r7_vault_auto_lock_config_defaults_roundtrip_and_validation`。
  * `src/export.rs`（8）：`r7_export_container_roundtrip_and_no_plaintext_secrets`、`r7_export_rejects_tampering_argon2_limits_and_oversize`、`r7_export_file_roundtrip_is_0600_and_cleans_tmp`、`r7_merge_credentials_rename_and_references`、`r7_merge_clears_proxy_jump_cycles_missing_and_rejects_userinfo_proxy_url`、`r7_merge_forwards_known_hosts_general_and_replacements`、`r7_atomic_commit_backup_rollback_and_cleanup`、`r7_vault_encode_with_merged_entries_roundtrip`。
  * `src/vault.rs`（2）：`r7_change_master_password_rotates_and_creates_0600_bak`、`r7_change_master_password_failure_cleans_temp_and_keeps_original`。
  * `src/app.rs`（19）：`r7_host_key_mismatch_modal_shows_role_label_and_fingerprints`、`r7_host_key_trust_updates_saves_reconnects_once_and_second_mismatch_fails_without_modal`、`r7_host_key_trust_checks_current_known_hosts_is_still_expected`、`r7_host_key_mismatch_cancel_marks_failed`、`r7_change_master_password_requires_vault_and_validates_inputs`、`r7_change_master_password_modal_keyboard_flow`、`r7_host_menu_has_change_master_password_entry`、`r7_auto_lock_fires_on_timeout_clears_vault_and_session_creds`、`r7_auto_lock_input_resets_timer_and_unlock_restores`、`r7_auto_lock_closes_credential_modal_and_queues_requests_for_unlock`、`r7_auto_lock_requeues_proxy_auth_and_manual_password_modals`、`r7_auto_lock_disabled_without_vault_or_when_zero_and_invalid_config`、`r7_credential_manager_and_change_password_require_unlock`、`r7_export_import_roundtrip_to_another_directory_vault_and_references`、`r7_export_no_vault_only_config_and_forwards_and_import_requires_vault_for_credentials`、`r7_export_overwrite_confirm_and_cancel_and_import_cancel_clears_pending`、`r7_import_commit_failure_rolls_back_and_cleans_temps`、`r7_import_dangling_refs_cleaned_and_general_security_changes_reported`、`r7_export_import_modals_validate_and_mask`。
  * `tests/mouse_menu.rs`（1）：`r7_host_key_confirm_and_export_modals_clickable`。
  * `tests/ui_tests.rs`（1）：`r7_host_key_confirm_locked_and_export_modals_render_masked`。
  * `tests/r7_integration.rs`（2，真实 TestSshd）：`r7_host_key_mismatch_trust_updates_known_hosts_and_reconnects_successfully`、`r7_auto_lock_keeps_live_ssh_session_connected`。
* **R10（+8）**
  * `src/windterm.rs`（8）：`r10_parse_normal_sessions_array_and_auth_mapping`、`r10_parse_nested_profiles_and_session_map`、`r10_parse_missing_fields_and_type_anomalies_warn_without_panic`、`r10_parse_unknown_fields_warn_without_values`、`r10_parse_dedupes_by_host_port_user`、`r10_sensitive_fields_skipped_counted_never_leak`、`r10_oversized_input_and_bad_json_rejected_gracefully`、`r10_import_into_config_generates_ids_dedupes_and_preserves_existing`。
* **既有测试更新**：`tests/mouse_menu.rs` 主机编辑器行数 11→14、主机菜单项数 7→10（新增修改主密码/导出/导入）、会话菜单项数 4→5（快捷命令片段）；`src/keymap.rs` 绑定表新增全局 `S` 后提示栏宽度断言由 400 调至 600、`tests/ui_tests.rs` 终端提示栏宽度由 140 调至 220；`src/export.rs` / 合并测试期望按实际跳过计数校正。测试夹具全部为合成 JSON/临时文件/临时 sshd，敏感值均为一次性伪随机串，不写真实用户目录。

### 19.3 阶段 4 验收实跑结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **535 passed / 0 failed**（356 lib + 16 bin + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 51 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（临时 sshd 已启动；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过） |

阶段 4 新增测试拆分：R13 13 + R8 19 + R7 34 + R10 8 = **74 个**（461 → 535，≥60 目标）。

### 19.4 与方案的差异 / 遗留

1. **R13**：`host_sort` 仅提供配置字段与 `App::set_host_sort` API，未增加菜单/快捷键切换 UI；收藏在所有排序模式下始终置顶，分组仅作侧栏展示与过滤元数据（不折叠、不参与分组排序）；标签为逗号分隔、区分大小写的保序去重文本；`group:`/`tag:` 精确匹配（忽略大小写），`is:` 仅支持 `is:fav`，含任意前缀 token 即启用 AND 分词，否则保持旧整串子串；`last_connected_at` 随 Ready 更新并在保存配置时写出（仅 `last_connected_at` 变化也会保存）；删除主机在确认框显示将删除的转发规则数，`delete_host` 同时移除规则并停止运行中的转发，分别保存配置与 `forwards.toml`（若删除主机后某规则仍失败会返回错误但主机已删除的边界未做跨文件事务回滚）。
2. **R8**：`[keybindings]` 只覆盖 `IntentId::ALL` 中 45 个命令模式 intent（另接受 6 个别名），模态/菜单/终端不可覆盖；无按键绑定图形设置界面，需编辑 `config.toml`；非法/未知/冲突条目按映射顺序逐个解析并忽略，状态栏合并报告中文错误；片段编辑器的文本输入为单行交互（`Enter` 结束编辑，不支持在弹窗内输入换行），配置文件中允许换行但禁止 NUL；发送仅针对当前活动且 Connected 会话，无会话提示并保留列表；`S` 新全局绑定位于 `GLOBAL_COMMAND`（priority 2）。
3. **R7**：主机密钥信任每次 SessionId 最多重连一次，第二次不匹配直接失败不弹框；取消信任会以 `HostKeyMismatch` 标 Failed 并保留错误；`known_hosts` 过期（当前值不等于展示旧值）或保存失败拒绝更新并回滚内存；修改主密码只支持已解锁且启用的 vault，`.bak` 为同目录 `<文件名>.bak` 并覆盖旧备份；自动锁定检查在主循环 tick（约 60ms）执行，锁定后活跃 SSH 连接不打断、仅清内存凭据并排队凭据请求，`--no-vault`/未启用 vault 不启用；导出/导入的 WTEX1 容器包含 `config`（含 hosts/known_hosts/keybindings/snippets）、凭据条目与转发规则，不含运行期状态；未启用 vault 导出仅配置/转发；含凭据导入要求本地 vault 已启用且解锁；导入需要显式配置路径（无路径报错），多文件原子提交失败回滚并清理临时文件；合并时 `proxy_url` 含 userinfo 拒绝该主机、转发无效 `host_id` 跳过并报告、`known_hosts` 冲突导入覆盖计数、keybindings/snippets 整体替换；`general` 安全相关字段变化仅在确认框列出并随合并覆盖。
4. **R10**：基于公开已知 WindTerm 会话 JSON 结构的假设（支持数组、`sessions` 数组/对象映射、嵌套 `profiles/*/terminal/user.sessions`、字符串内嵌 JSON 等变体），未用真实 WindTerm 导出样本校准，全部为合成夹具测试；本阶段只提供 `src/windterm.rs` 解析/合并纯函数与单元测试，**`wtui import windterm` CLI 子命令留待阶段 5（R9）接入**，TUI 未加菜单入口（按任务为可选项）；认证方式映射识别 password/publickey/privatekey/key/key_or_password（含对象 `type/method`），未知/非字符串按密码处理并警告；敏感字段（含中文键名与 `pass`/`pw`/`pwd`）只计数并跳过，值不读入候选/警告/摘要/配置；去重键为小写 host + port + 去空白 username；导入生成 `windterm-<纳秒>-<序号>` 唯一 id 不覆盖已有主机，候选内/已存在重复分别计数；超大输入（>16 MiB）直接拒绝并警告。
5. **文档与清理**：README 已更新 R7/R8/R13/R10 功能、配置示例（`host_sort`/`vault_auto_lock_secs`/分组标签收藏/`[keybindings]`/`[[snippets]]`）、完整 `IntentId` 列表、过滤语法与安全说明；`docs/ROADMAP.md` 追加阶段 4 实现记录；`.tmp` 临时规格文件已删除（不入库）。阶段 5 待办：R9 CLI 重构与 WindTerm 导入子命令、R15 macOS 清单等。

---

## 20. 阶段 5（R9 CLI 非交互模式 / R15 macOS 手工清单 / 全量验收与方案收尾）变更与测试

实现日期：2026-12-18。阶段 5 完成 R9（`src/cli.rs`、`ssh.rs` 无头连接入口、`Cargo.toml` tokio `signal` feature、真实二进制集成测试）、R15（`docs/MACOS_TEST_CHECKLIST.md`）以及最终 README / ROADMAP / TEST_REPORT 收尾；提交落在 master（未 push）：`30bfd81`（R9）、`cbbc87d`（R15）、本文件所在最终文档提交。总测试数由阶段 4 的 535 增至 **553（+18）**。**macOS 真机待验证，不阻塞 Linux 自动验收。**

### 20.1 改动摘要

| 方面 | 实现内容 |
| --- | --- |
| R9 clap / 入口 | CLI 定义移至 `src/cli.rs`（`Cli` / `Commands` / `HostsCommand` / `ImportCommand` / `ExecArgs` / `CpArgs` / `ForwardArgs`）；全局选项 `--config --vault --no-vault --verbose --password-stdin --proxy <url>` 均为 clap `global = true`，可置于子命令前后；无子命令仍运行原 TUI；`--help`/`-V` 退出 0；clap 解析错误映射退出码 125 且 stderr 以 `wtui: ` 开头 |
| R9 无头连接 | `src/ssh.rs` 将连接核心拆为 `connect_internal`（`open_shell` 开关），新增 `HeadlessConnection` / `establish_headless`（复用直连/代理/跳板/认证/TOFU/事件与终态去重，但不打开 shell/PTY）；`HeadlessConnection` Drop 取消底层流与跳板句柄；注入目标 `ForwardRegistry` 供 Remote 转发使用 |
| R9 `hosts list` | 输出 `id<TAB>name<TAB>host:port<TAB>user<TAB>认证方式`（`密码`/`私钥`/`私钥/密码`）；**不解锁凭据库**（错误 `WTUI_MASTER_PASSWORD` 仍成功），不输出秘密；配置读取/校验错误 125 |
| R9 `exec` | 主机按 id / 唯一名称 / host 地址匹配（多匹配 125）；`command...` 单空格拼接（引号需作为单参数传入，README 写明 `bash -lc '...'` 用法）；默认 `exec(false, ...)` 无 PTY：`Data`→stdout、`ExtendedData`（ext=1 及其他 ext）→stderr；`ExitStatus` 0..=255 原样透传；`ExitSignal` 映射已知信号为 `128+signal`，未知/无退出状态 255；`--request-pty` 申请 PTY（80×24）合并输出到 stdout；`--timeout` 覆盖连接+执行总超时（超时 124）；`--identity` 覆盖目标私钥路径并优先 key；连接/认证/用法/配置错误 125，本地错误 stderr 统一 `wtui: ` 前缀（中文） |
| R9 `cp` | `<host>:<remote> <local>`（下载）与 `<local> <host>:<remote>`（上传）；复用 `sftp.rs`/`transfer.rs`（原子临时文件替换、递归跳过符号链接/深度 32、32 KiB 分块）；文件精确目标、目录已存在/不存在目标语义与 `cp -r`/`scp -r` 习惯一致；进度/完成/错误全部写 stderr；目标已存在无 `--force` 传输前 125，`--force` 覆盖且不残留 `.wtui-*`；连接/认证/SFTP 错误 125 |
| R9 `forward` | `-L [bind:]port:target_host:target_port` / `-D [bind:]port` / `-R [bind:]port:target_host:target_port`（缺省 bind `127.0.0.1`；`-R` 允许 0 由远端分配并打印实际端口）；复用 `forward.rs` 引擎与注册表；前台运行，stderr 打印监听状态；先 poll 注册 `tokio::signal::ctrl_c` 再启动监听避免竞态；Ctrl+C 后 `RunningForward::stop()`（本地取消监听、远端 best-effort `cancel_tcpip_forward`）并有界等待 ≤3 秒，退出码 0；启动/绑定/认证/参数错误 125；Cargo.toml tokio 增加 `"signal"` feature |
| R9 `import windterm` | 发现 `<dir>/profiles/*/terminal/user.sessions`（或直接文件路径，兼容 `<dir>/user.sessions`）；复用 `src/windterm.rs` 容错解析与 16 MiB 上限；**只导入主机**、不导入/解密密码口令、警告/摘要/配置不含敏感原文；按 host+port+user 去重不覆盖已有；警告 stderr、摘要 stdout（含跳过数量与「请绑定 wtui 凭证」）；`--dry-run` 不写盘；非 dry-run 有新增时 `AppConfig::save` 原子保存（0600）；不解锁凭据库 |
| R9 凭据/解锁/代理契约 | vault 延迟解锁（hosts list/import 不解锁；仅需要 `credential_ref`/`key_passphrase_ref`/代理 `*_auth_ref` 的 exec/cp/forward 解锁）；主密码来源 `WTUI_MASTER_PASSWORD` → `--password-stdin`（stdin 第一行）→ TTY 关闭回显提示（stderr；无 TTY 125）；不接受 argv 明文密码；代理认证 `proxy_auth_ref` 优先，否则 `WTUI_PROXY_USER`/`WTUI_PROXY_PASSWORD` → TTY 同时提示用户名+密码，缺失 125；`--proxy` 不含 userinfo（含 `@` 125 不回显），仅作用于直接拨号跳，优先级 `--proxy` > 该跳 `proxy_url` > `general.ssh_proxy` > 直连；ProxyJump 覆盖跳板机代理、目标 `proxy_url` 不使用；认证仅用主机绑定凭证或私钥（`--identity` 覆盖并优先 key）；`KeyOrPassword` 先密钥含口令失败再绑定密码；密码认证缺 `credential_ref` 125 提示绑定凭证（无 `--ask-pass`）；带口令私钥缺口令来源 125 中文错误不挂起；CLI 不交互请求 SSH 密码/口令；秘密不进日志/stderr/快照 |
| R9 退出码契约 | 远端 0..=255 原样透传；本地错误 125；本地超时 124；远端信号 128+signal；未知/无退出状态 255；远端恰返回 124/125 时以 stderr 是否带 `wtui: ` 区分。README §2.5.3 单列 |
| R15 macOS 清单 | 新增 `docs/MACOS_TEST_CHECKLIST.md`：Homebrew 安装/默认路径 `~/.config/windterm-tui`、`brew test wtui`、`Cmd+C/V` 与 `Ctrl+Shift+C/V`、`pbcopy/pbpaste`、Terminal.app/iTerm2 右键与 Ctrl+左键、拖选、窗口 resize、菜单/会话栏点击、中文输入、快捷键覆盖、SFTP/转发/代理/CLI 冒烟、验收记录表；**macOS 真机待验证，不阻塞 Linux 自动验收** |
| 文档与清理 | README 新增 §2.5 CLI 章节、退出码契约、新功能与限制；`docs/ROADMAP.md` 顶部 R1–R15 实现状态总览 + §13 最终实现记录与差异汇总；删除 `.tmp/` 临时规格/日志；工作区干净 |

### 20.2 新增测试明细（+18，合计 553）

按套件增量：**lib 356 → 368（+12）**、新增 **`tests/cli_integration.rs` 6 个（+6）**；bin 与其他集成套件数量不变（16 bin、其余集成 163 + 6 = 169；总计 368 + 16 + 169 = **553**）。

* **`src/cli.rs` 单元测试（12）**：`exit_code_constants`、`parse_cp_remote_side_detection`、`parse_forward_specs_local_dynamic_remote`、`signal_exit_code_maps_known_and_unknown`、`resolve_host_matches_id_unique_name_or_address`、`remap_prefix_helpers_rewrite_remote_and_local_paths`、`discover_windterm_finds_profiles_and_direct_file`、`prepare_hop_password_without_credential_ref_is_error`、`prepare_hop_key_missing_path_and_encrypted_without_passphrase_error`、`prepare_hop_identity_overrides_key_path_and_prefers_key`、`build_proxy_rejects_userinfo_without_echoing`、`proxy_credential_prefers_env`。
* **`tests/cli_integration.rs`（6，真实 `wtui` 二进制 + 临时 sshd/TestUser/EchoServer 夹具）**：
  * `cli_help_parsing_hosts_list_and_config_errors`：`--help`/`exec --help`/`-V`、未知参数与缺命令 125、全局选项前置/后置、`hosts list` 不解锁 vault（错误主密码仍 0 且无秘密）、配置语法/校验错误 125。
  * `cli_import_windterm_dry_run_dedupe_and_no_secrets`：多 profile 合成 WindTerm 样本、dry-run 不写盘、敏感字段不落盘/不泄露、摘要含新增/跳过与「请绑定 wtui 凭证」、再次导入去重不覆盖已有、直接文件路径、缺失路径 125。
  * `cli_exec_key_auth_outputs_pty_timeout_signal_and_errors`：多参数拼接、按 id/唯一名称/host 地址匹配与多匹配 125、stdout/stderr 分流、远端退出码 7/124/125 透传、`--timeout 1` 本地 124 与 `wtui:` 前缀、`--request-pty` TTY 合并、远端 TERM 143、密码主机无 `credential_ref` 125、`--identity` 覆盖、`--proxy` userinfo 拒绝不泄露、代理连接失败 125、连接失败 125。
  * `cli_exec_password_vault_keypassphrase_and_key_or_password_fallback`：`WTUI_MASTER_PASSWORD` 密码认证成功、`--password-stdin` 只取第一行、错误主密码/无 TTY 无来源/`--no-vault` 均 125、错误密码认证 125 不泄露、无绑定凭证 125、加密私钥 + `key_passphrase_ref` 成功、缺口令来源 125 不挂起不泄露、`KeyOrPassword` 密钥被拒回退绑定密码、无密码绑定 125。
  * `cli_cp_upload_download_directory_force_and_auth_error`：上传/下载单文件、进度/完成写 stderr 无 `.wtui-*` 残留、目标存在无 `--force` 125 不改动、`--force` 原子覆盖（上传与下载）、目录递归上传/下载跳过符号链接、认证/绑定错误 125。
  * `cli_forward_local_dynamic_remote_ctrl_c_and_bind_failure`：`-L` 回声与 Ctrl+C 退出 0/端口释放、`-D` 无认证 SOCKS5 握手+CONNECT+回声+Ctrl+C、`-R` 远端监听→本地回显+Ctrl+C 退出 0、绑定占用失败 125。
* **测试隔离**：所有 CLI 集成测试通过 `Command` 运行 `CARGO_BIN_EXE_wtui`，设置临时 `HOME`/`XDG_CONFIG_HOME`、显式 `--config/--vault`、移除环境变量；不写真实 `~/.config`；临时 sshd/TestUser/EchoServer 均在 Drop 清理；测试密码与主密码为一次性随机或临时值，未写入日志/快照。

### 20.3 阶段 5 全量验收实跑结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **553 passed / 0 failed**（368 lib + 16 bin + 6 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 51 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（临时 sshd 已启动；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过；"全部通过"） |

阶段 5 新增测试拆分：R9 18 个（12 单元 + 6 集成）= **18 个**（535 → 553，满足任务要求覆盖范围）。

### 20.4 与方案的差异 / 遗留

1. **R9 CLI**：`exec` 默认 `exec(false, ...)`（want_reply=false）；`--request-pty` 时扩展 stderr 也并入 stdout；`--password-stdin` 仅消费第一行且 `exec` 不转发 stdin；`--identity` 在原认证为 `Password` 时提升为 `KeyOrPassword`（先 key，失败回退绑定密码）；`cp` 文件/目录目标语义与 `cp -r`/`scp -r` 习惯一致（已存在目录或以 `/` 结尾放入其中，目录复制到不存在目标时目标即根），冲突在传输前扫描；`forward` 缺省 bind `127.0.0.1`、`-R` 允许端口 0、Ctrl+C 处理器提前注册、停止等待有界 3 秒；CLI 首次 TOFU 指纹不写回 `config.toml`（仅使用 `[known_hosts]` 已有指纹拒绝不匹配；`import windterm` 保存配置）；`hosts list` 认证方式输出中文标签；无子命令 TUI 行为不变，`--password-stdin`/`--proxy` 仅 CLI 子命令生效。
2. **R10（gated）**：真实 WindTerm 导出样本仍待主人提供后校准；当前基于公开结构假设与合成夹具（8 单测 + CLI import 集成测试）；只导入主机、不解密凭据、TUI 无菜单入口。
3. **R15**：macOS 真机手工验证待做（清单见 `docs/MACOS_TEST_CHECKLIST.md`），**不阻塞 Linux 自动验收**。
4. **历史差异**：阶段 0–4 的差异保留于 `docs/TEST_REPORT.md` §14.4/§15.5/§16.4/§17.4/§18.4/§19.4 与 `docs/ROADMAP.md` §13.3；包括单跳跳板、代理协议范围、自动重连固定 2s、SFTP 串行队列/无断点续传、R4 Dynamic 仅无认证、R6 单行搜索、R11 URL scheme 限制、R8 仅命令模式 intent 覆盖、R7 信任重连一次/自动锁定 tick/导出 `.bak` 覆盖等。
5. **清理**：`.tmp/` 下阶段 5 规格文件与测试日志已在提交前删除；`.tmp/` 保留被 `.gitignore` 忽略（不存在更好）；仓库保持干净。

---

## 21. item 40 修复：WindTerm 导入识别 `session.*` / `ssh.*` 前缀字段与 SSH 协议过滤

实现日期：2026-12-18。针对 `wtui import windterm --dry-run <user.sessions>` 对真实 macOS WindTerm `profiles/default.v10/terminal/user.sessions`（JSON 数组 52 条：45 条 `SSH` + 7 条 `Shell`）输出「新增 0 台主机」的问题，本次仅做定点修复，不改版本号、不做无关重构。总测试数由 553 增至 **558（+5）**（lib 368 → 372，`cli_integration` 6 → 7）。

### 21.1 改动摘要

| 方面 | 实现内容 |
| --- | --- |
| 前缀字段归一化 | `src/windterm.rs` 新增 `strip_known_prefix()` / `key_matches_alias()`：识别 `session.` / `ssh.` 前缀（大小写不敏感）并剥离后匹配既有别名表；保留原有扁平 key 行为。`session.target` / `session.host` / `session.hostname` → host，`session.port` → port，`session.label` / `session.name` → name，`session.protocol` → protocol，`ssh.user` / `ssh.username` → username，`ssh.authType` → authType，`ssh.privateKey` / `ssh.privateKeyPath` / `ssh.identityFile` → privateKey。`get_prefixed_field()` 保证 `session.target` 优先于任何其它 host 别名（含扁平 `host` 与 `session.host`/`session.hostname`）。 |
| `looks_like_session` | hint 与名称回退匹配覆盖前缀字段（含 `session.target`、`session.protocol`、`ssh.user`、`ssh.authType`、`ssh.privateKey`、`session.label` 等）；`session.uuid` / `session.description` / `session.group` / `ssh.verifyServerFingerprint` 视为已知字段，不再误报未知字段。 |
| 协议过滤 | 解析会话前先读 `protocol`（含 `session.protocol`）：仅导入 `SSH`（`eq_ignore_ascii_case`，前后空白容错）；缺失/空 protocol 保持既有行为作为候选；显式非 SSH（`Shell` 等）在其它字段检查前直接跳过，不产生逐条警告。`WindtermParseReport.skipped_protocol` 记录数量，`ImportSummary.skipped_protocol` 在 `summary_line()` 输出「跳过非 SSH 协议 N 台」；非字符串协议给出警告并计入跳过。 |
| 降级与安全语义 | 缺失 username/authType 仍降级为 username 空、默认密码认证；缺失 `session.label` 时 name 回退 host；`session.port` 支持数字或数字字符串，非法回退默认 22 并警告；敏感字段（`password`/`passphrase` 等，含带前缀 key）仍只计数不导入、不输出原文；去重与新增 id 逻辑不变。 |
| CLI 入口 | `src/cli.rs` `import windterm` 改用 `parse_windterm_file_report()`，把解析阶段的 `skipped_protocol` 累加进 `ImportSummary` 后输出摘要；数组文件可直接读取，`--dry-run` 不写盘。 |
| 测试 | `src/windterm.rs` 新增 4 个单元测试（累计 12 个 WindTerm 单测）；`tests/cli_integration.rs` 新增 1 个真实二进制集成测试（累计 7 个）。 |
| 文档 | README 更新 WindTerm 导入说明（前缀字段、仅导入 SSH、跳过统计、真实文件复核提示）与测试计数；本文件追加 §21。 |

### 21.2 新增测试明细（+5，合计 558）

* **`src/windterm.rs`（+4，WindTerm 单测 8 → 12）**：
  * `r10_parse_prefixed_session_fields_array_and_label_fallback`：`session.target`/`session.port`/`session.label`/`session.protocol` 数组解析、缺失 label 回退 host、`session.port` 字符串数字、`session.target` 优先于 `session.host`/`session.hostname`/扁平 `host`、已知前缀字段不报未知。
  * `r10_parse_prefixed_protocol_filters_non_ssh_case_insensitive`：`Shell`/`shell` 跳过且不产生警告、`ssh`/`SSH`/`Ssh` 识别、缺失 protocol 保留候选、跳过计数 2。
  * `r10_parse_prefixed_ssh_credentials_mapping`：`ssh.username`、`ssh.user`、`ssh.authType`、`ssh.privateKey`、`ssh.privateKeyPath`、`ssh.identityFile`、`ssh.verifyServerFingerprint` 映射且无缺用户名/认证警告。
  * `r10_parse_prefixed_52_session_fixture_imports_45_with_7_shell_skipped`：模拟 52 条（45 SSH + 7 Shell，含 uuid/description/group/verifyServerFingerprint）解析 45 台、跳过 7 条；导入摘要断言新增 45、跳过已存在/重复 0、跳过非 SSH 协议 7，配置主机 45 台。
* **`tests/cli_integration.rs`（+1，累计 7）**：
  * `cli_import_windterm_prefixed_array_dry_run_45_of_52`：真实 `wtui` 二进制读取 JSON 数组 `user.sessions` 文件，`--dry-run` 输出「新增 45 台主机；跳过已存在/重复 0 台；跳过非 SSH 协议 7 台」，Shell 会话不产生警告、未知前缀字段不告警、不写配置文件。
* 原有 8 个 WindTerm 扁平格式单测与 CLI `import windterm` 测试保持通过；敏感字段不落盘/不泄露断言保留。

### 21.3 验证结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **558 passed / 0 failed**（372 lib + 16 bin + 7 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 51 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（临时 sshd 已启动；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过；"全部通过"） |
| CLI 合成夹具 dry-run | 52 条 JSON 数组（45 SSH + 7 Shell） | ✅ 输出「WindTerm 导入：新增 45 台主机；跳过已存在/重复 0 台；跳过非 SSH 协议 7 台」，未写配置 |

### 21.4 遗留 / 待确认真实文件

* **需真实文件 dry-run 复核**：本机为 Linux，无法访问 macOS 上真实 `/Applications/WindTerm.app/Contents/MacOS/.wind/profiles/default.v10/terminal/user.sessions`；本次以 52 条合成夹具（按任务提供的真实字段 `session.target`/`session.port`/`session.label`/`session.protocol`/`session.uuid`/`session.description`/`session.group`、`ssh.verifyServerFingerprint`）验证，建议在 macOS 上用 `wtui import windterm --dry-run <user.sessions>` 复核输出是否为新增 45、跳过非 SSH 协议 7。
* 真实文件若含任务未列出的其它 `ssh.*`/`session.*` 字段，会按未知字段逐个给出警告（仅字段名、不含值），不影响导入；如确认存在可再加入已知列表。
* 未 push、未改版本号；仅修复 item 40，未做无关重构。


---

## 22. 修复：WindTerm 导入摘要未计入解析阶段重复会话

实现日期：2026-12-18。针对真实 macOS WindTerm `user.sessions`（JSON 数组 52 条：45 SSH + 7 Shell）中 5 组共 6 条相同 host:port 不同 label 的重复 SSH 会话（10.119.2.37×2、10.119.2.140×3、10.119.2.163×2、10.119.6.186×2、10.119.15.165×2，唯一 host:port 39 台）在解析阶段去重后仅出现在警告中、未计入 `ImportSummary.skipped_duplicates`，导致摘要显示「跳过已存在/重复 0 台」的问题。本次仅做定点修复，不改版本号、不做无关重构。总测试数由 558 增至 **560（+2）**（lib 372 → 373，`cli_integration` 7 → 8）。

### 22.1 改动摘要

| 方面 | 实现内容 |
| --- | --- |
| 解析报告计数 | `src/windterm.rs` `ParseState` 新增 `skipped_duplicates`：`process_session()` 在 host+port+user 去重命中时递增并保留原有「跳过重复会话」警告；新增 `WindtermParseReport.skipped_duplicates`（错误/超限/读取失败路径为 0）。 |
| 摘要合并 | `ImportSummary.skipped_duplicates` 语义明确为「候选内重复（含解析阶段文件内去重与导入阶段候选内重复）」，与 `skipped_existing` 共用摘要行「跳过已存在/重复 N 台」；解析去重已移除重复候选，导入阶段不会再次计数。已存在配置去重、非 SSH 协议跳过、无效候选、敏感字段计数语义不变。 |
| CLI 入口 | `src/cli.rs` `import windterm` 累加各文件 `report.skipped_duplicates` 并对 `summary.skipped_duplicates` 做一次加法合并后输出摘要；`--dry-run` 不写盘。 |
| 测试 | `src/windterm.rs` 新增 1 个单元测试（WindTerm 单测 12 → 13），并在 45/0 无重复夹具与既有解析去重测试中补充 `skipped_duplicates` 断言（解析去重 1、导入阶段 0，无重复计数）；`tests/cli_integration.rs` 新增 1 个真实二进制集成测试（累计 8 个）。 |
| 文档 | README 同步 WindTerm 导入摘要去重说明与测试计数（560 个；`cli_integration` 8 个）；本文件追加 §22。 |

### 22.2 新增/更新测试明细（+2，合计 560）

* **`src/windterm.rs`（+1，WindTerm 单测 12 → 13）**：
  * `r10_parse_prefixed_52_session_fixture_with_5_duplicate_groups_counts_6`：52 条（5 组共 11 条重复 SSH + 34 条唯一 SSH + 7 条 Shell）；断言解析候选 39、`skipped_duplicates == 6`、`skipped_protocol == 7`、6 条重复警告；合并摘要后新增 39、跳过已存在/重复 6、跳过非 SSH 协议 7，配置 39 台。
  * 更新 `r10_parse_prefixed_52_session_fixture_imports_45_with_7_shell_skipped`：补充无重复时 `report.skipped_duplicates == 0` 与摘要「跳过已存在/重复 0 台」保持。
  * 更新 `r10_import_into_config_generates_ids_dedupes_and_preserves_existing`：改用 `parse_windterm_sessions_report()` 断言解析去重 `skipped_duplicates == 1`，随后 `import_into_config` 的 `skipped_duplicates == 0`，验证解析阶段与导入阶段不重复计数。
* **`tests/cli_integration.rs`（+1，累计 8）**：
  * `cli_import_windterm_prefixed_array_with_duplicate_hosts_dry_run_39_of_52`：真实 `wtui` 二进制读取 52 条合成 `user.sessions`（45 SSH 含 6 条重复 + 7 Shell），`--dry-run` 输出「新增 39 台主机；跳过已存在/重复 6 台；跳过非 SSH 协议 7 台」，stderr 保留 6 条重复会话警告、Shell 无警告、前缀字段不报未知，且未创建配置文件。
* 原有 `cli_import_windterm_prefixed_array_dry_run_45_of_52`（45/0 无重复）与 `cli_import_windterm_dry_run_dedupe_and_no_secrets` 等保持通过；敏感字段不落盘/不泄露断言保留。

### 22.3 验证结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **560 passed / 0 failed**（373 lib + 16 bin + 8 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 51 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（临时 sshd 已启动；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过；"全部通过"） |

### 22.4 遗留

* 真实 macOS WindTerm 文件仍需用更新后的 `wtui import windterm --dry-run <user.sessions>` 复核摘要是否显示「新增 39 台主机；跳过已存在/重复 6 台；跳过非 SSH 协议 7 台」。
* 未 push、未改版本号；仅修复本次摘要计数问题，未做无关重构。

---

## 23. 修复：终端历史内容刷新丢失（只显示当前输入行 / 选区可见 / SFTP 切换闪一下消失）

实现日期：2026-12-18。针对线上反馈：正常登录后终端只显示等待输入的 shell 行、拖选后历史可见；SFTP 切换目录时历史闪现后消失。本次仅修复渲染路径并补回归测试，不改版本号、不做无关重构。总测试数由 560 增至 **567（+7）**（仅 `tests/ui_tests.rs` 51 → 58，其余套件数量不变）。

### 23.1 根因确认

* `src/ui.rs::draw_terminal` 在 `Connected` 且非 `force_redraw` 时调用 `term.damaged_rows()`（基于 `Term::damage()`）取得脏行，仅把这些行画进 `frame.buffer_mut()`，然后 `reset_damage()`。
* ratatui 每帧 `Frame` 的缓冲区是全新/清空的；未绘制的行在新帧里就是空白。首帧或 `force_redraw` 帧走整屏绘制，历史可见；下一帧若只重绘光标/末尾脏行，前面所有历史行即变空白，表现为“只显示当前输入行”。鼠标选区/拖选、搜索或 `force_redraw`（如 SFTP 切换目录触发的重绘）那一帧整屏渲染历史短暂出现，下一帧又只画脏行 → “闪一下消失”。根因与初步定位一致。
* 排查 `src/ui.rs` 其它 `draw_*`：仅 `draw_terminal` 使用增量/脏行裁剪；其余均渲染完整控件区域（`cell_mut` 仅用于叠加终端光标，不依赖上一帧内容），未发现同类隐患。

### 23.2 修复与改动文件

| 文件 | 改动 |
| --- | --- |
| `src/ui.rs` | `draw_terminal` 每帧调用 `term.render_with_search(frame.buffer_mut(), area, None, search)` 整屏渲染完整可见区；移除按 damage 行裁剪路径；保留 `reset_damage()` 防止 damage 累积；`force_redraw` 语义保留（无坏处）。光标叠加、选区、搜索高亮、只读/占位逻辑不变。 |
| `src/term.rs` | 更新模块与 `render` 文档注释：说明每帧整屏渲染原因、`rows = Some(..)` 仅适用于调用方自维护后备缓冲的场景；`TerminalState::damaged_rows` 保留为库 API/测试（既有 `damage_tracks_dirty_rows` 单测通过）。 |
| `tests/ui_tests.rs` | 新增 7 个回归测试（见 §23.3），均使用每帧新建 `TestBackend`/`Buffer` 的现有 `render` 辅助。 |
| `README.md` | 功能清单与文件说明中“脏行优化/脏行渲染”改为每帧整屏渲染实际行为；更新测试计数（567 / lib 373 / ui_tests 58）。 |
| `docs/TEST_REPORT.md` | 追加本节（根因、修复、回归测试与验证记录）。 |

### 23.3 新增回归测试（+7，`tests/ui_tests.rs` 51 → 58，合计 567）

修复前验证：除占位/只读帧间保持用例外，其余 6 个终端历史用例均失败（第二帧/后续帧历史行空白），确认可复现原 bug。

* `terminal_history_persists_on_second_frame_after_damage_reset`：喂入 `line1\r\nline2\r\n$ `，首帧整屏渲染并 reset damage 后，用新的 `TestBackend`/`Buffer` 渲染第二帧（无新输出），断言 `line1`、`line2`、`$` 仍在缓冲区（修复前失败）。
* `terminal_history_persists_when_only_last_line_updates`：首帧后仅向末尾喂入 `cmd\r\nnext-output`（部分脏行），断言第 1、2 行历史仍在且新输入/输出可见（修复前失败）。
* `terminal_history_persists_after_force_redraw_and_sftp_layout_change`：真实 sshd Live 会话 + SFTP 面板，强制整屏重绘帧后继续渲染下一帧、再次切换/重绘后下一帧，断言两行历史与 SFTP 条目不消失（修复前失败）。
* `terminal_selection_and_history_persist_across_frames`：建立选区后连续两帧断言历史保留且选区 `REVERSED` 高亮保持（修复前失败）。
* `terminal_search_highlight_and_history_persist_across_frames`：回滚搜索命中后连续两帧断言历史保留且黄色匹配高亮保持（修复前失败）。
* `placeholders_and_readonly_content_persist_across_frames`：Pending 空终端占位两帧、Disconnected 只读内容两帧、Failed 空终端占位两帧均保持（回归保护，修复前已通过）。
* `terminal_history_survives_resize_between_frames`：窗口缩小并 `term.resize` 后连续两帧断言历史保留（修复前失败）。

### 23.4 验证结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **567 passed / 0 failed**（373 lib + 16 bin + 8 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 58 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（临时 sshd 已启动；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过；"全部通过"） |

### 23.5 遗留 / 风险

* 每帧整屏渲染对终端尺寸（宽×高）复杂度为 O(宽×高)；当前 TUI 尺寸可接受，且避免了持久化后备缓冲的复杂状态同步。
* `TerminalState::render/render_with_search` 的 `rows = Some(..)` 参数作为库 API 保留但 TUI 不再使用；如有外部调用需自行保证目标缓冲区持有未重绘行内容。
* 未 push、未改版本号；仅修复本次终端渲染丢失历史问题，未做无关重构。


---

## 21. v0.6 阶段 A–D + F 最终验收（2026-12-18）

本节是在 §1–§20（R1–R15 历史实现）之后的 v0.6 验收补充；完整权威需求见 `docs/WORKSPACE_REQUIREMENTS.md`（v0.6），未修改已确认需求。

### 21.1 自动验收结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **634 passed / 0 failed**（425 lib + 23 bin + 8 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 66 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制 PTY 冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui`（连续 3 次） | ✅ **3/3 全部 PASS**（临时 sshd；每次 PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4） |

> `scripts/pty_smoke.py` 已适配单实例锁：凭据库创建/错误主密码阶段先于长期持有 `.lock` 的主 TUI 进程执行，随后主 TUI 以 `--no-vault` 运行，避免同配置目录双实例冲突。每个 PTY 子进程在终止/退出路径都执行 `SIGKILL`/`killpg` 后阻塞 `waitpid` 回收并关闭 PTY fd，且启动下一实例前用非阻塞 `flock` 确认 `config_root/.lock` 已释放，消除了 SIGKILL 异步释放锁导致的偶发 `写锁冲突` 竞态。

### 21.2 实现范围与测试覆盖

1. **i3 树与工作区**：`src/workspace.rs`（arena + `ContainerId` + `parent`、二元 Split/Tabbed/Stacked、`PaneId` 独立、比例 0.1–0.9、折叠/删除/移动/交换/平衡/focus parent、方向性几何焦点）；新增不变式、交换移动、工作区不回收、分屏取消、Tab 映射、鼠标拖分割线/双击 1:1、工作区 chip 点击等测试。
2. **Mod / 输入优先级**：`src/keybind.rs`/`src/keymap.rs` 完整修饰键 KeyChord、窗口 intents 覆盖/冲突检测、`window_mod_key = auto|super|alt|ctrl+alt|ctrl+shift`（auto 保守回退 Alt）、`window_mod_in_terminal=false` 默认透传、复制粘贴 > 窗口 Mod > 命令单键 > 远端、`Mod+v/b` Super 冲突别名、`Mod+Shift+q/x`、resize 模式、最大化/平衡/focus parent；状态栏显示模式与生效 Mod，提示栏/帮助由 keymap 单一数据源生成。
3. **凭证配对/安全查看/认证恢复（§11–§12）**：`HostConfig.credential_refs` 一次性迁移与清空不回填、双字段冲突告警、多选配对弹窗、0/1/多配对登录解析、跳板机独立配对、取消不建 Pending/空会话、`CredentialSlot` 元数据与槽位清理、统一用户名显示、凭据管理后台 Argon2 主密码复核/60 秒无操作自动掩码/关闭锁定退出强清、明文不落盘不进日志状态、认证失败强制 Command + `p` 重输/换凭证 + `R` 重新解析 + y/N 更新库（默认 N）+ 公钥被拒无纯重输项。
4. **分组/颜色（§13）**：`AppConfig.groups`、主机颜色三态、10 色调色板 + `#RRGGBB`（含 6 位输入规范化大写）、非法加载告警/编辑拒绝、大小写不敏感组名合并、组管理模态框（新建/重命名/删除确认/颜色/多选分配主机）、主机编辑器 15 字段与分组/颜色选择器、侧栏 grouped（默认）/flat、组标题色块+计数无折叠箭头、未分组最后、过滤隐藏空组、主机行 `█ ` 固定色块、组标签组色、主机选择器与会话栏色块、主题/color_mode 与用户色块解耦、宽字符截断安全。
5. **设置/主题/帮助/色彩（§7–§8）**：4 分类 26 项设置与生效时机标注、`SettingsModal` 原子写回 config.toml（不动 vault/forwards/hosts）、当前项/分类恢复默认确认、6 套主题（default 保持既有 chrome 外观）、`?` 速查 + `H`/F1/菜单完整手册（可滚动、`/` 搜索、`n` 下一处）、`TERM`/`COLORTERM`/`color_mode` 新会话生效、远端 PTY env 与 16/256/24-bit 渲染断言、CLI exec 复用 TERM/COLORTERM、README 5 分钟速查与远端 shell 彩色说明。
6. **持久化（§6）**：`src/persist.rs` 版本 1 `workspace.json`（0600 原子写）、损坏备份 `workspace.json.bak`（0600）后空白启动、恢复工作区树/比例/active/focus/侧栏/SFTP 状态与每 Pane cwd、占位 Disconnected 不建会话、未找到主机禁止连接并用选择器替换 `host_id`、Enter/R/双击走凭证解析并绑定原 Pane、SFTP/cwd/转发恢复标记、`persist_scrollback_lines` 纯文本 `scrollback/<pane-id>.txt`（0600/0700）只读历史块与连接清除、`restore_workspace=off` 禁用、500ms 防抖 + 正常/信号退出保存、GUI 长期 `.lock`/CLI 写操作短锁、`single instance` 冲突中文提示。
7. **兼容/导入导出/CLI**：WTEX1 保留 `groups`/主机 `color`/`credential_refs`，WindTerm `session.group` 导入为组名（不导入颜色），`hosts list` 追加组/颜色/配对数，CLI exec PTY 使用配置的 TERM/COLORTERM。

### 21.3 实现差异与已知限制（如实记录）

- **Mod 自适应的能力探测**：`auto` 仅在显式环境标记 `WTUI_SUPER_KEYS=1` 或 `WTUI_KEYBOARD_PROTOCOL=kitty|kitty-enhanced` 时选择 Super；未确认时一律回退 Alt（不做事件丢失猜测）。合并后（批次 A）仅在 kitty/WezTerm/Ghostty/foot 环境标记或显式 `WTUI_KEYBOARD_PROTOCOL` 下探测并 push 增强键盘协议，失败/普通终端静默回退 Alt；Terminal.app/iTerm2/kitty/WezTerm/Ghostty 的真实 Super 可达性按 `docs/MACOS_TEST_CHECKLIST.md` §11 在 macOS 真机手工验证。
- **`restore_auto_connect = true` 的安全范围**：自动连接仅针对“公钥认证 + 有私钥路径 + 无 `key_passphrase_ref` + 无 `credential_refs`”的安全候选；密码类和带绑定凭据的主机保持待连接占位，由用户按 Enter/R/双击触发 §11.3 解析，避免静默使用密码。
- **完整手册搜索**（v0.6 阶段验收时）为单次 `/查询` 跳转首命中、`n` 跳下一处；批次 C 已增强为 Enter/`n` 正向循环回绕、`N` 反向循环、显示 `匹配 k/n`、无匹配提示且不移动（仍无高亮/多词/正则），见 §27。
- **远端 shell 彩色输出**：PTY 仅传递 TERM/COLORTERM；彩色提示符、`ls` 配色仍取决于远端 shell 配置，无法由 TUI 单方面保证。
- **历史 R10 限制保留**：WindTerm 真实导出样本仍需主人脱敏样本校准；仅导入主机和组名，不解密凭据/颜色。

---

## 24. 需求复核批次 A（A1–A5：P0 硬缺口）

实现日期：2026-12-20。针对《键盘/多平台按键/鼠标/遗漏需求复核》的批次 A，仅实现 A1–A5，不触碰批次 B/C；不新增联网依赖、不修改版本号/Formula、不改系统 `sshd` 或真实用户配置。自动化测试总数由 634 增至 **651（+17：lib +13、bin +4）**。

### 24.1 改动文件

| 文件 | 改动摘要 |
| --- | --- |
| `src/main.rs` | 启动时在支持的终端环境探测并 push crossterm 增强键盘协议；正常退出、错误返回与 panic 清理路径先 pop 再离开 alternate screen；确认关闭工作区时异步停止全部会话并兜底清理 SFTP/cwd；新增键盘协议与工作区关闭测试 |
| `src/keymap.rs` | `resolve_super_keyboard_support` 纯函数与 env/实际启用优先级；`auto` 状态/帮助提示；新增 `WindowPrevChild`/`WindowNextChild`（`Mod+[`/`Mod+]`）单一绑定源、状态栏提示与帮助/手册；Shift+数字窗口绑定回归测试 |
| `src/keybind.rs` | `KeySpec::matches` 对数字兼容 CSI-u `数字+SHIFT` 与传统终端 Shift 后符号（`!@#$%^&*(`/`)`），要求符号形态带 SHIFT；`shift+1` 解析和标签保持明确 |
| `src/ui.rs` | 认证失败占位页按折行/居中规则生成整行 `p`/`R` 命中区；Stacked/嵌套 Tabbed 标题项命中区与标题宽度共用同一标签；工作区 chip 宽度、命中与 `● ` 活动标记共用权威文本；新增纯函数/渲染测试 |
| `src/app.rs` | `keyboard_protocol_enabled` 状态接入 `auto`；认证失败占位鼠标点击复用键盘 `p`/`R`；标题子项左键切换/右键菜单与窗口子项 intent；工作区右键/Ctrl+左键菜单、关闭确认、清理与活动连接判定；新增 App 级回归测试 |
| `src/workspace.rs` | `Workspace::cycle_active_child` 向上找最近可切换 Tabbed/Stacked 并循环；`WorkspaceSet::remove` 处理活动区邻接切换、至少保留一区、编号不重排/空位复用 |
| `src/menu.rs` | 新增 `WorkspaceContext` 菜单与 `RenameWorkspace`/`CloseWorkspace` 项 |
| `README.md` | 同步增强协议/`auto` 判定、`Mod+[`/`Mod+]`、Shift+数字双形态、嵌套标题点击、工作区右键/Ctrl+左键关闭与 `● ` 标记、认证失败占位页点击、测试计数与已知限制 |
| `docs/MACOS_TEST_CHECKLIST.md` | §11.1 增加协议实际启用/失败回退/env 覆盖与退出恢复；§11.2 增加嵌套标题/关闭工作区/活动标记/Shift+数字；§11.4 增加认证失败占位点击 |
| `docs/ROADMAP.md` | 增加批次 A 实现状态与自动验收摘要 |
| `docs/TEST_REPORT.md` | 更新顶部结论并追加本节 |

### 24.2 实现要点

1. **A1 增强键盘协议真正落地**：`src/main.rs` 使用 `DISAMBIGUATE_ESCAPE_CODES | REPORT_ALL_KEYS_AS_ESCAPE_CODES`；在 kitty/WezTerm/Ghostty/foot 环境标记或显式 `WTUI_KEYBOARD_PROTOCOL=kitty|kitty-enhanced` 下探测/尝试 push，普通终端不等待查询超时。输入读取线程移到 push 之后，避免消费探测响应。仅在 push 成功后记录状态并 pop；正常退出、错误返回和 `TerminalCleanupGuard` panic 清理均先 `PopKeyboardEnhancementFlags` 再 `LeaveAlternateScreen`/`DisableMouseCapture`，不启用 bracketed paste/focus。`resolve_super_keyboard_support` 优先级为 `WTUI_SUPER_KEYS=1/0` > `WTUI_KEYBOARD_PROTOCOL` 显式标记 > 本次实际启用成功 > Alt；状态栏键位提示、`?` 速查与 `H` 手册显示协议状态及 `auto` 原因。未实现“按键丢失”伪探测。
2. **A2 Shift+数字归一化**：数字 `0..=9` 的 `KeySpec::matches` 同时接受 `Char(数字)+SHIFT` 与 `Char(!@#$%^&*()` 或 `)`)+SHIFT；符号形态必须带 SHIFT，所以无 SHIFT 的字面 `!` 不误触 `shift+1`；字面符号 spec 原有语义保持不变。`shift+1` 解析为数字 code + SHIFT，label 为 `Shift+1`。`WINDOW_BINDINGS` 的 `Mod+Shift+1..9` 在 Alt、CtrlAlt、Super 三种 Mod 下均通过双形态测试。
3. **A3 认证失败占位页鼠标可点击**：`placeholder_content` 标出认证失败恢复行与重试行，`placeholder_action_hits` 依据 `render_placeholder` 的居中/折行/裁剪规则生成整行命中矩形；仅 `Failed + auth_failure_kind` 且终端为空时生成。`handle_mouse_at` 在模态框、菜单、工作区/会话/标题/分割线之后、Pane 终端点击之前处理；点击 `p` 先聚焦对应 Pane/会话再调用统一 `trigger_auth_failure_p`（键盘 `p` 共用），点击 `R` 复用 `dispatch_intent(Intent::Reconnect)`。非认证失败占位页不触发。
4. **A4 嵌套 Tabbed/Stacked 交互**：`Layout.stack_title_items` 记录 Stacked 与嵌套 Tabbed 每个可见标题项（根 Tabbed 不重复）；左键 `set_active` 并聚焦可见叶子，右键先切换再沿用 Pane 上下文菜单。新增 `Intent::WindowPrevChild`/`WindowNextChild`，默认 `Mod+[`/`Mod+]`，从当前焦点向上找最近 Tabbed/Stacked 循环 active 并分别更新焦点、活动会话、状态栏与 SFTP 重载；根 Tabbed 复用同一逻辑，命令模式裸 `[`/`]` 继续循环会话。帮助/速查/key bar 自动同步。标题 `✕`/中键关闭未实现（任务允许的可选项），已写入文档。
5. **A5 工作区关闭与活动标记**：`WorkspaceSet::remove` 始终保留至少一区；关闭活动区优先切更大编号现存区，否则回退更小；编号不重排，`switch`/`Mod+数字` 可在关闭槽位按需重建。工作区 chip 右键或 Ctrl+左键打开「重命名工作区 / 关闭工作区」菜单；空区直接关闭，非空区 `Modal::Confirm(ConfirmAction::CloseWorkspace)` 显示 Pane/会话数，取消不变；确认后主循环先异步关闭各会话（停止 Live/转发/SFTP 传输）再清理凭据队列、hostkey、SFTP runtime/cwd、焦点/zoom/search 等并移除工作区，布局由防抖/退出保存。`workspace_has_active_connection` 仅统计绑定到该区 Pane 的 `Connected/Authenticating/Reconnecting`；非活动 chip 显示 `● ` 前缀，宽度/命中/绘制共用 `workspace_chip_label`。未读无事件源，未定义；空且非活动工作区不自动回收。

### 24.3 新增/更新测试明细（+17，合计 651）

* **`src/keybind.rs`（+1）**：`shift_digits_match_csi_u_and_legacy_symbol_forms_without_unshifted_conflict`。
* **`src/keymap.rs`（+3）**：`auto_mod_uses_enabled_protocol_and_env_overrides_with_safe_fallback`、`window_shift_digit_bindings_accept_legacy_symbols_for_alt_ctrlalt_and_super`、`child_switch_bindings_are_in_quick_help_full_help_and_key_bar`。
* **`src/workspace.rs`（+2）**：`cycle_active_child_walks_nested_tabbed_stacked_and_root_in_both_directions`、`remove_workspace_picks_neighbor_reuses_closed_slot_and_refuses_last`。
* **`src/ui.rs`（+3）**：`workspace_activity_marker_and_chip_label_share_width_and_hit_rect`、`placeholder_action_hits_only_auth_failure_and_align_with_rendered_rows`（含 40 列窄 Pane 折行断言）、`nested_tabbed_stack_title_items_match_rendered_title_widths`。
* **`src/app.rs`（+4）**：`auth_failure_placeholder_mouse_p_and_r_match_keyboard_semantics`、`nested_stack_title_click_and_window_child_keys_cycle_with_root_regression`、`workspace_close_menu_confirmation_empty_active_and_no_auto_reclaim`（含右键/Ctrl+左键、取消/确认、空区/活动区/非活动空区/最后区）、`workspace_active_connection_marker_counts_only_connecting_or_live_states`。
* **`src/main.rs`（+4）**：`keyboard_protocol_probe_env_and_attempt_logic_are_conservative`（含失败 writer）、`keyboard_protocol_push_and_restore_sequence_use_expected_flags_and_order`、`terminal_cleanup_guard_only_runs_while_armed`、`confirm_close_workspace_stops_sessions_cleans_sftp_and_switches`。

### 24.4 验证结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **651 passed / 0 failed**（438 lib + 27 bin + 8 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 66 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（临时 sshd；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过；"全部通过"） |

### 24.5 遗留 / 风险

* 真实 kitty/WezTerm/Ghostty/foot 与 macOS Terminal.app/iTerm2 的 Super 送达、协议 push/pop 恢复只能在真终端手工验证；Linux 自动测试验证了协议序列、条件分支、状态判定与事件归一化，不覆盖真实终端应答。
* 为避开普通终端 `supports_keyboard_enhancement()` 的查询等待，探测仅在常见支持终端的环境标记或显式 `WTUI_KEYBOARD_PROTOCOL` 下发起；自定义终端可用显式标记强制尝试。
* 嵌套 Tabbed/Stacked 标题条未提供 `✕`/中键关闭；现有 `Mod+Shift+q/x`、命令模式 `w` 与 Pane/会话栏关闭路径保持可用。
* 工作区 `● ` 仅表示绑定 Pane 处于 `Connected/Authenticating/Reconnecting`；未读标记因无事件源尚未定义。
* 按本次任务约束，未实现批次 B/C 的完整键盘诊断面板、bracketed paste/focus 事件、标题关闭控件或未读事件跟踪。

---

## 25. 批次 B：跨平台按键适配与输入语义修复（2026-12-20）

本节对应《键盘/多平台按键/鼠标/遗漏需求复核》中的 **批次 B（B1–B5）**；与批次 A 合并后由 §24/§25 统一受理，未改版本号、Formula，未引入新依赖。基线为 master `3eabcd4`（634 个测试）；批次 B 单独为 654 个测试（+20），合并后数量见顶部与 §25.4。

### 25.1 改动文件

| 文件 | 改动摘要 |
| --- | --- |
| `src/platform.rs`（新增） | 平台/终端探测纯函数：`Platform`（`MacOs`/`Linux`/`Windows`，`super_key_label()` → `Cmd`/`Super`/`Win`、`is_release_supported()` Windows=false）、`TerminalKind`（Apple Terminal / iTerm2 / kitty / WezTerm / Ghostty / tmux / screen / generic / unknown）、`TerminalEnv`（读取 `TERM_PROGRAM`/`TERM`/`WTUI_SUPER_KEYS`/`WTUI_KEYBOARD_PROTOCOL`，tmux/screen 外层优先）与 `super_keyboard_confirmed_from()`。4 个单测。 |
| `src/lib.rs` | 导出 `platform` 模块。 |
| `src/keybind.rs` | 新增 `KeySpec::label_for(Platform)`、`KeyChord::display_for(Platform)`；`label()`/`display()` 委托当前平台，不再硬编码 `Cmd`；修饰键显示顺序统一为 Ctrl、Alt、Super 平台标签、Shift。新增三平台标签测试。 |
| `src/keys.rs` | `encode_key`：方向键、Home/End、Insert/Delete/PgUp/PgDn、F1–F12 标准 xterm 修饰序列（`CSI 1;{mod}{final}` / `CSI {n};{mod}~`，mod=1+Shift+Alt×2+Ctrl×4）；应用光标/应用键盘模式无修饰保持 SS3、带修饰改用 CSI；Shift+Tab → `ESC [Z`、Ctrl+Tab 保守 `\t`、Enter/Space 不发明序列；AltGr（`CONTROL|ALT` + 可打印字符）直接发送 UTF-8 字符，不转 C0/不加 ESC；SUPER 组合始终返回 `None`；新增 `ALTGR_NOTE`。 |
| `src/keymap.rs` | 平台注入解析函数（`resolve_binding_for`/`resolve_bindings_for`/`resolve_table_for`/`window_bindings_for`）；`WindowMod::label_for(Platform)`；终端诊断模型 `TerminalDiagnostics`/`build_terminal_diagnostics` 并在 `?`/`H` 生成只读诊断行与「终端与按键适配」章节（不回显原始环境值）；状态栏/提示栏/帮助/QuickHelp/覆盖键统一用 `app.platform`；`split_specs` 按 Mod 避让冲突（Alt/CtrlAlt：`Mod+v/b`；Super：`Mod+Shift+v/b`；CtrlShift：`Ctrl+Alt+Shift+v/b`；`Mod+Shift+space` 不变）；`find_window_conflicts`/`find_binding_conflicts` 检测保留剪贴板快捷键（`Ctrl+Shift+C/V`、`Super+C/V`，不含 Shift）与窗口 `Esc`；`validate_overrides` 跨上下文去重；`parse_keybindings` 忽略并报错冲突覆盖。 |
| `src/app.rs` | `App` 新增 `platform`、`terminal_env`、`super_keyboard_confirmed` 字段与 `terminal_diagnostics()`；启动时读取快照并按现有 `detect_super_keyboard_support`/`effective_window_mod` 计算生效 Mod；设置项修改 `window_mod_key` 使用存储的探测结果；新增启动/保存冲突与 AltGr/窗口层取舍测试。 |
| `src/ui.rs` | 状态栏模式/生效 Mod 使用 `label_for(app.platform)`，与提示栏/帮助一致。 |
| `src/clipboard.rs` | Linux 后端 cfg 精确为 `target_os = "linux"`、macOS 保持 `target_os = "macos"`；其他平台复制/粘贴返回明确的“当前平台暂不支持系统剪贴板（v0.6 仅支持 Linux 与 macOS）”错误；平台专用辅助函数/导入加 cfg，避免未验证平台误用 Linux 命令。 |
| `README.md` | 明确 Linux x86_64 + macOS arm64 支持范围与 Windows 不支持结论；新增 §4.7.1《终端与按键适配》（终端分类表、`window_mod_key`/`WTUI_*`、平台标签、分屏别名与冲突规则、AltGr 取舍、xterm 特殊键编码）；同步快速表、帮助/冲突说明、已知限制、测试计数与项目结构。 |
| `docs/WORKSPACE_REQUIREMENTS.md` | 顶部状态与 §3 增加批次 B 实现备注（§3.3）：Windows 不在 v0.6 发行范围、Linux/macOS 终端适配边界、`window_mod_key` 语义、分屏别名/冲突规则与 AltGr 取舍；未改动已确认需求正文。 |
| `docs/TEST_REPORT.md` | 顶部汇总更新并追加本节。 |

### 25.2 B1–B5 实现要点

* **B1 平台边界与最小清理**：
  * 不做完整 Windows 移植；README 与需求状态明确当前仅支持/发行 **Linux x86_64 + macOS arm64（Apple Silicon）**，**Windows 未支持、不在 v0.6 发行范围**（Unix 写锁/0600 权限、剪贴板后端、终端输入协议未移植）。
  * `src/platform.rs` 提供可编译的键名标签抽象（Windows → `Win`）与 `is_release_supported()`；Windows 仅标签，不启用未验证运行时。
  * `src/clipboard.rs` 对非 Linux/macOS 显式返回不支持错误，并收紧 cfg 边界；默认 Linux 构建/测试不变。
* **B2 终端能力探测与诊断 / 引导**：
  * 读取 `TERM_PROGRAM`、`TERM`、`WTUI_SUPER_KEYS`、`WTUI_KEYBOARD_PROTOCOL`；分类 Apple Terminal / iTerm2 / kitty / WezTerm / Ghostty / tmux / screen / generic / unknown，外层复用器 tmux/screen 优先级高于内层终端。
  * `auto` 依据现有 `detect_super_keyboard_support()`（`WTUI_SUPER_KEYS=1` 或 `WTUI_KEYBOARD_PROTOCOL=kitty|kitty-enhanced`）确认 Super，否则安全回退 Alt；不靠事件丢失猜测；`WTUI_SUPER_KEYS=0` 可显式否定。
  * 诊断只读显示在 `?` 速查与 `H` 完整手册的「终端与按键适配」章节：终端分类、平台、生效 Mod、`auto` 选择/回退原因、各终端建议、tmux `extended-keys` 通用提示、Ctrl+Alt/CtrlShift 取舍、`WTUI_*` 与 AltGr 说明；只输出分类与固定文案，不回显任何原始环境值或秘密。Settings 布局与键操作保持不变。
* **B3 `encode_key` 特殊键修饰透传与 AltGr**：
  * xterm 修饰公式 `1 + Shift(1) + Alt(2) + Ctrl(4)`；方向键/Home/End（应用模式无修饰保持 SS3，带修饰 CSI 1;mod）、Insert/Delete/PgUp/PgDn（`CSI n~` / `CSI n;mod~`）、F1–F4（SS3 / `CSI 1;mod P/Q/R/S`）、F5–F12（`15/17/18/19/20/21/23/24~` / `CSI n;mod~`）。
  * Shift+Tab=`ESC [Z`；Ctrl+Tab 保持 `\t`、不发明序列；Enter/Space 带修饰保持保守行为；Alt 对普通可打印字符保留 ESC 前缀，但特殊键不再双重加 ESC。
  * `CONTROL|ALT` + 可打印字符（alpha/digit/symbol/space、Shift 组合如 `{}`）按 AltGr 直接发送字符 UTF-8（`@`、`€`、`{}`、空格、字母等），不加 ESC、不转 C0；SUPER 优先返回 `None`（含 SUPER+CTRL+ALT）。
  * 明确记录架构取舍：无法仅凭 modifier 区分 AltGr 与真实 Ctrl+Alt；`window_mod_key="ctrl+alt"` 且 `window_mod_in_terminal=true` 时已注册窗口键（如 `Ctrl+Alt+h/j/k/l`）仍会拦截，建议欧洲键位选 Alt/Super；`window_mod_in_terminal=false` 直通时 AltGr 文本经 `encode_key` 正确发送。
* **B4 平台标签与命名统一**：
  * `Platform::super_key_label()`：macOS → `Cmd`，Linux → `Super`，Windows → `Win`；`KeySpec::label()` 不再硬编码 `Cmd`，`KeyChord::display()`/`WindowMod::label()` 按平台显示；修饰顺序为 `Ctrl+Alt+[Cmd|Super|Win]+Shift+Key`。
  * 状态栏（`ui.rs`）、键位提示栏（`key_bar_items`）、窗口绑定显示、帮助/QuickHelp、覆盖显示与冲突报错统一使用同一平台标签（注入 `App::platform` 测试 Mac/Linux/Windows 三平台一致，不混用 `Cmd` 与 `Super`）。
  * 对非字母键名（方向键/PgUp 等）保持既有显示；窗口默认字符键继续紧凑小写显示，空格显示为 `Space`。
* **B5 冲突校验与 split 别名条件**：
  * 保留剪贴板快捷键集合与剪贴板层实际优先级一致：`Ctrl+Shift+C/V`、平台 `Super+C/V`（无额外 Shift；`Super+Shift+V` 保留为 Super 分屏别名）。
  * `find_window_conflicts` 检测窗口解析键（覆盖与默认）是否撞保留剪贴板快捷键或绑定 `Esc`（终端模式 `Esc` 固定切回 Command）；`find_binding_conflicts` 检测命令模式覆盖撞保留剪贴板；`parse_keybindings` 在启动与 `save_config` 路径拒绝并忽略冲突覆盖，合法条目继续生效，状态栏/保存返回中文错误。
  * 分屏别名按 Mod 修正：Alt/CtrlAlt 仅 `Mod+v/b`；Super 仅 `Mod+Shift+v/b`（`Super+v` 让位粘贴，主键不再保留不可达项）；CtrlShift 改用无冲突 `Ctrl+Alt+Shift+v/b`（`Ctrl+Shift+v/b` 被保留粘贴抢占，明确不声称可用）；`Mod+Shift+space` 不受影响。`validate_overrides` 默认绑定校验为空，跨命令焦点/窗口 Mod 的保留快捷键冲突只报告一次。

### 25.3 新增/更新测试明细（+20，合计 654）

* **`src/platform.rs`（新增 4 个）**：
  * `platform_super_labels_are_stable`：Mac `Cmd` / Linux `Super` / Windows `Win`，Windows `is_release_supported()==false`。
  * `classifies_terminal_programs_and_terms`：TERM_PROGRAM 与 TERM 各分类、wrapper 标记与未知/generic。
  * `multiplexer_wrapper_wins_over_inner_terminal_program`：tmux/screen 外层优先于内层终端。
  * `super_key_markers_override_and_fall_back`：`WTUI_SUPER_KEYS=1/0` 覆盖、`WTUI_KEYBOARD_PROTOCOL=kitty/kitty-enhanced`、大小写与回退。
* **`src/keybind.rs`（+1）**：
  * `super_labels_follow_platform_and_never_mix`：`KeySpec`/`KeyChord` 三平台标签与修饰顺序（`Cmd+C`/`Super+C`/`Win+C`、`Cmd+Shift+V`/`Super+Shift+V`/`Win+Shift+V`、含 PgUp 键名保持）。
* **`src/app.rs`（+2）**：
  * `batch_b_reserved_and_esc_keybinding_conflicts_reported_on_startup_and_save`：配置含 `focus_left=esc`、`split_vertical=ctrl+shift+v`、`split_horizontal=super+v` 启动即 `StatusKind::Error` 并丢弃冲突覆盖、保留合法 `quit=z`；`save_config` 对 `help=ctrl+shift+c` / `toggle_sidebar=super+v` 返回含“保留的剪贴板”的错误并仍写出配置。
  * `batch_b_altgr_printable_text_and_ctrl_alt_window_layer_tradeoff`：Ctrl+Alt+`@` 不命中窗口 intent 且编码为 `@`；Ctrl+Alt+h 命中 `WindowFocusLeft`（已知取舍）而 `encode_key` 仍发送 `h`；Ctrl+Alt+Shift+`{` 直接发送 `{`。
* **`src/keys.rs`（+6，并更新/替换 4 个既有测试）**：
  * 新增 `altgr_printable_characters_are_sent_verbatim`、`arrows_use_xterm_modifier_sequences_in_both_cursor_modes`、`home_end_with_modifiers_use_csi_even_in_application_keypad_mode`、`navigation_keys_use_xterm_modifiers`、`function_keys_use_xterm_modifiers_and_keep_unmodified_sequences`、`tab_enter_space_modifiers_stay_conservative`、`xterm_modifier_encoding_formula_is_standard`；更新 `alt_prefixes_printable_characters_without_double_escaping_special_keys`、`super_combos_are_not_forwarded` 等（方向/Home/End/Insert/Delete/PgUp/PgDn/F1–F12 均覆盖 Ctrl、Alt、Shift、Ctrl+Alt；无修饰回归；SUPER+Ctrl+Alt 不转发）。
  * 移除旧 `control_and_alt_combine_as_esc_prefix`（被 AltGr 语义取代），净增 6。
* **`src/keymap.rs`（+5，并更新既有窗口别名/帮助期望）**：
  * `window_split_aliases_only_exist_for_conflict_modes_and_ctrlshift_has_safe_alias`：Alt/CtrlAlt/Super/CtrlShift 分屏键生成、Super 仅 Shift 别名（`Cmd+Shift+v`）、CtrlShift `Ctrl+Alt+Shift+v/b`、`Mod+Shift+space` 不变、默认 `validate_overrides` 为空。
  * `reserved_clipboard_and_esc_window_overrides_are_rejected`：窗口覆盖 `ctrl+shift+c/v`、`super+c/v` 报保留剪贴板冲突；窗口 `esc` 报终端模式冲突；`parse_keybindings` 忽略并给中文错误。
  * `command_mode_overrides_cannot_shadow_reserved_clipboard_shortcuts`：命令模式覆盖到保留键被拒、跨焦点去重一次、合法 `quit` 保留。
  * `terminal_diagnostics_cover_auto_reasons_advice_and_never_echo_env`：iTerm2 auto 回退/kitty 确认 Super/tmux extended-keys/CtrlAlt/CtrlShift 建议、`plain_text()` 稳定且不回显含哨兵的环境值。
  * `platform_labels_stay_consistent_across_keybar_help_and_quickhelp`：Mac/Linux/Windows 注入下 `Mod:`、`窗口 Mod（…）`、`生效 Mod：…`、`Super 键标签：…` 一致，覆盖键 `Cmd+H` 不混用 `Super+H`。
  * 更新 `window_bindings_cover_required_keys_and_override_with_full_modifiers`（Alt 不再有 Shift 分屏别名、Super 无 `Super+v`）；窗口帮助 `Mod+Shift+Space` 显示修正。
* **`tests/ui_tests.rs`（+2，并更新 1 个既有测试）**：
  * `help_and_quick_help_show_terminal_diagnostics_without_echoing_env`：注入 iTerm2/哨兵环境，`?` 与 `H` 均包含终端分类、平台、生效 Mod、auto 原因、Option as Meta 建议、`WTUI_*` 与 AltGr 说明，且不回显哨兵。
  * `status_bar_key_bar_and_help_use_consistent_platform_super_labels`：Mac/Linux/Windows 注入下渲染状态栏、提示栏与帮助，标签一致且不混用。
  * 更新 `help_modal_renders_shortcut_list`：不再断言 Linux 易误判的硬编码 `Cmd+C`，改断言平台中性复制/粘贴与 `Ctrl+Shift+C/V` 文案并保持帮助内容不截断。

### 25.4 验证结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **654 passed / 0 failed**（443 lib + 23 bin + 8 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 68 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制 PTY 冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ 全部通过（临时 sshd；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4） |

> 说明：本机沙箱默认禁止 `TcpListener::bind` / 启动临时 sshd（EPERM）；`cargo test` 与 PTY 冒烟的 SSH 集成用例在允许本地 loopback/临时 sshd 的受控环境下运行，未修改系统 sshd 配置，临时目录/进程全部清理。所有单元测试（含无网络的 443 个 lib 测试）与 UI 测试在同等代码下通过。

### 25.5 已知遗留 / 风险

* **Windows 未支持**：仅保留可编译的 `Win` 标签抽象与文档边界，没有 Windows 运行时/构建验收；真实 Windows 剪贴板、文件锁/权限、信号与终端输入协议未验证。
* **真实终端与 macOS 真机矩阵**：本机为 Linux，无法在真实 Terminal.app / iTerm2 / kitty / WezTerm / Ghostty / tmux / screen 上验证 Super/修饰键可达性；终端探测分类与建议为纯函数/注入测试，真实矩阵仍按 `docs/MACOS_TEST_CHECKLIST.md` §11 手工确认。
* **AltGr 与 Ctrl+Alt 窗口 Mod 的不可避免冲突**：`encode_key` 无法区分 AltGr 与真实 Ctrl+Alt；`window_mod_key="ctrl+alt"` 且 `window_mod_in_terminal=true` 时已注册窗口键（`Ctrl+Alt+h/j/k/l` 等）会拦截对应 AltGr 字符；文档/帮助已建议欧洲键位优先选 Alt/Super。
* **`auto` 与增强协议的关系（合并后）**：`WTUI_*` 仍只影响探测/显式覆盖；批次 A 会在支持的终端环境标记或显式 `WTUI_KEYBOARD_PROTOCOL` 下尝试 push 增强键盘协议，实际启用成功才允许 `auto` 选 Super；不支持/探测或 push 失败时静默回退 Alt。真实终端能力仍需手工确认。
* **Cmd+Shift+C/V 保留范围**：当前剪贴板层只保留 `Ctrl+Shift+C/V` 与无 Shift 的 `Super+C/V`；`Super+Shift+V/B` 是 Super 分屏别名，故不纳入剪贴板保留键。若后续批次 A/C 把 `Cmd+Shift+C/V` 加入剪贴板层，需同步更新 `reserved_clipboard_action`、分屏别名与测试。
* **Esc 窗口覆盖保守拒绝**：当前实现拒绝任何绑定到 `Esc` 的窗口覆盖（含带修饰），因为终端模式对 `KeyCode::Esc` 无论修饰都会退出；未提供更细粒度的“仅拒裸 Esc”例外，避免产生不可用绑定。
* 本节记录批次 B 原始验收；合并批次 A 后统一状态见 §24 与 README。未改版本号、Formula；未做批次 C 内容。

---

## 26. 批次 A+B 合并验收（2026-12-20）

分支 `milktjj/wtui-req-audit-integration` 合并 `milktjj/wtui-req-audit-a`（39a94f3）与 `milktjj/wtui-req-audit-b`（e21d0b7）后，冲突仅在 `src/app.rs`、`src/keymap.rs`、`README.md`、`docs/TEST_REPORT.md`、`docs/WORKSPACE_REQUIREMENTS.md` 的文档与协议状态/诊断接口衔接处；已按“协议实际启用状态 + 环境显式覆盖统一为 `super_keyboard_confirmed` 供诊断与 auto 共用、保留 `keyboard_protocol_summary` 与 `TerminalDiagnostics` 双输出、平台标签统一 `label_for(app.platform)`”合并，并补充 `keyboard_protocol_summary` 的平台感知标签。

### 26.1 验证结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **671 passed / 0 failed**（456 lib + 27 bin + 8 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 68 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制 PTY 冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ 全部通过（PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过） |

### 26.2 合并后已知差异

* 增强键盘协议探测/push 由批次 A 负责（仅 kitty/WezTerm/Ghostty/foot 环境标记或显式 `WTUI_KEYBOARD_PROTOCOL`）；`auto` 判定优先级为 `WTUI_SUPER_KEYS=1/0` > `WTUI_KEYBOARD_PROTOCOL` 显式标记 > 本次实际启用成功，否则回退 Alt。批次 B 的终端诊断/建议保留并在 `?`/`H` 展示；`WTUI_*` 只影响探测/显式覆盖，不代替协议启用。
* 批次 C（弹窗鼠标/选区增强/zoom 与容器焦点可见性/帮助文档）在后续分支 `milktjj/wtui-req-audit-c` 实施并验收，见 §27。


---

## 27. 批次 C：弹窗鼠标、选区增强、最大化/容器焦点与帮助文档（2026-12-20）

实现分支 `milktjj/wtui-req-audit-c`，基线为批次 A+B 合并提交 `b626e63`（671 passed）。本批次不新增联网依赖，不修改版本号/Formula，不改系统 `sshd` 或真实 `~/.config/windterm-tui`，不向 master 合并；库单元测试净增 **22**（456 → 478），全量测试 671 → **693**。

### 27.1 改动文件

| 文件 | 改动摘要 |
| --- | --- |
| `src/app.rs` | C1：`modal_click_outside_closes` 配置接线、弹窗右键严格复用 Esc、框外左键/受保护表单策略、`TextInput`/`MasterPassword` 光标编辑与点击定位、字段样式设置行二次点击、`apply_modal_wheel` 全覆盖、`HostKeyConfirm.selected`；C2：拖选边缘自动滚动、Esc 取消拖选/分割拖动、2 秒 Up 丢失与 `FocusLost` 兜底、中键 `Action::PastePrimary`、已连接会话同格双击选词；C4：ZOOM 状态/方向键退出/失效清理、容器焦点 STATUS 路径；C5：帮助搜索循环/计数/无匹配、QuickHelp 截断提示与 22 个新测试。 |
| `src/clipboard.rs` | `ClipboardBackend::paste_primary()` 默认回退 `paste()`；Linux 实现按 `wl-paste --primary` → `xclip -selection primary -o` → `xsel --primary --output`，空/失败回退普通剪贴板；macOS/其他平台委托 `paste()`（macOS `pbpaste`、Windows 不支持）；`MemoryClipboard` 支持主选区测试。 |
| `src/config.rs` | `GeneralConfig.modal_click_outside_closes: bool`，默认 `false`，`#[serde(default, skip_serializing_if = "is_false")]`。 |
| `src/keymap.rs` | `MANUAL_LINES` 同步鼠标条目；完整手册新增「鼠标操作」「帮助与冲突诊断」「按键冲突诊断」；QuickHelp 增加鼠标要点与任一绑定表截断提示；新增内部 caps 注入器供截断测试；章节顺序保持既有帮助首屏测试不回归。 |
| `src/main.rs` | 主事件循环每 tick 调用 `app.poll_drag_autoscroll(now)`；`TextInputModal` 构造补 `cursor`；新增 `Action::PastePrimary` 走同一 bracketed paste/发送/状态栏流程。 |
| `src/term.rs` | `TerminalState::word_selection_at` / `select_word_at`：单行连续 Unicode 字母数字/中文与 `_ . / : - ~ @` 选词、空白与其它标点分隔；宽字符按显示列命中；非词点击清除旧选区。 |
| `src/ui.rs` | `render_input_with_cursor` 掩码 `▏` 光标渲染；TextInput/MasterPassword 文本行命中区；Escape 后状态栏 ` ZOOM `（计入 `fixed_used`）、单 Pane 右上角 ` ZOOM ` 徽标、多 Pane `[ZOOM]` 标题；容器焦点状态栏 `终端(容器)`、Split 粗线/focus 色、Tabbed/Stacked 标题 focus 色/下划线。 |
| `tests/mouse_menu.rs` | 既有 `TextInputModal` 字面量补 `cursor: 0`，不新增/删除集成测试。 |
| `README.md` | 新增《鼠标操作》表格；同步弹窗右键/点外配置/光标、终端拖选/选词/中键、ZOOM/容器焦点、帮助搜索循环/截断/冲突诊断、远端鼠标不支持及配置示例/已知限制/测试总数。 |
| `docs/WORKSPACE_REQUIREMENTS.md` | §2.3 澄清 `Mod+f` ZOOM/方向键与 `Mod+a` Pane ↔ active 叶子往返；§5 补全弹窗/选区/滚轮/中键/失焦兜底/远端鼠标不支持；§7.1 增加点外关闭配置；§8 增加《鼠标操作》、搜索循环/计数/无匹配、QuickHelp 截断与冲突诊断。 |
| `docs/MACOS_TEST_CHECKLIST.md` | §4 增加弹窗右键、点外开关、中键 `pbpaste`、双击选词、边缘自动滚动/Esc/FocusLost、分割取消、弹窗滚轮、帮助搜索循环手工项；§11.2/§11.3 增加 ZOOM/方向键退出、容器焦点与帮助诊断/光标/设置点击项。 |
| `docs/ROADMAP.md` | 顶部增加 A/B/C 批次状态与验收数；新增批次 C 小节（C1–C5 落点与 693 测试结论）。 |
| `docs/TEST_REPORT.md` | 顶部总数同步为 693；新增本节 §27，记录 C1–C5 实现、22 个测试名、逐目标计数、质量门槛与已知限制。 |

### 27.2 C1–C5 实现要点与测试名

#### C1 弹窗鼠标完善（8 个新增 lib 测试）

* **右键关闭/取消**：模态打开时仅在 `ModalLayout.rect` 内处理右键，复用 `handle_modal_key(Esc)` 语义，绝不执行确认/删除/写库。`Confirm` 取消；`UpdateVaultPassword` 取消时复用 Cancel 分支触发 `RetrySessionNow` 且不写凭据库；`MasterPassword` 右键/Esc 均忽略并保留内容；编辑态表单先结束编辑并保留已填内容。框外右键不穿透也不触发动作。
* **点外策略**：`GeneralConfig.modal_click_outside_closes` 默认 `false`，设置面板“行为→点击弹窗外关闭”可即时切换并原子写回。`true` 时左键点击模态框外且未命中按钮/行按 Esc 语义取消非破坏性弹窗；`Confirm` 点外仅取消；`MasterPassword`/`Locked`/`PlaintextVerify`/`HostKeyConfirm`/改主密码/导出导入/代理认证/各文本编辑器/分组编辑器/秘密 `TextInput` 等受保护表单忽略点外；模态内空白或默认 `false` 不关闭也不穿透。
* **输入光标**：`TextInputModal` 与 `MasterPasswordModal` 增 `cursor`（按 Unicode 字符计）；`Left/Right/Home/End` 移动、`Backspace` 删除光标前字符、`Char` 插入光标处；鼠标点击输入行按显示宽度映射光标（掩码每位 1 列 `*`），点击其它行不改内容/不确认；`render_input_with_cursor` 渲染可见 `▏`，掩码绝不渲染明文；MasterPassword 二阶段确认流程保持。
* **Settings 行点击**：未选中行首次点击只选中；再次点击已选中行复用 `activate_setting_item`（Bool 切换、Choice 循环、Text/Integer 进入编辑）；编辑中点击另一行先提交当前输入成功后再选中目标行，失败保留编辑与错误；分类行仍只切换分类。
* **模态滚轮**：覆盖 HostPicker、Credentials、LoginCredentialChooser、AuthRecovery、HostEditor、CredentialManager、CredentialEditor、CredentialChooser、CredentialEditChooser、CredentialPair、GroupManager、GroupNameEditor、GroupChooser、GroupAssign、ColorPicker、Settings（编辑中不动）、JumpChooser、ProxyAuth、PortForward、PortForwardEditor、ForwardHostChooser、LocalBrowser、UrlChooser、Snippets、SnippetEditor、HostKeyConfirm（0/1）、ChangeMasterPassword、ExportConfig、ImportConfig、Help/QuickHelp；边界钳制、不改字段内容，无列表弹窗吞掉滚轮不穿透终端。
* 测试：`input_cursor_editing_handles_utf8_masking_and_master_password_two_stage`、`modal_wheel_coverage_matrix_moves_lists_fields_and_help_without_terminal_scroll`、`modal_mouse_right_click_uses_esc_for_lists_forms_and_never_confirms`、`modal_outside_click_default_blocks_enabled_closes_and_protected_forms_stay`、`modal_text_input_mouse_click_maps_cursor_widths_and_masks_secrets`、`settings_row_clicks_select_toggle_cycle_commit_edit_and_switch_category`、`modal_mouse_buttons_and_rows_coverage_table`、`modal_click_outside_config_defaults_false_and_roundtrips`。

#### C2 终端选区增强（9 个新增 lib 测试）

* **拖选边缘自动滚动**：聚焦终端内容区上下边缘外每约 60ms tick 滚动 `DRAG_AUTOSCROLL_LINES = 2` 行并重算选区终点到边缘行；拖回区域停止；左右越界忽略/钳制；松开返回或失焦后停止。
* **Esc 取消**：`handle_key` 在模态/菜单处理之后、剪贴板/窗口 Mod 之前优先检测 `split_drag`/`mouse_anchor`；分割拖动结束并恢复 `original_ratio`（状态“已取消调整大小”），拖选 `clear_selection`（状态“已取消拖选”），消费按键，不退终端模式、不发远端。
* **Up 丢失兜底**：`MOUSE_DRAG_FALLBACK_TIMEOUT = 2s`，`poll_drag_autoscroll` 检测无新拖动事件超时，`finish_interrupted_drag(false)` 收尾；`Event::FocusLost` 立即同路径收尾。统一策略：拖选保留选区文本（调用 `end_selection`），分割拖动恢复拖动前比例。
* **中键粘贴**：`handle_mouse_at` 的 `Down(Middle)` 只在终端区域（模态/菜单已拦截，不穿透）聚焦终端并发出 `Action::PastePrimary`；`App::paste_from_primary` 读取 primary 并用 `encode_paste_for_mode` 包装，主循环复用发送与状态栏流程；空剪贴板/无活动会话给出错误状态。
* **双击选词**：`TerminalState::word_selection_at`/`select_word_at` 选择单行连续 Unicode 字母数字（含中文）与 `_ . / : - ~ @`；空白/其它标点分隔；宽字符列映射正确；行尾空白不选；非词点击清空旧选区。终端同格双击间隔 ≤ `double_click_window` 时，占位页仍优先触发连接；已连接会话（`SessionState::Connected`）选词且不产生连接动作；不实现三击选行。
* 测试：`clipboard::tests::primary_paste_defaults_to_regular_clipboard`、`clipboard::tests::linux_primary_command_order_prefers_wl_then_x11`、`term::tests::word_selection_handles_ascii_paths_cjk_whitespace_and_line_end`、`term::tests::word_selection_includes_path_url_symbols_and_underscore`、`app::tests::esc_cancels_drag_selection_and_split_drag_without_remote_actions`、`app::tests::drag_edge_autoscroll_extends_selection_and_stops_inside`、`app::tests::lost_up_timeout_and_focus_lost_finish_selection_and_split_drags`、`app::tests::middle_click_emits_primary_paste_and_respects_modal_menu_boundaries`、`app::tests::connected_terminal_double_click_selects_word_without_connect_action`。

#### C3 远端鼠标转发（文档确认，无新增测试）

* 检索确认当前代码不存在 `\x1b[?1000h`/`?1002h`/`?1003h`/`?1006h` 等远端鼠标协议转发逻辑；本批次不实现远端鼠标协议，不改 PTY 输入路径。
* README §9、需求 §5 已明确 v0.6 鼠标始终用于本地选择/滚动/界面操作，`Shift` 临时本地区域仅列为未来可选；保留 C2 本地选区增强。

#### C4 最大化与容器焦点可见性（2 个新增 lib 测试）

* **ZOOM 标记**：`app.visible_zoom_pane()` 校验当前活跃工作区可见叶子；状态栏在模式字段后追加黄底粗体 ` ZOOM ` 并计入 `fixed_used`，窄屏仍优先保证状态文本/提示不重叠；单 Pane 右上角绘制 ` ZOOM ` 徽标（宽 ≥ 6），多 Pane 被最大化标题加 `[ZOOM]`。`Mod+f` 仍切换，最大化时 `WindowFocusLeft/Right/Up/Down` 只退出 ZOOM、保留当前焦点并提示“已退出最大化”；其他窗口键保持原语义且不清空已有错误状态；切换工作区、关闭 Pane 或目标失效时 `zoomed_pane` 自动清理。
* **容器焦点高亮**：`Layout.visible_containers`/`stack_title_containers` 记录可见容器；当 `Workspace.focus = FocusTarget::Container(cid)` 且可见时，状态栏焦点显示 `终端(容器)`；Split 所属分割线改 `┃`/`━` + 主题 focus 色 + 粗体；Tabbed/Stacked 标题条 active 项 focus 底/粗体、非 active 项 focus 色/下划线；返回 active 叶子或 `focus_pane` 后清除高亮/状态标记。
* **Mod+a 语义**：保持现有 `focus_parent` 行为并文档化：Pane → 父容器 → 同父容器 active 叶子往返；不实现逐级祖先循环；方向键/点击仍进入其它子窗格。
* 测试：`app::tests::zoom_badge_status_direction_exit_and_stale_target_cleanup`、`app::tests::container_focus_highlights_split_and_stacked_title_and_clears_on_leaf`。

#### C5 帮助与文档（3 个新增 lib 测试）

* **完整手册与 QuickHelp**：`MOUSE_HELP_LINES` 覆盖菜单条、主机/SFTP 右键、终端拖选/双击/中键/自动滚动/Esc、弹窗左键/右键/点外策略/滚轮、ZOOM/容器焦点、远端鼠标不支持；QuickHelp 增加鼠标要点；三张绑定表任一截断时末尾提示「（仅显示常用项，完整见 H 或 F1）」，未截断不提示；`MANUAL_LINES` 鼠标条目同步。
* **帮助搜索**：`help_cycle_match` 以 `help_lines` 当前行生成命中表；Enter/`n` 顺序循环（末尾回绕首个）、`N` 反向；状态栏 `匹配 k/n`；无匹配提示 `帮助中未找到 “…”` 且不移动滚动；结果定位钳制 `help_max_scroll`。
* **冲突诊断**：完整手册「按键冲突诊断」调用统一 `validate_overrides`（汇总命令绑定/窗口绑定冲突）；无冲突输出「未检测到按键冲突」，冲突输出对应摘要且不含秘密。
* 测试：`app::tests::help_search_cycles_wraps_no_match_keeps_scroll_and_clamps`、`keymap::tests::help_has_mouse_section_search_notes_and_conflict_diagnostics`、`keymap::tests::quick_help_mouse_points_and_truncation_notice_cover_all_tables`。

### 27.3 验证结果

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 全部测试 | `cargo test` | ✅ **693 passed / 0 failed**（478 lib + 27 bin + 8 cli_integration + 6 forward_integration + 8 forward_ui + 3 jump_integration + 4 keepalive_integration + 40 mouse_menu + 6 password_prompt + 6 proxy_integration + 2 r7_integration + 2 sftp_integration + 15 sftp_ui + 7 sftp_workflow + 8 ssh_integration + 5 transfer_integration + 68 ui_tests + 0 doc） |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | ✅ 通过（0 warning） |
| 格式检查 | `cargo fmt --check` | ✅ 通过 |
| 发布构建 | `cargo build --release` | ✅ 通过（`target/release/wtui`） |
| 真实二进制 PTY 冒烟 | `python3 scripts/pty_smoke.py --binary target/release/wtui` | ✅ PASS（临时 sshd；PASS-0a/0b/1/1b/1c/2/2d/2b/2c/3/3c/3d/3b/4 全部通过） |

> SSH/PTY 集成用例需临时 `sshd` 与 `127.0.0.1` 高位端口，在允许 loopback/临时 sshd 的受控环境运行；测试使用临时 HOME/XDG_CONFIG_HOME/配置目录，不改真实用户配置或系统 sshd 配置，结束后清理进程与临时目录。

### 27.4 已知限制 / 风险

* **右键语义严格等于 Esc**：只在 `ModalLayout.rect` 内生效；`MasterPassword`/`Locked`/`PlaintextVerify` 等 Esc 被忽略或返回的弹窗按其 Esc 分支执行，不会确认；框外右键始终不穿透也不关闭。`UpdateVaultPassword` 取消仍走“不更新凭据库并重连”原路径。
* **点外关闭默认值**：`modal_click_outside_closes` 默认 `false`；`Confirm` 在开启后点外只取消、绝不确认；必须保留的秘密/密钥及编辑表单忽略点外（含 `GroupNameEditor` 的额外保护），因此这些弹窗只能通过显式 Esc/Cancel 或完成输入退出。
* **输入能力边界**：`TextInput`/`MasterPassword` 有字符光标与点击定位，其他主机/凭据/代理表单仍只支持键盘逐字符输入、不提供系统输入法控件；光标 `▏` 与掩码 `*` 均为 1 显示列，极窄弹窗可能截断。
* **Linux primary selection 平台差异**：Linux 按 `wl-paste --primary` → `xclip` → `xsel` 尝试，未预判 `WAYLAND_DISPLAY`，命令缺失/无显示/主选区为空时逐个失败并回退普通剪贴板；无 X11/Wayland 且无剪贴板命令时仍明确报错。macOS 无 primary selection，回退 `pbpaste`；Windows 未支持，返回既有不支持错误。
* **选词与选区边界**：双击仅选单行，词字符为 Unicode 字母数字/中文 + `_ . / : - ~ @`，其它标点/空白分隔；不实现三击选行；只有 `Connected` 会话同格双击选词，占位页双击保持连接优先。自动滚动只在上下边缘生效（2 行/tick），左右越界不滚动。
* **拖拽兜底策略**：Esc/超时/`FocusLost` 的分割拖动统一**恢复拖动前比例**（不保留中间比例）；拖选在超时/失焦时结束并保留选区文本，Esc 则清空选区。不支持 `FocusLost` 的终端依赖 2 秒超时兜底。
* **远端鼠标转发**：v0.6 不支持；未向 PTY 添加 `?1000h`/`?1002h`/`?1003h`/`?1006h` 序列，也未验证真实远端鼠标程序。`Shift` 临时本地区域切换未实现。
* **最大化/容器焦点**：最大化下方向键只退出缩放不移动焦点；`Mod+a` 仍为 Pane ↔ active 叶子往返，不支持逐级祖先循环；最大化时仅渲染单个 Pane（容器焦点高亮在不可见容器上不显示）。
* **滚轮弹窗边界**：`OverwriteConfirm` 无选中项模型、`Locked` 无字段，滚轮按设计吞掉不处理；`Settings` 编辑中不移动选中项；`Help/QuickHelp` 按行滚动而非高亮。
* **真实终端真机**：macOS Terminal.app/iTerm2 的右键、中键 `pbpaste`、`FocusLost`、拖选自动滚动与 ZOOM/容器焦点仍按 `docs/MACOS_TEST_CHECKLIST.md` 手工确认；Linux 自动测试不等价真实外层终端事件可达性。

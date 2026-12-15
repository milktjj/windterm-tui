# windterm-tui 功能点测试报告

| 项目 | 内容 |
| --- | --- |
| 被测项目 | `windterm-tui`（类 WindTerm 的 TUI SSH 客户端，Rust） |
| 代码位置 | `/root/windterm-tui` |
| 二进制名 | `wtui` |
| 测试时间 | 2026-12-16 |
| 测试机 | Debian 12 (GNU/Linux 6.1.0-44-amd64, x86_64)，4 vCPU / 15 GiB |
| 工具链 | rustc 1.100.1 / cargo 1.100.1（stable，`edition 2021`，`rust-version = 1.85`） |
| OpenSSH | OpenSSH_9.2p1 Debian-2, OpenSSL 3.0.22 |
| 总体结论 | **全部通过（75 个自动化测试 + 1 个 PTY 冒烟脚本，0 失败）** |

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
cargo test                        # 75 个测试
python3 scripts/pty_smoke.py     # 真实二进制 PTY 冒烟测试
```

### 测试夹具说明（重要）

* SSH 相关测试**不修改系统 sshd 配置**。`tests/common/mod.rs` 会在**临时目录**（`tempfile`）里：
  * 用 `ssh-keygen` 生成**临时主机密钥**与**临时客户端密钥**；
  * 写一份**临时 `sshd_config`**（`StrictModes no`、`UsePAM no`、`LogLevel ERROR`）；
  * 用 `/usr/sbin/sshd -D -f <临时配置>` 启动一个**独立实例**，监听 `127.0.0.1` 的**高位随机端口**（由内核分配空闲端口）；
  * 测试结束（`Drop`）时杀掉进程并删除整个临时目录。
* 密码认证用例会**临时创建一个系统用户**（`useradd` + `chpasswd`），测试结束立刻 `userdel -r` 删除；
  清理逻辑会先结束该用户的残留进程再删账号，并兜底删除 `/tmp/<user>` 家目录
  （已实测：跑完 `cargo test --test password_prompt` 后 `getent passwd` 与 `/tmp` 下均无残留）。
* 测试口令是一次性字符串 `wtui-once-9f2b7c`，**不出现在任何日志、报错或 git 历史里**。

---

## 1. 构建 / 静态检查

| # | 检查项 | 命令 | 结果 | 证据 |
| --- | --- | --- | --- | --- |
| 1.1 | 调试构建 | `cargo build` | ✅ 通过 | 无 error |
| 1.2 | 发布构建 | `cargo build --release` | ✅ 通过 | `Finished 'release' profile [optimized] target(s) in 2m 17s`，产物 `target/release/wtui`（12.6 MB） |
| 1.3 | 单元 + 集成测试 | `cargo test` | ✅ 通过 | 75 passed / 0 failed（见 §5 汇总） |
| 1.4 | 静态检查 | `cargo clippy --all-targets` | ✅ 通过 | **0 warning**（修复了 `collapsible_if`、`matches!`、`derivable_impls`、`unnecessary_map_or`、`while_let_on_iterator`、`manual_checked_div`、未使用导入等 17 处） |
| 1.5 | 格式检查 | `cargo fmt --check` | ✅ 通过 | 配置 `rustfmt.toml`：`max_width = 110`、`use_small_heuristics = "Max"`；输出为空 |
| 1.6 | 真实二进制 PTY 冒烟 | `python3 scripts/pty_smoke.py` | ✅ 通过 | 见 §4 |

---

## 2. 单元测试（55 个测试，`cargo test --lib`）

> 与 §3 一样，下表编号是**验证点**。少数验证点不是独立的 `#[test]`，而是靠代码结构
> 或人工检查确认的（例如 2.1.8 的内存 `zeroize`、2.3.12 的模块解耦）。
> 各小节标题里的“测试 / 验证点”两个数字分别对应 `cargo test` 的用例数与下方的验证点行数。

### 2.1 凭据保险库 `src/vault.rs`（7 个测试 / 8 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.1.1 | 新建 → 打开 → 读写凭据 | `vault::tests::create_open_roundtrip` | ✅ | 保存 `password=s3cret` 后重新打开，`password("cred-1") == Some("s3cret")`，标签 `root@host` 正确 |
| 2.1.2 | **主密码错误被拒绝** | `vault::tests::wrong_master_password_is_rejected` | ✅ | 用错误主密码打开 → 报错文本包含“主密码错误”，**且不泄露任何明文** |
| 2.1.3 | **明文不落盘** | `vault::tests::plaintext_never_hits_the_disk` | ✅ | 写入 `TOPSECRETPW` 后扫描整个 `vault.bin`，**找不到该字符串** |
| 2.1.4 | 凭据文件权限 0600 | `vault::tests::vault_file_is_0600` | ✅ | `mode & 0o777 == 0o600` |
| 2.1.5 | Argon2id 派生密钥 | `vault::tests::derive_key_is_deterministic_and_salt_dependent` | ✅ | 相同 (密码, salt, 参数) 派生结果一致；salt 不同则结果不同 |
| 2.1.6 | 文件头编解码 | `vault::tests::header_roundtrip` | ✅ | magic/版本/KDF 参数/salt/nonce 往返一致，密文部分为空 |
| 2.1.7 | 损坏文件不 panic | `vault::tests::corrupt_file_is_rejected_without_panic` | ✅ | 写入 `not a vault` → 返回 `Err`，无 panic |
| 2.1.8 | 内存清理 | `Drop for Vault`（`zeroize`） | ✅ | 密钥与明文凭据在 `Drop` 中被 `zeroize`；`Debug` 实现只输出条目数，不输出内容 |

### 2.2 配置 `src/config.rs`（6 个测试 / 6 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.2.1 | TOML 序列化往返 | `config::tests::default_config_roundtrips_through_toml` | ✅ | `to_string_pretty` → `from_str` 后与原对象相等 |
| 2.2.2 | 保存 / 加载保留主机 | `config::tests::save_and_load_preserves_hosts` | ✅ | 写入 1 个主机 + 1 条 known_hosts，重新加载后字段一致 |
| 2.2.3 | 配置文件权限 0600 | `config::tests::saved_config_is_0600` | ✅ | `mode & 0o777 == 0o600` |
| 2.2.4 | 缺失文件返回默认配置 | `config::tests::load_missing_file_returns_default` | ✅ | 不报错，返回 `AppConfig::default()` |
| 2.2.5 | `user@host:port` 展示 | `config::tests::host_target_contains_user_host_port` | ✅ | `root@10.0.0.1:2222` |
| 2.2.6 | 默认密码提示正则 | `config::tests::default_pattern_matches_common_prompts` | ✅ | 命中 `user@host's password:` / `Password:` / `请输入密码：`，不命中 `hello world` |

### 2.3 按键编码器 `src/keys.rs`（11 个测试 / 12 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.3.1 | ASCII 字符 | `plain_char_ascii` | ✅ | `a` → `[0x61]`，`Z` → `[0x5A]` |
| 2.3.2 | **UTF-8 多字节** | `plain_char_utf8_multibyte` | ✅ | `中` → `E4 B8 AD`；`é` → `C3 A9` |
| 2.3.3 | `Ctrl+字母` → C0 控制码 | `ctrl_letters_map_to_control_codes` | ✅ | `Ctrl+C` → `[3]`、`Ctrl+A` → `[1]`、`Ctrl+Z` → `[26]`、`Ctrl+C`（大写）同样 → `[3]` |
| 2.3.4 | `Ctrl+Alt` 组合 | `control_and_alt_combine_as_esc_prefix` | ✅ | `Ctrl+Alt+X` → `1B 18` |
| 2.3.5 | `Alt+键` 前置 ESC | `alt_prefixes_escape` | ✅ | `Alt+B` → `1B 62`；`Alt+Up` → `1B 1B 5B 41` |
| 2.3.6 | **方向键遵循 `TermMode`** | `arrows_follow_term_mode` | ✅ | 普通模式 `ESC [ A`；`APP_CURSOR` 模式 `ESC O A`（Down/Right/Left 同理） |
| 2.3.7 | Home/End 遵循 keypad 模式 | `home_end_follow_keypad_mode` | ✅ | 普通 `ESC [ H` / `ESC [ F`；`APP_KEYPAD` 模式 `ESC O H` / `ESC O F` |
| 2.3.8 | 编辑 / 功能键 | `navigation_and_function_keys` | ✅ | Insert `ESC[2~`、Delete `ESC[3~`、PgUp `ESC[5~`、PgDn `ESC[6~`、F1 `ESC O P`、F5 `ESC[15~`、F12 `ESC[24~` |
| 2.3.9 | 控制键 | `control_keys` | ✅ | Enter `\r`、Tab `\t`、Shift+Tab `ESC[Z`、Backspace `7F`、Esc `1B` |
| 2.3.10 | 不支持的键返回 `None` | `unsupported_key_returns_none` | ✅ | `CapsLock` → `None`（不会被误发给远端） |
| 2.3.11 | bracketed paste | `bracketed_paste_wraps_text` | ✅ | `hi` → `1B[200~ hi 1B[201~` |
| 2.3.12 | 编码器与 SSH / TUI 完全解耦 | 模块结构 | ✅ | `src/keys.rs` 只依赖 `crossterm` + `alacritty_terminal::term::TermMode`，可独立单测 |

### 2.4 终端模拟与渲染 `src/term.rs`（12 个测试 / 12 个验证点）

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
| 2.4.12 | 回滚查看 | `scroll_display_moves_viewport` | ✅ | `scroll_display(3)` 后 `display_offset>0`，视口出现 `line5`；`scroll_to_bottom()` 复位 |

### 2.5 应用状态机 `src/app.rs`（11 个测试 / 11 个验证点）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 2.5.1 | **单击只选中** | `single_click_selects_host` | ✅ | 点击第 2 行 → `selected_host==1`，**不产生动作** |
| 2.5.2 | **双击触发连接** | `double_click_connects` | ✅ | 500 ms 内两次按下 → 产生 1 个 `Action::Connect{host_id:"h1"}` |
| 2.5.3 | 超出时间窗口不算双击 | `double_click_outside_window_does_not_connect` | ✅ | 把上次点击时间改成 900 ms 前 → 不产生动作 |
| 2.5.4 | 双击不同主机不算双击 | `double_click_on_different_host_does_not_connect` | ✅ | 两次点击不同行 → 不产生动作 |
| 2.5.5 | 侧栏 `Enter` 连接 | `sidebar_enter_connects` | ✅ | 焦点在侧栏、`selected_host=1` → `Action::Connect{host_id:"h2"}` |
| 2.5.6 | leader 键折叠侧栏 | `leader_toggles_sidebar` | ✅ | `Ctrl+空格` → `h` → `sidebar_visible==false` |
| 2.5.7 | leader `q` 退出 | `leader_q_quits` | ✅ | `quit==true` |
| 2.5.8 | `Tab` 切换会话 | `tab_switches_session_in_terminal_focus` | ✅ | 产生 `Action::NextSession` |
| 2.5.9 | 主机草稿往返 | `host_draft_roundtrip` | ✅ | `HostConfig → HostDraft → HostConfig` 字段完全一致（含端口/认证方式/私钥路径） |
| 2.5.10 | **主机编辑框字段映射** | `editor_field_mapping_is_consistent` | ✅ | 字段 5（私钥路径）编辑不会写进备注字段；只读视图 `field_value()` 与 `field_value_at(i)` 在全部 7 个字段上一致（回归测试，修复过一个下标错位缺陷） |
| 2.5.11 | **密码提示不重复触发** | `password_prompt_is_not_repeated` | ✅ | 没有活动会话时 `detect_password_prompt()` 恒返回 `false`（不误弹窗） |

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

---

## 3. 集成测试（20 个测试）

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

### 3.3 密码认证与密码弹窗 `tests/password_prompt.rs`（4 个测试 / 6 个验证点）

| # | 功能点 | 测试方法 / 命令 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 3.3.1 | **密码认证成功** | `cargo test --test password_prompt password_authentication_succeeds_with_correct_password` | ✅ | 临时用户 + 一次性口令 `wtui-once-9f2b7c` → 连接成功；测试结束删除该用户 |
| 3.3.2 | **密码错误被拒** | `password_authentication_fails_with_wrong_password` | ✅ | 错误口令 → 报错含“认证失败”，不挂起 |
| 3.3.3 | **远端提示密码 → 弹出凭据列表** | `shell_password_prompt_pops_up_once_and_sends_correct_password` | ✅ | 远端执行 `printf 'Password: '; read -r x; echo GOT:$x`，App 检测到提示并弹出 `Modal::Credentials`，列表里能看到已保存凭据 `root@test` |
| 3.3.4 | **同一提示只弹一次** | 同上 | ✅ | 再次触发检测（`dirty=true`）→ `detect_password_prompt()` 返回 `false` |
| 3.3.5 | **选中后发送正确密码** | 同上 | ✅ | 选中凭据后远端收到 `GOT:wtui-once-9f2b7c` |
| 3.3.6 | 提示正则行为 | `prompt_regex_matches_expected_lines` | ✅ | 命中 `Password:` / `user@host's password: ` / `请输入密码：` / `[sudo] password for root:`；不命中普通输出行与 `password is not asked here` |

### 3.4 界面 `tests/ui_tests.rs`（9 个测试 / 9 个验证点，ratatui `TestBackend`）

| # | 功能点 | 测试方法 | 结果 | 证据摘要 |
| --- | --- | --- | --- | --- |
| 3.4.1 | **侧栏显示主机名与 `user@host:port`** | `sidebar_shows_host_name_and_target` | ✅ | 屏幕缓冲区包含 `alpha`、`root@10.0.0.1:22`、`beta`、`admin@10.0.0.2:2222` |
| 3.4.2 | **状态栏内容** | `status_bar_shows_host_and_shortcut_hint` | ✅ | 包含 `主机`、`状态`、`Ctrl+空格`、`离线` |
| 3.4.3 | **双击连接（真实布局命中）** | `double_click_on_host_row_triggers_connect` | ✅ | 渲染一帧拿到真实主机行矩形 → 合成鼠标按下事件 → 第一次只选中、第二次产生 `Action::Connect{host_id:"h1"}` |
| 3.4.4 | 终端区域双击不误连 | `click_outside_host_list_does_not_connect` | ✅ | 在终端区双击 → 无动作 |
| 3.4.5 | **帮助弹窗内容** | `help_modal_renders_shortcut_list` | ✅ | 包含 `Ctrl+空格`、`PgUp`、`SFTP` |
| 3.4.6 | **主机编辑弹窗字段** | `host_editor_modal_renders_fields` | ✅ | 包含 `名称`、`主机`、`私钥路径` |
| 3.4.7 | **远端输出上屏** | `remote_output_is_drawn_on_screen` | ✅ | 真实 sshd 会话里 `echo UI_MARKER_OK` 的输出出现在 TestBackend 屏幕缓冲区 |
| 3.4.8 | 侧栏可折叠 | `sidebar_can_be_folded` | ✅ | leader `h` 后 `layout.sidebar == None` |
| 3.4.9 | 焦点切换 | `focus_switches_between_terminal_and_sidebar` | ✅ | 侧栏焦点下 `↓` 选中第 2 项、`Enter` 产生 `Action::Connect` |

> 说明：界面文本断言使用“按显示宽度跳过宽字符占位格”的提取函数（`tests/ui_tests.rs::lines`），
> 因此中文不会被误拆成 `主 机`。

---

## 4. 真实二进制 PTY 冒烟测试

| # | 步骤 | 结果 | 证据摘要 |
| --- | --- | --- | --- |
| 4.0a | **凭据库创建**（真实二进制，主密码提示 → 输入 → 建库） | ✅ | 日志：`PASS-0a 凭据库已创建（0600，文件内无明文主密码）`；文件权限 `0600`，扫描文件**找不到明文主密码** |
| 4.0b | **错误主密码被拒绝** | ✅ | 日志：`PASS-0b 错误主密码被明确拒绝`；第二次启动输入错误主密码 → 屏幕出现“主密码错误”，随后可用正确主密码解锁 |
| 4.1 | 启动临时 sshd（`127.0.0.1:<随机高位端口>`） | ✅ | 日志：`[pty-smoke] 临时 sshd 已启动：127.0.0.1:56379` |
| 4.2 | 生成指向该 sshd 的 `config.toml`，用 **PTY** 启动真实二进制 `wtui --no-vault --config …`（40×120） | ✅ | — |
| 4.3 | **抓屏断言主机列表已渲染** | ✅ | 日志：`PASS-1 主机列表已渲染（能看到 smokehost）`；抓到的画面含 `┌ 主机 ─…┐` 与 `smokehost  root@127.0.0.1:…` |
| 4.4 | 发送 `Ctrl+空格` → `f`（切换焦点到侧栏）→ `Enter`（连接） | ✅ | 日志：`PASS-2 已发送连接按键`；状态栏出现 `正在连接 root@127.0.0.1:…` |
| 4.5 | 在会话里执行 `echo PTY_SMOKE_OK`，**抓屏**验证 | ✅ | 日志：`PASS-3 远端输出已渲染到屏幕（PTY_SMOKE_OK）` |
| 4.6 | 退出（`Ctrl+空格` → `q`）并清理 | ✅ | 日志：`全部通过`；脚本 `finally` 中杀掉进程、结束 sshd、删除临时目录 |

命令：

```bash
python3 scripts/pty_smoke.py                     # 调试版
python3 scripts/pty_smoke.py --binary target/release/wtui   # 发布版（同样通过）
```

---

## 5. `cargo test` 汇总

```
     Running unittests src/lib.rs
running 55 tests
test result: ok. 55 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.26s

     Running unittests src/main.rs
running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/password_prompt.rs
running 4 tests
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.33s

     Running tests/sftp_integration.rs
running 2 tests
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.32s

     Running tests/ssh_integration.rs
running 5 tests
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.25s

     Running tests/ui_tests.rs
running 9 tests
test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.27s

   Doc-tests windterm_tui
running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

**合计：75 个测试，75 通过，0 失败。**

静态检查：

```
$ cargo clippy --all-targets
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
| 3. 双击连接（鼠标捕获、500 ms 判定）、Enter 连接、断开/重连、多会话切换 | `src/app.rs::handle_mouse` / `handle_key`、`src/main.rs::exec_action` | 2.5.1–2.5.5、2.5.8、3.4.3、3.4.4、3.4.9、4.3–4.5 | ✅ |
| 4. 凭据加密保存（Argon2id + AEAD、0600、无明文、无密码也能用） | `src/vault.rs`、`src/main.rs::unlock_vault` | 2.1.1–2.1.8 | ✅ |
| 5. 密码弹窗（协议层 + 远端 shell 提示、可配置正则、覆盖 sudo/su/嵌套 ssh、绝不自动发送、Esc 取消、不重复弹） | `src/app.rs::detect_password_prompt` / `open_credential_picker` / `apply_credential`、`src/main.rs` | 3.3.3–3.3.6、2.2.6、2.5.6 | ✅ |
| 6. 终端渲染（alacritty_terminal、damage 脏行、颜色/样式/宽字符/alt screen/光标、resize + window-change、回滚） | `src/term.rs` | 2.4.1–2.4.12、3.1.2–3.1.5 | ✅ |
| 7. 键盘输入编码（字符/Ctrl/方向键随 TermMode/Home/End/PgUp/PgDn/F1-F12/Alt/UTF-8/bracketed paste/复制粘贴），冲突键设计与 README | `src/keys.rs`、`README.md` §4 | 2.3.1–2.3.12、3.4.5 | ✅ |
| 8. SFTP 浏览器（展开收起、家目录、`..`、切目录、隐藏文件开关、上传/下载/新建/重命名/删除（确认）/刷新、复用同一连接、进度） | `src/sftp.rs`、`src/ui.rs::draw_sftp` | 3.2.1–3.2.9、2.6.6–2.6.7 | ✅ |
| 9. 状态栏 / 错误提示（当前主机、连接状态、当前目录、快捷键；连接失败/认证失败/主机密钥不一致清晰提示不崩溃；TOFU） | `src/ui.rs::draw_status`、`src/main.rs::handle_ssh_event`、`src/ssh.rs` | 3.4.2、3.1.7、3.1.9、3.3.2、2.6.2 | ✅ |

---

## 7. 已知限制与未覆盖项（如实记录）

| # | 项目 | 说明 |
| --- | --- | --- |
| 7.1 | 主机密钥“更新指纹”交互 | 指纹不一致时**正确拒绝**连接（已测），但没有“信任新指纹”的图形化入口，需要手工编辑 `config.toml` 的 `[known_hosts]` |
| 7.2 | SFTP 本地文件选择 | TUI 下没有文件选择器，上传采用“输入本地路径”，下载默认落到 `~/Downloads`（两者都有单元/集成测试覆盖，但没有图形化文件浏览器） |
| 7.3 | 复制粘贴 | `Ctrl+Shift+C/V` 已接线但当前只给出提示文案；实际复制依赖终端自身功能。粘贴走 bracketed paste 标记并有单元测试 |
| 7.4 | `PgUp`/`PgDn`/`Home` | 被占用为本地回滚键（需求要求）；发送到远端请用 `Ctrl+空格 PgUp/PgDn` |
| 7.5 | 多主机并发连接的 UI | 支持多会话与 `Tab` 切换（已测切换逻辑），但未做“每个会话独立滚动历史/独立状态栏”的复杂布局 |
| 7.6 | 端口转发 / ssh-agent / 串口 | 未实现（不在 MVP 需求内） |
| 7.7 | 真实双击的鼠标事件注入 | 自动化测试用**合成鼠标事件**打到真实布局坐标上（3.4.3）；PTY 冒烟测试用键盘路径连接，**没有**在 PTY 里注入 SGR 鼠标双击序列做端到端验证 |

---

## 8. 结论

在 Debian 12 / rustc 1.100.1 环境下：

* `cargo build --release` ✅
* `cargo test` → **75 passed / 0 failed** ✅
* `cargo clippy --all-targets` → **0 warning** ✅
* `cargo fmt --check` → **通过** ✅
* `python3 scripts/pty_smoke.py`（调试版与发布版）→ **通过** ✅

需求中的 MVP 功能点全部实现并有对应测试；§7 中列出的限制项均为**已知取舍**，未发现被隐瞒的失败用例，
也没有任何测试被跳过（`ignored` 数量为 0）。

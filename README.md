# windterm-tui

一个用 Rust 写的、类 [WindTerm](https://github.com/kingtoolbox/WindTerm) 的 **TUI SSH 客户端**。

* 左侧是当前 SSH 会话的**终端**（基于 `alacritty_terminal` 的完整 VT 模拟）；
* 右侧是可折叠的**主机列表侧栏**（`user@host:port`），**鼠标双击即可连接**；
* 内置 **SFTP 文件浏览器**（复用同一条 SSH 连接）：每会话独立运行时与传输队列、本地文件浏览器（可递归上传文件/目录）、原子临时文件与覆盖确认、活动传输 `Esc` 取消并重建 SFTP 会话、进度/队列显示与长列表滚动；
* **独立命名的凭证**（名称 + 用户名 + 密码 / 可选私钥口令）用 **Argon2id + ChaCha20-Poly1305** 加密后落盘，主密码保护；可被多台主机共享引用；
* 底部有**动态快捷键提示栏**，`?` 打开**上下文帮助**，侧栏 / SFTP 支持 `/` 列表过滤，有活动会话时退出前会**确认**；
* **主机组织（R13）**：分组、标签、收藏置顶、`manual/name/recent` 排序与 `group:` / `tag:` / `is:fav` 过滤语法；
* **自定义按键与快捷命令片段（R8）**：`config.toml` 的 `[keybindings]` 覆盖命令模式 intent，`[[snippets]]` 一键发送常用命令；
* **凭据与配置维护（R7）**：主机密钥变更确认并信任重连、修改主密码、空闲自动锁定、WTEX1 加密导出/导入与多文件原子回滚；
* **WindTerm 导入（R10）**：`src/windterm.rs` 容错解析并只提取主机字段，兼容 WindTerm 带前缀字段（`session.target`/`session.port`/`session.label`/`session.protocol`、`ssh.user`/`ssh.authType`/`ssh.privateKey` 等），仅导入 `protocol` 为 SSH（大小写不敏感）的会话（显式 Shell/非 SSH 跳过并计数），绝不导入/解密密码或口令；`wtui import windterm <dir-or-file> [--dry-run]` 只写主机、按 host+port+user 去重并输出摘要（含「请绑定 wtui 凭证」提示）。
* **CLI 非交互模式（R9）**：`wtui hosts list / exec / cp / forward / import windterm`，全局选项 `--config / --vault / --no-vault / --verbose / --password-stdin / --proxy <url>` 可置于子命令前后；明确退出码契约与延迟解锁凭据库。
* **macOS 手工验证清单（R15）**：见 [`docs/MACOS_TEST_CHECKLIST.md`](docs/MACOS_TEST_CHECKLIST.md)（macOS 真机待验证，不阻塞 Linux 自动验收）。
* **平台边界（v0.6）**：本版本仅支持/发行 **Linux x86_64** 与 **macOS arm64（Apple Silicon）**；**Windows 未支持，不在 v0.6 发行范围**（Unix 文件锁/0600 权限、剪贴板后端、终端输入协议等未移植）。代码仅保留可编译的键名标签抽象（Windows 显示 `Win`），不提供未验证的 Windows 运行时；详见 §1 与 §4.7.1。
* **v0.6 平铺工作区与体验增强**：i3 风格 1–9 工作区、二元 Split/Tabbed/Stacked 树、方向性焦点、鼠标拖分割线、`Mod` 窗口键层（`auto` 在增强键盘协议实际启用成功或显式环境覆盖时选 Super，否则安全回退 Alt）、主机分组管理与三态颜色块、6 套主题与设置面板、`?` 一页速查/`H` 长手册、`TERM/COLORTERM/color_mode`、`credential_refs` 多凭证配对与登录解析、主密码复核查看明文、认证失败 `p` 恢复与 `R` 重试、嵌套 Tabbed/Stacked 标题与认证失败占位页可点击、工作区手动关闭与活动连接 `●` 标记、`workspace.json` 直接恢复待连接占位及可选纯文本回滚保存；权威规格见 [`docs/WORKSPACE_REQUIREMENTS.md`](docs/WORKSPACE_REQUIREMENTS.md)。

```
┌────────────────────────────────────────────────────────────────────────┐
│ 会话  主机  视图  帮助                                                 │
├────────────────────────────────────────────────┬───────────────────────┤
│                                                │ 主机                  │
│   终端（当前 SSH 会话）                         │ ○ alpha root@1.2.3.4  │
│                                                │ ● beta  admin@5.6.7.8 │
│                                                │                       │
├────────────────────────────────────────────────┤                       │
│ SFTP /home/user                                │                       │
├────────────────────────────────────────────────┴───────────────────────┤
│ ? 帮助  q 退出  b 开关侧栏  s 开关 SFTP  Tab 下一个焦点  i 进入终端模式  │
├────────────────────────────────────────────────────────────────────────┤
│ 主机 alpha (root@1.2.3.4) 状态 已连接 目录 /home/user 焦点 终端 模式 命令 │
└────────────────────────────────────────────────────────────────────────┘
```

顶部还有一条可点击的**菜单条**（会话 / 主机 / 视图 / 帮助 / 转发），主机和 SFTP 行支持**右键上下文菜单**，
所有主要弹窗都提供**可点击按钮 / 列表行**；长列表使用统一的滚动窗口并显示位置/总数。

---

## 0. 5 分钟速查（v0.6）

**首次使用**

1. `cargo build --release`，运行 `target/release/wtui`（或 `wtui --config /tmp/wtui/config.toml` 使用隔离配置）。
2. 右侧主机列表：`a` 新建主机、`e` 编辑、`d` 删除、`Enter`/双击连接；`p` 设置登录凭证（0 配对新建、1 配对数直接编辑、多配对选择）。
3. `C` 打开凭证管理（`p` 重新验证主密码后查看/隐藏明文，60 秒无输入自动掩码）；`b` 开关侧栏，`s` 开关 SFTP。

**命令模式（默认；按键不发给远端）**

| 键 | 作用 |
| --- | --- |
| `?` / `H` / `F1` | `?` 一屏速查；`H`/`F1` 打开可滚动完整手册（`/` 搜索；Enter/`n` 循环下一处、`N` 上一处并回绕；状态栏显示 `匹配 k/n`，无匹配提示且不移动） |
| `,` | 设置面板（主题/侧栏/SFTP/终端/色彩/恢复/自动重连/Mod/排序等；每项标注生效时机） |
| `n` / `1-9` / `[` `]` / `w` | 新 Tab（主机选择器）/ 切当前工作区第 N 个 Tab / 循环 / 关闭当前 Tab |
| `i` / `Esc` | 进入终端模式 / 返回命令模式；命令模式再按 `Esc` 发送原始 ESC `0x1b` |
| `Tab` / `Shift+Tab` / `h` `l` | 方向/循环切换终端、侧栏、SFTP 焦点 |
| `f` / `o` / `S` | 搜索回滚 / 打开视口 URL / 快捷命令片段 |
| `R` / `X` / `q` | 重连 / 断开 / 退出（有活动会话先确认） |
| `/`（侧栏/SFTP） | 过滤列表（`group:`、`tag:`、`is:fav` 等前缀可组合） |

**窗口 Mod 层（默认 `window_mod_key = "auto"`；仅在增强键盘协议实际启用或显式环境覆盖时选 Super，否则回退 `Alt`）**

| 键 | 作用 |
| --- | --- |
| `Mod+h/j/k/l` | 按几何方向聚焦可见 Pane/侧栏/SFTP |
| `Mod+[` / `Mod+]` | 在当前/嵌套 Tabbed/Stacked 容器内循环到上一个 / 下一个子项并聚焦其可见叶子；根 Tabbed 同样适用，无 Mod 的命令模式 `[`/`]` 仍循环会话 |
| `Mod+1..9` / `Mod+Shift+1..9` | 切换工作区 / 把当前 Pane 移到目标工作区（空工作区不自动回收）；`Shift+数字` 同时兼容 CSI-u 的 `数字+SHIFT` 与传统终端的 `! @ # $ % ^ & * (` + SHIFT（`)` 对应 `0`） |
| `Mod+v` / `Mod+b` | 左右 / 上下分屏；`Mod=Alt`/`Ctrl+Alt` 使用 `Mod+v/b`，`Mod=Super` 时统一使用 `Mod+Shift+v/b`（避免 `Super+v` 与粘贴冲突），`Mod=Ctrl+Shift` 时使用 `Ctrl+Alt+Shift+v/b`（避免 `Ctrl+Shift+v` 与粘贴冲突） |
| `Mod+e` / `Mod+w` / `Mod+s` / `Mod+Shift+space` | 切换分割方向 / Tabbed / Stacked / 切回 Split |
| `Mod+f` / `Mod+r` / `Mod+0` / `Mod+a` | 最大化（状态栏 `ZOOM` + 标题/徽标；最大化下方向键先退出缩放并保留焦点）/ resize 模式（5% 步进，10–90%）/ 平衡 / 聚焦父容器（Pane ↔ active 叶子往返，不逐级祖先循环） |
| `Mod+Shift+h/j/k/l` | 移动/交换 Pane |
| `Mod+Shift+q` 或 `Mod+Shift+x` | 关闭当前 Pane（多 Pane 容器先确认；不用 `Mod+c`） |
| `Mod+n` / `Mod+Shift+n` | 新 Tab / 重命名当前工作区 |

优先级固定为：**复制粘贴（`Ctrl+Shift+C/V`、平台 Super 键组合即 macOS `Cmd+C/V` / Linux `Super+C/V`） > 窗口 Mod > 命令/SFTP/侧栏单键 > 终端输入**。`window_mod_in_terminal` 默认 `false`（终端模式把 Alt/Ctrl 等原样发给远端），可在设置中设为 `true` 拦截；状态栏、键位提示栏、帮助与报错统一用当前平台标签显示生效 Mod（macOS `Cmd`、Linux `Super`；Windows 仅标签 `Win`，未支持）。终端类型、实际 Mod、`auto` 原因与适配建议可在命令模式按 `?`（速查）或 `H`（完整手册）查看，详见 §4.7.1。

`Mod=auto` 的判定顺序为：`WTUI_SUPER_KEYS=1/0` 显式强制 > `WTUI_KEYBOARD_PROTOCOL=kitty|kitty-enhanced` 显式标记 > 本次启动实际成功启用 crossterm 增强键盘协议 > Alt 回退。程序在 kitty/WezTerm/Ghostty/foot（或显式协议标记）下尝试 `PushKeyboardEnhancementFlags`，失败静默回退、不报错；退出或 panic 清理时若已启用，会先 `PopKeyboardEnhancementFlags` 再离开 alternate screen。状态栏键位提示、`?` 速查和 `H` 完整手册会显示当前协议状态与 `auto` 选择依据。不会通过“按键丢失”猜测能力。

**工作区栏、嵌套容器与手动关闭**

* 工作区栏 chip 保持活动高亮；非活动工作区只要绑定到其 Pane 的会话处于 `Connected / Authenticating / Reconnecting`，chip 名称前显示 `● ` 活动连接标记。`Pending` 表示尚未建立连接、`Disconnected/Failed` 不显示该标记。当前没有“未读消息”事件源，因此未读标记未定义、暂不显示。
* 空且非活动工作区**不会自动回收**，只有手动关闭才移除；始终至少保留一个工作区。关闭活动工作区后优先切到编号更大的相邻现存区，否则回退到更小现存区；编号不重排，日后 `Mod+数字`/切换请求到已关闭编号时按需重建（空位复用）。
* 右键工作区 chip（或 Ctrl+左键）打开上下文菜单，提供「重命名工作区」与「关闭工作区」。空工作区直接关闭；非空工作区弹出确认框并显示将关闭的 Pane 数与会话数，取消不变。确认后统一停止会话、清理凭据队列/SFTP/转发/本地状态并保存工作区布局；最后一个工作区不可关闭。
* 嵌套 Tabbed/Stacked（以及根 Tabbed）的标题条每项显示 ` 1 标题 ` 并可单击切换；右键标题子项会先切换再打开该 Pane 的上下文菜单；`Mod+[`/`Mod+]` 等价地从当前焦点向上找最近的可切换容器并循环。标题条暂不提供 `✕` 关闭标记或中键关闭，关闭仍用 `Mod+Shift+q/x` 或命令模式 `w`。

**分组、颜色与主题**

* 主机编辑器 `分组` 字段选择已有组/新建组/管理分组/不分组；`颜色` 字段支持「跟随分组 / 无颜色 / 10 色调色板 / 自定义 `#RRGGBB`」。
* 侧栏默认 `sidebar_group_mode = "grouped"`：组标题显示色块+名称+数量（不显示折叠箭头），未分组最后；`flat` 回到平铺。组内仍保持收藏置顶和 `host_sort`。
* 有效色优先级：主机具体色 > 主机显式 `none` > 组色 > 无。主题/`color_mode` 不影响主机/组色块；自定义色按外层终端真彩能力降级。
* 设置面板主题：`default`（保持原外观）、`midnight`、`solarized-dark`、`gruvbox-dark`、`high-contrast`、`light`。

**工作区恢复与回滚文本**

* 启动时默认 `restore_workspace = "layout"` 直接恢复 `<config_root>/workspace.json`（0600 原子写）；所有 Pane 恢复为**待连接占位**，不自动建 SSH 会话。按 `Enter`/`R`/双击连接原主机；找不到主机显示「未找到主机」，按 `Enter`/双击选择新主机替换 `host_id`。
* `restore_auto_connect = false` 默认关闭；设为 `true` 仅对无显式口令引用的公钥主机自动连接，密码类仍由用户触发。
* `persist_scrollback_lines = 0` 默认关闭；设为 N 会把每个 Pane 最后 N 行纯文本保存到 `<config_root>/scrollback/<pane-id>.txt`（0600，目录 0700），恢复为只读历史块，连接后清除。回滚文本可能含敏感输出，请谨慎开启。
* 结构变化约 500ms 防抖保存；正常退出和 SIGINT/SIGTERM 立即保存。损坏的 `workspace.json` 会备份为 `workspace.json.bak`（0600）后从空白开始。

**远端颜色（与 TUI 主题独立）**

`config.toml` 的 `[general]`：

```toml
theme = "default"                 # TUI chrome 主题，不影响远端 ANSI 或主机色块
term = "xterm-256color"           # 新会话收到的 TERM
color_mode = "auto"               # auto|truecolor|256|off，仅控制远端 PTY 输出
persist_scrollback_lines = 0
restore_workspace = "layout"      # layout|off
restore_auto_connect = false
window_mod_key = "auto"           # auto|super|alt|ctrl+alt|ctrl+shift
window_mod_in_terminal = false
sidebar_group_mode = "grouped"    # grouped|flat
```

`auto`/`truecolor` 会向远端 PTY 发送 `COLORTERM=truecolor`（若服务器拒绝 `set_env` 不阻塞登录），`256`/`off` 不发送；彩色 `ls`/git 提示符仍由远端 shell 配置（如 `LS_COLORS`、`git config color.ui auto`）决定。

---

## 1. 安装与构建

### 预编译版本与平台支持

GitHub Release 提供的预编译产物仅支持 **Linux x86_64** 与 **macOS arm64（仅 Apple Silicon）**。
自 v0.2.3 起不再提供 macOS Intel（x86_64）预编译版本；仍在 Intel Mac 上的用户可自行源码构建（见下文“构建”）。

**Windows 未支持，不在 v0.6 发行范围**：`src/fsutil.rs` 的跨进程写锁与 0600 私有权限、`src/clipboard.rs` 的
`pbcopy/pbpaste`/`wl-copy/xclip/xsel` 后端、信号处理与终端输入/按键协议均按 Unix/macOS 实现或依赖；
本版本不提供未验证的 Windows 运行时（非 Linux/macOS 的剪贴板操作会明确返回“当前平台暂不支持”错误）。
`src/platform.rs` 仅提供可编译、可单测的键名标签抽象（`macOS → Cmd`、`Linux → Super`、`Windows → Win`），
不构成 Windows 发行支持；跨平台键名细节与终端适配见 §4.7.1。

### 通过 Homebrew 安装（Linux / macOS Apple Silicon）

Linux x86_64 与 macOS Apple Silicon（arm64）可通过 Homebrew tap 安装：

```bash
brew tap milktjj/tap
brew install wtui
```

安装后运行 `wtui` 即可（源码构建方式同样可行，见下文）。macOS Intel（x86_64）不再提供预编译 Formula 产物，`brew install wtui` 会明确报错提示，请改用源码构建。

### 依赖

| 依赖 | 版本 | 说明 |
| --- | --- | --- |
| Rust | >= 1.85 | `alacritty_terminal 0.26` 使用 edition 2024 |
| C 编译器 | gcc / clang | `ring` / `aws-lc-rs` 等原生依赖需要 |
| OpenSSH | 可选 | 集成测试需要本机的 `/usr/sbin/sshd` 与 `/usr/bin/ssh-keygen` |

Debian / Ubuntu：

```bash
apt-get update && apt-get install -y build-essential pkg-config
```

安装 Rust（国内网络可用镜像）：

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
# 或者离线/镜像环境：
# curl -A 'Mozilla/5.0' -o rustup-init https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init
# chmod +x rustup-init && ./rustup-init -y
```

### 构建

```bash
cd /root/windterm-tui
cargo build --release        # 产物：target/release/wtui
cargo build                 # 调试版：target/debug/wtui
```

**二进制名：`wtui`**（`cargo install --path .` 后可直接 `wtui` 调用）。

### 运行

```bash
./target/release/wtui
```

命令行参数：

| 参数 | 说明 |
| --- | --- |
| `--config <PATH>` | 指定配置文件；显式指定时其**父目录**作为配置根目录（无父目录时用 `.`；路径须有非空文件名，不能以 `/` 结尾或指向目录；文件本身可以尚不存在）。未指定时见下方配置位置规则 |
| `--vault <PATH>` | 指定凭据库；默认 `<配置根目录>/vault.bin` |
| `--no-vault` | 不使用凭据库，也不提示主密码（只能私钥认证或手动输入密码） |
| `--verbose` | 打开日志（输出到 stderr） |
| `--password-stdin` | 仅 CLI 子命令：从标准输入第一行读取主密码（仅用于解锁凭据库；不接受 argv 明文密码） |
| `--proxy <URL>` | 仅 CLI 子命令：直接拨号那一跳使用的代理 URL（`http://` / `socks5://` / `socks5h://`；含 `@`/userinfo 直接报错 125） |

以上 `--config --vault --no-vault --verbose --password-stdin --proxy` 均为全局选项，在 CLI 子命令前后均可使用
（如 `wtui --config x hosts list` 与 `wtui hosts list --config x`）。不带子命令时运行 TUI（见后续章节）；
带子命令时运行非交互 CLI（见 §2.5）。

---

## 2. 配置位置

配置根目录按以下规则确定（**跨平台统一**，macOS 同样使用 `~/.config`，不使用 macOS 的 Application Support）：

1. 显式 `--config <PATH>`：取其父目录（`parent()` 为空时用当前目录 `.`）；
   路径必须有非空文件名，不能以 `/` 结尾或指向目录，否则启动时报中文错误；配置文件本身允许尚不存在。
2. 否则若环境变量 `XDG_CONFIG_HOME` 非空：`$XDG_CONFIG_HOME/windterm-tui`；
3. 否则直接读取 `HOME` 环境变量：`$HOME/.config/windterm-tui`（macOS 相同）；
4. `XDG_CONFIG_HOME` 与 `HOME` 都缺失/为空时返回清晰错误（可用 `--config` 绕过）。

| 文件 | 默认位置 | 内容 | 权限 |
| --- | --- | --- | --- |
| 配置文件 | `<配置根目录>/config.toml` | 主机列表、通用设置、**已知主机密钥指纹**（**不含任何密码**） | 0600 |
| 凭据库 | `--vault` 显式指定，否则 `<配置根目录>/vault.bin` | 加密后的命名凭证（名称、用户名、密码 / 私钥口令） | 0600 |
| 端口转发规则 | `<配置根目录>/forwards.toml` | 端口转发规则（Local / Remote / Dynamic SOCKS5；**不含任何密码/认证信息**） | 0600（原子保存） |

**配置与凭据分开存放**：配置文件里只有主机元数据与一个凭据条目 id（`credential_ref` /
`key_passphrase_ref`），真正的秘密只在加密后的 `vault.bin` 里。测试与 `scripts/pty_smoke.py`
使用临时 `XDG_CONFIG_HOME` / `HOME`（或 `--config` / `--vault` 指向临时目录），绝不写入真实用户目录。
R7 的配置导出/导入使用独立加密包文件（默认建议 `wtui-export.wtex`，格式 `WTEX1`）；修改主密码/导入提交/导出时
旧文件会备份为同目录 `.bak`（0600），临时文件为 `<文件名>.tmp`（0600）并在失败时清理。

### 命名凭证模型（v1 新格式）

凭证是**独立于主机的命名条目**，保存在加密的 `vault.bin` 里：

| 字段 | 说明 |
| --- | --- |
| `id` | 唯一 id；新建凭证自动生成 `cred-<纳秒时间戳>`（重命名不变） |
| `name` | 用户可命名的显示名，**不能为空且要求唯一**（trim 后不可与其他凭证重名） |
| `username` | 登录用户名，**不能为空**（新建/编辑时校验） |
| `password` | 登录密码（可选；编辑时留空 = 保持原密码，也可勾选「清除已存密码」显式清空） |
| `key_passphrase` | 私钥口令（可选；编辑时留空 = 保持原口令，也可显式清除） |

约定：

* **共享引用**：主机的 `credential_ref` 指向凭证 `id`，多台主机可引用同一凭证；重命名凭证不会改变 id、
  不会影响主机引用；修改用户名/密码对引用它的主机立即生效（连接时优先使用凭证里的用户名，且修改用户名会同步
  更新引用它的主机配置）。
* **主机不再必须单独填用户名**：在主机编辑器中选择凭证会自动把主机用户名同步为凭证用户名；`host.username`
  只在凭证用户名为空（旧格式条目）时作为回退。
* **删除策略**：删除主机**不会**删除凭证；删除凭证时若仍有主机引用它（`credential_ref` 或旧式
  `key_passphrase_ref`），**阻止删除**并在弹窗中提示引用台数，需要先解除这些主机的绑定。未被引用的凭证可删除（带确认）。
* **旧格式向后兼容**：旧 `vault.bin` 里按 `host_id` 作为 key、只有 `label` / `password` / `key_passphrase`、
  没有 `username` 的条目仍可读取：`label` 会作为 `name`（缺失时用条目 id 补齐），`username` 补为空字符串，
  旧的 `host.credential_ref` / `host.key_passphrase_ref` 仍然可用；编辑旧条目时保留原 id 并写作新格式，
  用户名留空时回退到 `host.username`。
* **私钥口令**：新模型下私钥口令可以放在绑定凭证的 `key_passphrase` 中；旧的 `host.key_passphrase_ref`
  仍保留兼容（优先使用绑定凭证里的 `key_passphrase`，其次才是旧 ref 指向的条目）。

### config.toml 示例

```toml
[general]
sidebar_visible = true
sidebar_width = 34
download_dir = "~/Downloads"
password_prompt_pattern = "(?i)(password|passphrase|密码|口令).*[:：]\\s*$"
show_hidden_files = false
scrolling_history = 10000

# 本地回滚键组：这些键只做本地回滚查看，默认不发给远端。
scrollback_keys = ["pgup", "pgdn", "home"]

# 行滚动键组：MacBook 没有 PgUp/PgDn 时用来按行滚动。
scroll_line_keys = ["alt+up", "alt+down"]

# 是否把上面的回滚键同时发给远端（false = 只在本地回滚）。
send_scrollback_to_remote = false

# 连接超时（秒，仅 TCP 建连 / 代理 / SSH 握手；不限制凭据等待；≥1，默认 15）。
connect_timeout_secs = 15

# 保活参数（默认值 30 / 3）：
# - keepalive_interval_secs > 0：每隔该秒数发送保活，连续未响应次数达到 keepalive_max_misses 后再
#   一次未响应才判定 KeepaliveTimeout（russh 的阈值是 alive_timeouts > keepalive_max，即 N 对应第 N+1 次超时）；
# - keepalive_interval_secs = 0：关闭保活，改用 600 秒无数据空闲超时（InactivityTimeout）。
keepalive_interval_secs = 30
keepalive_max_misses = 3

# 非用户主动断开时是否自动重连（默认 false）；最多自动重连次数（0=不自动重连，1=最多重试 1 次）。
auto_reconnect = false
auto_reconnect_max_attempts = 1

# 顶部会话栏（默认 true；高度 < 8 行时自动隐藏）。
session_bar = true

# 滚轮：每步滚动行数（1..=50，默认 3）；同一手势内同方向滚轮事件在静默窗口（毫秒，0..=1000，默认 145）
# 内累计合并，反向立即另起手势，任意按键/非滚轮鼠标事件立即结束手势；单批累计步数上限 12 步。
wheel_scroll_lines = 3
wheel_gesture_quiet_ms = 145

# 响铃：收到远端 BEL 时在状态栏显示 “🔔 响铃”（默认 true，1 秒节流合并；不发声）；false 时只消费不显示。
bell_enabled = true

# 主机列表排序（R13）：manual（默认，手动顺序）| name（名称升序）| recent（最近连接时间降序）；
# 收藏主机始终置顶，同键保持原始顺序。
host_sort = "manual"

# 点击模态框外关闭/取消非破坏性弹窗（默认 false：不关闭也不穿透；秘密/表单受保护；Confirm 点外仅取消）。
modal_click_outside_closes = false

# 凭据库空闲自动锁定（R7，秒）：0 = 关闭（默认），范围 0..=86400。
# >0 时任意键/鼠标/文本输入刷新计时；超时清空内存凭据库与 SessionCreds 并要求输入主密码解锁。
vault_auto_lock_secs = 0

# v0.6 外观/色彩/恢复/Mod（都由设置面板 , 维护并原子写回）：
theme = "default"                 # default|midnight|solarized-dark|gruvbox-dark|high-contrast|light
key_bar = true
workspace_bar = true
sidebar_group_mode = "grouped"    # grouped（默认，组标题）| flat（旧平铺）
sftp_visible = false
term = "xterm-256color"
color_mode = "auto"               # auto|truecolor|256|off（仅远端 PTY，新会话生效）
persist_scrollback_lines = 0      # 纯文本回滚保存行数；0 关闭
restore_workspace = "layout"      # layout（默认直接恢复）| off
restore_auto_connect = false
window_mod_key = "auto"           # auto|super|alt|ctrl+alt|ctrl+shift
window_mod_in_terminal = false

# 全局默认 SSH 代理（仅影响直接拨号的那一跳；不含 userinfo；支持 http:// / socks5:// / socks5h://）。
# 优先级：主机 proxy_url > general.ssh_proxy > 直连。ProxyJump 场景下仅跳板机使用代理，目标 proxy_url 被忽略并提示。
ssh_proxy = ""
# 全局代理认证使用的命名凭证 id（主机 proxy_auth_ref 优先）；也可留空在连接时交互输入用户名+密码。
# ssh_proxy_auth_ref = "proxy-cred"

[known_hosts]
"10.0.0.1:22" = "SHA256:xxxxxx"

[[hosts]]
id = "alpha"
name = "alpha"
host = "10.0.0.1"
port = 22
username = "root"
auth = "key_or_password"          # password | key | key_or_password
private_key_path = "~/.ssh/id_ed25519"
credential_refs = ["cred-prod"]   # v0.6 权威多配对列表（有序去重；清空写 []；保存不再写旧 credential_ref）
# legacy credential_ref 仍可一次性读取迁移；若 credential_refs 已存在（含 []）则以新字段为准
# key_passphrase_ref = "alpha"    # 旧式私钥口令引用仍兼容；新模型可把 key_passphrase 放进凭证
note = "生产机"
# 跳板机（指向另一台主机配置的 id；单跳，不能自引用/循环/嵌套；填写后可经跳板机 direct-tcpip 连接）
# proxy_jump = "jump-host"
# 该主机直连时使用的代理 URL（不含 @/userinfo：http://host:8080、socks5://host:1080、socks5h://host:1080）
# proxy_url = "socks5h://127.0.0.1:1080"
# 代理认证命名凭证 id（优先于 general.ssh_proxy_auth_ref；纳入凭证引用计数与删除阻止）
# proxy_auth_ref = "proxy-cred"
# 分组 / 颜色 / 标签 / 收藏：颜色三态：省略=跟随组，none=显式无色，具体值=主机自定义色
group = "生产"
# color = "red"                    # 也可为 none / #RRGGBB（大写规范化）
tags = ["web", "linux"]
favorite = true

# 组配置（无颜色省略 color；组名 trim 后大小写不敏感唯一）
[groups."生产"]
color = "red"

# 自定义命令模式按键（R8）：稳定英文 intent 名 = 键名；省略使用默认绑定。
# 仅可覆盖命令模式/窗口 Mod 的 IntentId（完整列表见 4.9）；非法、未知、冲突、保留剪贴板快捷键
# （Ctrl+Shift+C/V、平台 Super+C/V）以及窗口层 Esc 绑定会被忽略并在启动/保存时于状态栏提示中文错误。
[keybindings]
quit = "z"
start_filter = "/"

# 快捷命令片段（R8）：命令模式按 S 或 会话菜单「快捷命令片段…」打开列表；Enter 发送到当前已连接会话。
[[snippets]]
name = "uptime"
payload = "uptime"
send_newline = true          # 默认 true；远端开启 bracketed paste 时 payload 包裹后单独发送 \r
```

#### 跳板机（ProxyJump）与 SSH 代理

* **跳板机**：主机编辑器新增「跳板机」字段（Enter/点击打开选择框，可选「无」或已有主机，键盘/鼠标均可）；
  连接时校验自引用、找不到目标、循环与多跳（嵌套跳板），均为中文错误。跳板机使用与目标相同的连接核心与凭据请求
  （`role=Jump`，提示标题为“跳板机 <名称>”）；跳板连接成功后保持句柄存活于会话记录，失败/关闭/重连时清理。
  两跳的主机密钥均按 `host:port` 做 TOFU 并分别写入 `[known_hosts]`；跳板指纹不一致时错误标明“跳板机 <名称>”。
* **`~/.ssh/config` 增强导入**：支持 `Host` 多模式与通配符（通配模式跳过）、`HostName`/`Port`/`User`/`IdentityFile`/
  `ProxyJump`/`ProxyCommand`；`ProxyJump` 支持单跳 `user@host[:port]` 与别名引用（解析别名主机的 HostName/Port/User），
  `none` 不设置跳板；按 host+port+user 自动创建或复用跳板机条目（`AuthKind::KeyOrPassword`，导入摘要报告新建/复用/跳过）。
  已有主机的 `proxy_jump` 不会被覆盖；多跳 `a,b`、嵌套跳板与 `ProxyCommand` 条目会跳过并在状态栏摘要报告。
* **HTTP / SOCKS5 代理**：`proxy_url` 解析严格禁止 userinfo（任何 `@` 均报错且不回显敏感原串）；
  `http://` 默认端口 80（HTTP CONNECT，Basic 认证，响应头上限 16 KiB），`socks5://` 与 `socks5h://` 默认端口 1080
  （均按域名交给代理解析）。不支持 CONNECT 的 HTTP 代理或非 200 状态返回中文错误；HTTP 407 / SOCKS5 认证失败为
  结构化“需要认证”，每次连接尝试最多交互重试 1 次（`role=Proxy`，同时输入用户名+密码，仅存 `SessionCreds` 内存），
  再失败报代理错误不循环。代理认证来源优先级：主机 `proxy_auth_ref` > `general.ssh_proxy_auth_ref`；
  配置了 ref 但凭证缺失/无密码时直接报中文错误，不会弹出交互框。代理 URL 与认证秘密不进入日志/错误/状态栏/配置。
* **代理与跳板组合**：仅跳板机那一跳可按“主机 proxy_url > general.ssh_proxy > 直连”使用代理；目标经跳板机的
  direct-tcpip 通道连接，不使用目标的 `proxy_url`，若目标配置了代理会在状态栏提示已忽略。CLI 的 `--proxy <url>` 选项覆盖直接拨号的那一跳（优先级 `--proxy` > 该跳主机 `proxy_url` > `general.ssh_proxy` > 直连），详见 §2.5。

#### 端口转发规则（`forwards.toml`）

端口转发规则保存在配置根目录的 `forwards.toml`（权限 0600，保存时写同目录 `forwards.toml.tmp` 后原子 rename；文件不存在时视为无规则）：

```toml
[[rules]]
id = "f-1"              # 唯一 id（生成的 id 形如 f-N）
name = "web"            # 显示名称（列表展示）
host_id = "alpha"       # 引用的主机 id（必须存在；规则绑定该主机的已连接会话）
kind = "local"          # local | remote | dynamic
bind_addr = "127.0.0.1"
bind_port = 8080        # 1..=65535
target_host = "10.0.0.5" # local/remote 必填；dynamic 忽略
target_port = 80        # local/remote 必填（1..=65535）；dynamic 忽略
auto_start = false      # 该主机会话 Connected 时自动启动
```

校验：id 非空且唯一；`host_id` 必须存在；`bind_addr`/`target_host`（local/remote）非空；
端口（绑定端口与 local/remote 目标端口）必须在 `1..=65535`；Dynamic 不需要目标地址/端口。
`forwards.toml` **绝不保存任何密码或 SOCKS5 认证信息**。

**类型与限制**：

* **Local（`-L`）**：监听 `bind_addr:bind_port`，每个本地连接通过 `direct-tcpip` 通道连 `target_host:target_port` 并双向复制；每连接独立任务，停止时立即取消监听并断开连接。
* **Dynamic（`-D`）**：同上 + 内置 **SOCKS5 服务端，仅支持无认证方法 `0x00`**。greeting 未包含 `0x00` 时回 `0xFF` 并关闭；`CONNECT` 支持 IPv4 / 域名 / IPv6，经 `direct-tcpip` 转发；`BIND` / `UDP ASSOCIATE` 等回 `0x07`（不支持的命令），不支持的地址类型回 `0x08`，连接失败按原因回 `0x01`–`0x05` 等失败码。
* **Remote（`-R`）**：向远端请求 `tcpip-forward(bind_addr, bind_port)`；固定端口成功返回 0，端口 0 由远端分配并记录实际端口（规则文件校验仍要求 `1..=65535`，端口 0 由引擎与 CLI `forward -R` 支持、由远端分配）。`ClientHandler` 在 `server_channel_open_forwarded_tcpip` 中按当前 `session_id + 监听端口 + 地址` 查注册表：匹配则接受通道并连接到客户端侧 `target_host:target_port`，无匹配则拒绝（`AdministrativelyProhibited`）。停止时 `cancel_tcpip_forward` 并移除注册项。
  * 地址匹配：`connected_port` 必须等于监听端口；`connected_address` 为空串、`0.0.0.0` 或 `::` 视为通配，其余进行**精确字符串比较**（`127.0.0.1` 与 `localhost` **不互认**）。
* **规则绑定会话**：启动时选择“当前活动且 Connected 且匹配 `host_id` 的会话”，否则该 `host_id` 的第一条 Connected 会话；没有已连接会话时状态栏提示“请先连接主机（…）”。
* **生命周期**：同一规则同一时刻只允许一个实例；会话断开（`X`/网络断开/重连带延迟）、关闭（`w`）或退出程序时自动停止关联规则（退出时 best-effort `cancel_tcpip_forward`）；重连（自动重连或手动 `R`）后新会话 Connected 时，自动重启 `auto_start` 规则或重连前正在运行的规则，端口占用/启动失败时规则置错误态并显示中文原因。启动失败（端口占用、远端拒绝）保持非运行态并显示错误原因。
* **错误限流**：每连接错误计入 `ForwardStats`（错误计数 + 最后错误），日志按 1 秒节流，避免刷屏。

#### SFTP 浏览器与传输（R5）

* **每会话运行时**：`App` 为每个 `SessionId` 保存独立的 `SftpRuntime`（连接、cwd、条目、选中、过滤、隐藏文件开关、传输队列与活动传输）。
  切换会话不会销毁其他会话的 SFTP 状态或正在进行的传输；SFTP 面板只渲染当前活动会话的运行时，非 Connected 会话隐藏面板并显示不可用状态（状态栏目录 `-`）。
  关闭会话（`w` / `✕` / 菜单）或退出程序时异步停止对应运行时、取消传输并清理临时文件；`X` 断开或重连（自动 / 手动 `R`）前停止旧运行时，
  重连成功且此前 SFTP 打开时按**原 cwd** 重新列目录（原 cwd 不可用则回退主目录并提示）。按 `s` 隐藏面板只隐藏，不销毁运行时与传输；再次按 `s` 复用。
* **并发与队列**：SFTP 会话以 `Arc<SftpSession>` 共享（方法均为 `&self`），目录操作/刷新/列表可并发；每个会话的传输队列**串行执行**（一次只预扫描/执行一个任务），
  完成后自动推进下一个，取消当前任务后同样推进。列表/操作/传输事件携带 `session_id + sftp_generation + task_id`，旧 generation 的事件被丢弃；
  `busy` 由待处理操作、扫描、待确认、活动传输与重建状态统一派生并在完成/失败/取消后复位。
* **进度显示**：SFTP 面板底部显示活动传输方向、文件名、当前文件序号（多文件时 `[i/n]`）、已完成/总字节与百分比，并附 `Esc 取消`（长行在面板底部保留）；
  多任务排队时显示队列数量；预扫描显示「正在扫描传输目标…」，等待覆盖确认显示「等待覆盖确认…」。完成/失败/取消消息为中文并保留在面板消息行与状态栏，扫描失败前缀「传输失败：」。
* **Esc 取消**：仅当**焦点在 SFTP 且存在活动传输**时，命令模式 `Esc` 触发取消（不向远端发送 ESC）；SFTP 焦点但无活动传输保持原行为（发送原始 `0x1b`）；
  终端模式 `Esc` 行为不变。取消流程：向任务发送 `watch` 取消信号（每个 32 KiB 分块读写前用 `select!` 检查）→ 循环结束 → **同一任务内** `timeout(2s, file.close().await)`（消费 `File`）→
  超时/强制由协调者 `AbortHandle` 中止（`File` Drop 走 `close_nowait`）→ 递增 generation、丢弃旧 `Arc<SftpSession>` → 用同一连接重新 `open_sftp` →
  在新会话清理可能残留的临时文件 → 重列 cwd 并推进队列；取消/失败绝不破坏原目标。
* **原子临时文件**：上传先写远端同目录 `.<name>.wtui-tmp.<rand>`，成功后 `posix_rename` 原子替换（`Ok(true)` 原子完成；`Ok(false)` 或报错时回退：目标→备份 `.<name>.wtui-bak.<rand>`、临时→目标、删备份，替换失败回滚备份）；
  下载先写本地同目录 `.<name>.wtui-part.<rand>`（`OpenOptions` 模式 `0600`；若目标已存在则保留其权限，否则 `0600`），完成后本地原子 rename。取消或失败只删除临时文件。
* **递归与限制**：上传/下载目录逐文件使用同一原子规则；**不跟随符号链接**（本地 `symlink_metadata` 跳过非根符号链接，远端 `FileType::Symlink` 跳过，根为符号链接直接报错）；目录深度上限 32 层；
  上传逐级创建远端目录，下载 `create_dir_all`。
* **覆盖确认**：传输前先异步预扫描目标冲突（上传检查远端已存在文件，下载检查本地已存在文件）；有冲突时弹出确认框「覆盖 n 个已存在文件？」并列出冲突文件：
  `Enter`/`y` 覆盖当前，`a` **全部覆盖**（本批记住，后续冲突不再弹窗），`s` **全部跳过**（本批记住，后续跳过已存在文件），`p` 跳过当前，`Esc`/`n` 取消当前任务；
  鼠标按钮「覆盖 / 全部覆盖 / 跳过 / 全部跳过 / 取消」均可点击。切换会话或关闭会话会取消该确认对应任务。重命名目标已存在时也先弹出覆盖确认（覆盖 / 跳过 / 取消）。
* **本地浏览器**（`u` 打开，用于上传）：列出本地 `download_dir`（目录不存在时回退 `$HOME` 并在弹窗提示）；`j`/`k`/`↑`/`↓`/`g`/`G` 导航，`Enter` 进入目录或选择文件上传，
  `Space` 上传当前选中文件/目录（目录递归上传），`Backspace`/`.` 上级，`h` 切换隐藏文件，`/` 过滤，`p` 或点击路径栏编辑绝对路径 / `~` 路径，
  `Esc` 关闭；鼠标支持单击选中、双击进入目录/选择文件、按钮「上传/确定、上级、隐藏文件、关闭」以及可见行映射。符号链接按文件展示但拒绝进入/上传并提示「不跟随符号链接」。
* **统一滚动窗口**：通用 `ScrollWindow` 组件用于 SFTP 文件列表、本地浏览器、侧栏主机列表、凭据管理 / 凭据选择 / 主机凭证选择、跳板机选择、转发主机选择 / 转发管理与帮助弹窗：
  选中项保持可见，标题显示 `[位置/总数]`，鼠标命中矩形按当前可见窗口映射回原始条目下标。

#### 保活、连接超时与自动重连

* **连接超时**：`connect_timeout_secs` 仅作用于 TCP 建连、代理握手与 SSH 握手/认证前的网络阶段，**不限制凭据等待**
  （弹出密码/私钥口令/代理认证框后可以等待任意久，回答后继续）。
* **保活与空闲超时**：见上方配置注释；服务端无响应触发 `KeepaliveTimeout`，关闭保活后 600 秒无任何数据触发
  `InactivityTimeout`；两者与远端关闭/网络错误通过统一断开事件区分，中文状态栏显示原因。
* **自动重连**：`auto_reconnect=true` 且 `auto_reconnect_max_attempts>0` 时，非用户主动（`X`/`w`/退出）、
  且不属于认证失败/主机密钥不一致/代理或配置错误/主动取消的可重试断开，会在 2 秒可取消延迟后以**同一 SessionId、
  attempt+1** 自动重连：进入 `Reconnecting` 状态、清空旧终端并在成功前显示占位、失败重试耗尽后落 `Failed` 并保留
  最后错误。手动 `R` 重置自动重连计数并 attempt+1；`X`/关闭会话/退出不触发自动重连，并取消待执行的延迟任务。
* **凭据复用边界**：自动重连只复用该会话 `SessionCreds` 内存里已有的密码/私钥口令/代理凭据；缺失时重新发出
  `CredentialRequest` 提示用户（密码或私钥口令），**绝不静默读取未选择过的凭据库密码**。重新连接成功后会按需恢复
  SFTP 面板（重连前处于打开状态时按原 cwd 重列，失败回退主目录）并重启之前运行或 `auto_start` 的端口转发规则。


#### 主机分组、标签、收藏与排序（R13）

* **主机编辑器**新增字段「分组」「标签」「收藏」（共 14 个字段）：分组为单个文本；标签为逗号分隔输入，保存时 trim、去空并保序去重；
  收藏字段按 `Enter`/`Space` 切换「是/否」。
* **侧栏显示**：收藏主机名称前显示 `★`，名称后显示 `[分组]` 与 `#标签`；过长行按 Unicode 显示宽度安全截断并加 `…`。
* **排序**：`[general].host_sort` 支持 `manual`（默认，保持配置顺序）、`name`（名称不区分大小写升序）、`recent`（按 `last_connected_at` 降序）；
  无论哪种排序，**收藏主机始终置顶**；排序稳定（同键保持原始顺序）；选中/连接/鼠标命中均按显示顺序映射回真实主机。
  `last_connected_at` 在 SSH 就绪（Ready）时更新并随配置保存，只在 `config.toml` 体现（`0` 不写出）。
* **过滤增强**：`/` 输入以空白分词后按 AND 语义过滤：
  * `group:<值>`：按分组精确匹配（不区分大小写，空值无约束）；
  * `tag:<值>`：匹配任一标签精确相等（不区分大小写，空值无约束）；
  * `is:fav`：仅收藏主机（其它 `is:` 值无匹配，空值无约束）；
  * 普通 token：对名称 / 地址 / 有效用户名 / 备注 / 分组 / 标签做不区分大小写子串匹配；
  * 若输入中**没有任何前缀 token**，保持旧行为：整个 trim 后的字符串做不区分大小写子串匹配（兼容含空格的搜索词）。
  SFTP 过滤规则不变。
* **删除主机联动**：删除主机（确认框会提示将一并删除的转发规则数量）会同时删除 `forwards.toml` 中所有引用该 `host_id` 的规则，
  并停止/清理其运行中的转发与 SFTP 运行期；配置与转发文件分别保存，不会留下悬空规则。

#### 自定义按键绑定与快捷命令片段（R8）

* **按键绑定文件格式**：`[keybindings]` 为 TOML 表，键是稳定英文 intent 名（见 4.9 完整列表，另接受少量别名
  `set_password` / `set_key_passphrase` / `focus_next` / `focus_prev` / `enter_terminal` / `filter`），值是按键语法
  （与回滚键组相同：`<修饰键>+<主键>`，字母区分大小写，如 `quit = "z"`、`toggle_sidebar = "ctrl+b"`）。
  * 仅命令模式的可覆盖 intent 生效（模态框 / 菜单 / 终端模式按键不可覆盖）；
  * 非法 intent、非法键名以及与其他既有绑定/覆盖冲突的条目按配置顺序**忽略**，在启动/保存时于状态栏给出中文错误；
  * 当前不提供按键绑定的图形设置界面，直接编辑 `config.toml` 后重启或保存配置生效；
  * `S` 为默认全局绑定：打开「快捷命令片段」列表（`IntentId::send_snippet`，可覆盖）。
* **快捷命令片段**：`[[snippets]]` 每项包含 `name`（非空且唯一）、`payload`（不能含 NUL）、`send_newline`（默认 true，省略不写出）。
  * 命令模式按 `S` 或菜单 **会话 → 快捷命令片段…** 打开列表（滚动窗口、位置/总数、鼠标点击行/按钮）；
    列表按键：`↑`/`↓` 或 `j`/`k`、`g`/`G` 选择，`Enter` 或「发送」发送到当前活动且 Connected 的会话，`a` 新建，`e` 编辑，`d` 删除，`Esc`/`q` 关闭；
    无已连接会话时状态栏提示「请先连接到一个主机」并保留列表。
  * 编辑弹窗字段：名称、内容、发送回车（`↑`/`↓`/`Tab`/`Shift+Tab` 选字段，`Enter` 开始编辑或切换开关，`Ctrl+S` 保存，`Esc` 结束编辑/返回列表）；
    新建/保存时校验名称非空唯一与 NUL，失败保留弹窗并显示中文错误；保存/删除后写回 `config.toml`（失败回滚内存列表）。
  * 发送编码：远端开启 bracketed paste（`DECSET 2004`）时先发送 `bracketed_paste(payload)`，若 `send_newline` 再单独发送 `\r`；
    未开启时发送 `payload`（若 `send_newline` 追加 `\r`）。片段为纯文本，不经过 shell。

### 按键配置语法

`scrollback_keys` / `scroll_line_keys` 都用同一套语法：

```
<修饰键>+<主键>
```

* 修饰键：`ctrl` / `control`、`alt` / `opt` / `option`、`shift`、`super` / `cmd` / `command` / `meta`，可组合；**修饰键名不区分大小写**（`CTRL` 与 `ctrl` 等价）；
* 主键：单个字母（`u`）、`space`、或功能键名（`up` `down` `left` `right` `home` `end` `pgup` `pgdn` `enter` `tab` `esc` `backspace` `insert` `delete` `f1`–`f12`）；
* **字母按键区分大小写**（有意变更）：大写写法（`R`、`shift+r`，两者规范化为同一个大写 chord）只匹配“大写语义事件”
  （`Char('A'..='Z')` 或小写字母 + SHIFT）；小写写法（`r`）只匹配小写且不带 SHIFT 的按键。例如 `"ctrl+r"` 与 `"CTRL+R"` 现在是不同的键；
* 非字母按键（符号、数字、功能键）按最终字符/KeyCode 精确比较并忽略 SHIFT 位（如 `?` 命中带 Shift 上报的 `?`），
  除 Shift 外的 Ctrl/Alt/Super 修饰键仍精确相等；
* 旧配置里的 `scrollback_keys` / `scroll_line_keys` 如有大写字母，现在按 **Shift+该字母（大写）** 解释；默认键组均为小写不受影响。

配置非法时**回退到默认值**，并在状态栏给出明确的错误提示，不会导致程序无法启动；
回滚键组里非法的条目会被跳过，其余条目照常生效。

> **从旧版本升级**：原来的 `[general] leader = "..."` 前缀键配置已移除；
> 旧配置里即使仍有 `leader = ...` 也会被忽略、不会导致加载失败，保存配置后该字段不再写出。
> 所有全局功能现在是命令模式下的**单键**（见 4.1）。

### 凭据库

* 首次启动会提示 **设置主密码**（直接回车 = 不启用凭据库）。
* 凭证条目以 JSON 明文（`{"entries": {"<id>": {"name": "...", "username": "...", "password": "...", ...}}}`）
  整体加密后落盘，明文只存在于内存，密码/口令在 `Drop` 时 `zeroize`。
* 之后每次启动都会提示 **主密码** 解锁；主密码错误会明确报错，不会崩溃。
* 文件格式：`magic("WTV1") | 版本 | Argon2id 参数 | salt(16B) | nonce(12B) | ChaCha20-Poly1305 密文`。
* KDF：**Argon2id**（m=19 MiB, t=2, p=1）→ 32 字节密钥；AEAD：**ChaCha20-Poly1305**。
* 密钥与明文凭据在内存里 `zeroize`，**任何日志、报错、git 历史里都不会出现密码**；界面上的密码/口令输入框一律以 `*` 掩码显示。

#### 凭据与配置维护（R7）

* **主机密钥变更确认（R7.1）**：连接时若主机密钥与 `[known_hosts]` 不一致（目标主机或跳板机），连接失败并弹出
  「主机密钥变更确认」模态框，显示角色/名称、`host:port`、旧指纹与新指纹，并警告可能遭到中间人攻击。
  * `Enter`/`y` 或「信任」：先校验 `known_hosts` 当前值仍等于展示的旧指纹（否则提示记录已过期并拒绝），更新指纹并保存配置，
    随后自动以新 attempt 重连该会话一次；同一 SessionId 若再次不匹配不再重复弹出，只报错失败；
  * `Esc`/`n` 或「取消」：保持失败状态并提示已取消信任；
  * 多个不匹配请求通过队列逐个显示；会话已关闭/尝试过期时自动丢弃；`known_hosts` 保存失败会回滚内存修改。
* **修改主密码（R7.2）**：菜单 **主机 → 修改主密码…**（需凭据库已启用且未锁定）打开模态框，输入旧主密码、新主密码、确认新密码
  （三字段均以 `*` 掩码）。校验旧密码正确、新密码非空且两次一致；成功后用新随机 salt 和 Argon2id 重新派生密钥并重加密 `vault.bin`：
  同目录 0600 临时文件写入并 fsync → 旧文件备份 `<vault>.bak`（0600）→ 原子 rename → 失败清理临时文件并保留原文件；
  内存中旧密钥 `zeroize`。`--no-vault` 或凭据库未启用时状态栏提示且不打开。
* **空闲自动锁定（R7.3）**：`general.vault_auto_lock_secs > 0`（≤86400）时，任意键、鼠标事件或粘贴都会刷新最后活动时间；
  主循环检查超时后锁定：清空内存 vault 解密条目与所有会话 `SessionCreds`，关闭凭据管理/编辑/选择与修改主密码等敏感模态框，
  正在等待的协议认证/代理认证/手动密码请求重新排队；已建立的 SSH 会话**保持连接**，但锁定时不显示新的凭据弹窗；
  显示「凭据库已锁定」模态框要求输入主密码解锁（`Enter` 或「解锁」；密码错误明确报错；`Esc` 不绕过），
  解锁后恢复之前无关的模态框并继续显示排队凭据请求。锁定期间打开凭据管理/导出/导入/修改主密码等会在状态栏提示先解锁。
  锁定后重连/新认证需要重新选择凭据（不会静默复用已清除的内存秘密）。
* **加密导出 / 导入（R7.4）**：菜单 **主机 → 导出配置… / 导入配置…**。
  * 导出容器格式 `WTEX1`：magic `WTEX1` | 版本 | Argon2id 参数（`m/t/p`）| 随机 salt | nonce | ChaCha20-Poly1305 密文；
    内层为 JSON（配置、凭据、转发规则），**凭据明文只存在于外层 AEAD 内与已解锁内存中**，不写明文临时文件。
    默认建议路径为配置目录下 `wtui-export.wtex`；导出密码非空且两次一致（输入掩码、内存 `Zeroizing<String>`）。
    目标已存在先弹覆盖确认；写入 0600 临时文件 + fsync + 备份 `.bak` + 原子 rename（失败清理临时文件）。
    未启用凭据库/`--no-vault` 时明确提示仅导出配置与转发规则（不含凭据）。
  * 导入：读取并解密（消费端限制包大小 ≤16 MiB、Argon2id 参数上限 `m≤256MiB`、`t≤10`、`p≤4`、magic 校验），
    若包内含凭据则本地必须已启用并解锁凭据库，否则中止；随后生成合并计划并弹出确认框汇总（凭据新增/覆盖/重命名、主机新增/覆盖、
    转发新增/覆盖/跳过、known_hosts 新增/覆盖、general 字段变化与安全相关字段、keybindings/snippets 整体替换、悬空引用清理列表）。
    确认后对 `config.toml`（以及有凭据变化时的 `vault.bin`、`forwards.toml`）执行多文件原子提交：0600 临时文件 + fsync、
    旧文件备份 `.bak`、逐个 rename，任一步失败回滚已替换文件并清理临时文件；成功后应用合并结果到运行期。
  * 合并规则：凭据按 id 新增或覆盖；导入凭据名称与本地其它 id 重名时自动改名为 `原名 (imported N)`；
    主机按 id 新增或覆盖并清理悬空的 `credential_ref`/`key_passphrase_ref`/`proxy_auth_ref`；无效/循环/缺失的 `proxy_jump` 清理并报告；
    `proxy_url` 重新校验（含 userinfo 直接拒绝导入该主机）；转发按规则 id 合并，引用不存在 `host_id` 的规则跳过并报告；
    `known_hosts` 冲突以导入值覆盖并计数；`[keybindings]` 与 `[[snippets]]` 整体替换；general 逐字段覆盖并报告安全相关字段变化。

---

## 2.5 CLI 非交互模式（R9）

不给出子命令时 `wtui` 保持现有 TUI 行为不变；给出以下子命令之一时进入非交互模式（不启动 crossterm / 事件循环，无 TTY 不会挂起等待秘密输入）。
全局选项 `--config --vault --no-vault --verbose --password-stdin --proxy <url>` 可置于子命令前后。

### 2.5.1 子命令

#### `wtui hosts list`

每行一台主机，制表符分隔：`id<TAB>name<TAB>host:port<TAB>user<TAB>认证方式`（认证方式为 `密码` / `私钥` / `私钥/密码`）。
**不解锁凭据库**（无需主密码，`WTUI_MASTER_PASSWORD` 设置错误也不影响），不输出任何秘密；成功退出码 0，配置读取/校验错误 125。

#### `wtui exec <host> [--timeout <secs>] [--request-pty] [--identity <path>] [--] <command...>`

* `<host>` 依次匹配主机 `id`、唯一 `name` 或 `host` 地址；找不到或匹配到多台时报错 125。
* `command...` 各参数以**单个空格**拼接为一条远端命令字符串。**引号不会自动保留**：需要 shell 语法或引号时，
  请把整条命令作为单个参数传入，例如 `wtui exec web -- "bash -lc 'cd /tmp && ls -l'"`。
* 默认**不申请 PTY**：远端 `Data` 写 stdout，`ExtendedData`（`ext=1` 为 stderr；其他 `ext` 同样写入 stderr 并注明）写 stderr；
  远端 `ExitStatus` 原样作为退出码透传（0..=255）。
* `--request-pty`：申请 PTY（80×24），远端把 stderr 合并到 stdout 输出。
* 收到远端 `ExitSignal` 时映射为 `128+signal`（已知信号名：HUP=1、INT=2、QUIT=3、ILL=4、ABRT=6、FPE=8、KILL=9、USR1=10、
  SEGV=11、PIPE=13、ALRM=14、TERM=15，以及 USR2/CHLD/CONT/STOP/TSTP/WINCH/SYS 等常见 `Custom` 名称）；
  未知信号名或通道关闭时没有任何退出状态 → 255。
* `--timeout <secs>`：覆盖连接与远端执行的总超时，超时退出码 124（本地错误 stderr 以 `wtui: ` 开头）。
* `--identity <path>`：覆盖目标主机私钥路径并优先尝试密钥认证（原认证为密码时仍可在密钥失败后回退绑定密码）。
* 连接 / 认证 / 用法 / 配置错误退出码 125；stderr 本地错误统一前缀 `wtui: `（中文说明）。

#### `wtui cp [--force] <host>:<remote> <local>` / `wtui cp [--force] <local> <host>:<remote>`

* 复用 SFTP/传输引擎：临时文件原子替换（远端 `posix_rename` 优先/备份回退；本地同目录临时文件 + rename）、
  目录递归（不跟随符号链接、深度上限 32）、32 KiB 分块。
* 文件目标为精确路径；若远端/本地目标是已存在目录或以 `/` 结尾则放入该目录（按源 basename）。
  目录源复制到不存在的目标目录时，目标目录成为复制根；复制到已存在目录时在其下创建源目录名（与 `scp -r`/`cp -r` 习惯一致）。
* 进度（`wtui: 上传/下载 文件 ...%`）与完成/错误信息都写 **stderr**；stdout 不输出内容。
* 目标已存在且未指定 `--force` → 退出码 125 且不改动目标；`--force` 时通过原子临时文件覆盖，不残留 `.wtui-*` 临时/备份文件。
* 相对远端路径相对远端家目录解析；连接/认证/SFTP 错误退出码 125。

#### `wtui forward <host> -L [bind:]port:target_host:target_port` / `-D [bind:]port` / `-R [bind:]port:target_host:target_port`

* 复用 `forward.rs` 引擎；前台运行，stderr 打印监听状态（本地/动态 SOCKS5/远端，含实际绑定端口）。
* `bind` 省略时默认 `127.0.0.1`；`-L`/`-D` 绑定端口需为 1–65535；`-R` 允许 `port=0` 由远端分配并打印实际端口。
* 收到 Ctrl+C（`tokio::signal::ctrl_c`）后停止本地监听并 best-effort 调用 `cancel_tcpip_forward`，
  等待任务有界（3 秒超时）退出，退出码 0。
* 连接/认证/启动/绑定/参数错误退出码 125；绑定失败时错误信息含占用/绑定原因。

#### `wtui import windterm <dir-or-file> [--dry-run]`

* 接受 WindTerm 会话目录（解析 `<dir>/profiles/*/terminal/user.sessions`，也支持 `<dir>/user.sessions`）或直接文件路径；
  容错解析与 16 MiB 输入上限复用 `src/windterm.rs`（支持 JSON 数组及嵌套结构）。
* **兼容 WindTerm 前缀字段**（`session.`/`ssh.` 前缀，大小写不敏感）：`session.target`（优先于其它 host 别名，也可用 `session.host`/`session.hostname`）→ host、`session.port` → port、`session.label`/`session.name` → name、`session.protocol` → protocol、`ssh.user`/`ssh.username` → username、`ssh.authType` → authType、`ssh.privateKey`/`ssh.privateKeyPath`/`ssh.identityFile` → 私钥路径；同时保留既有扁平 key 行为。
* **仅导入 `protocol` 为 SSH 的会话**（大小写不敏感）；缺失 protocol 时按既有逻辑视为候选，显式 `Shell`/其它非 SSH 值静默跳过并计入摘要「跳过非 SSH 协议 N 台」（不产生大量警告）。
* **只导入主机**（name/host/port/user/认证方式/私钥路径），**不导入或解密任何密码/口令/加密字段**；
  检测到敏感字段仅计数并输出「请绑定 wtui 凭证」提示，警告/摘要/配置中不含敏感原文。
* 按 host+port+user 去重（不覆盖已有主机，新主机 id 形如 `windterm-<纳秒>-<序号>`）；解析阶段的文件内重复会话与导入阶段的重复候选均计入摘要「跳过已存在/重复 N 台」（与已存在配置重复共用该计数，不重复计数）；`--dry-run` 只打印摘要不写盘；
  非 dry-run 且有新增时原子保存配置（0600）；配置读取/校验错误 125。
* 不需要解锁凭据库。

### 2.5.2 凭据与解锁契约（§7.6）

* **延迟解锁**：只有真正需要主机绑定凭据（`credential_ref` / `key_passphrase_ref` / 代理 `proxy_auth_ref` 或 `general.ssh_proxy_auth_ref`）的
  `exec` / `cp` / `forward` 才解锁 `vault.bin`；`hosts list` 与 `import windterm` 完全不解锁。
* **主密码来源优先级**：
  1. 环境变量 `WTUI_MASTER_PASSWORD`；
  2. `--password-stdin`：从标准输入读取**第一行**（仅用于主密码，后续行忽略）；
  3. TTY 关闭回显交互提示（提示写 stderr）；
  4. 均不可用（无 TTY 且未设置前两者）→ 错误退出码 125，不挂起。
  绝不接受 argv 明文密码。`--no-vault` 下需要凭据时直接报错 125。
* **代理密码独立来源**：主机/全局 `proxy_auth_ref` 优先；否则读取 `WTUI_PROXY_USER` / `WTUI_PROXY_PASSWORD` 环境变量，
  或（TTY 下）同时提示输入代理用户名与密码；均缺失且代理要求认证 → 退出码 125。代理凭据不写入配置/日志/stdout/stderr。
* **`--proxy <url>`**：仅作用于直接拨号的那一跳，优先级 `--proxy` > 该跳主机 `proxy_url` > `general.ssh_proxy` > 直连；
  有 ProxyJump 时 `--proxy` 覆盖**跳板机**代理，目标 `proxy_url` 不使用（目标经跳板机直连）；
  任何含 `@`/userinfo 的代理 URL 在连接前报错 125 且不回显原文/秘密。
* **认证来源**：仅使用主机绑定凭证（`credential_ref` 提供密码，`key_passphrase_ref` 提供私钥口令，绑定凭证的 `username` 非空时优先）
  或私钥（`--identity <path>` 覆盖私钥路径并优先 key）。
  * `KeyOrPassword`：先尝试密钥（含已绑定口令），失败后再尝试绑定密码（若有）；
  * 密码认证缺少含密码的 `credential_ref` → 125 并提示在 wtui 中为主机绑定凭证（**不提供 `--ask-pass`**）；
  * 私钥带口令但没有 `key_passphrase_ref` 口令来源（且无法取得口令）→ 125 中文错误，不挂起；
  * CLI 不会交互提示 SSH 密码/私钥口令，也不会读取未绑定到主机的凭据。
* **秘密不落日志/stderr/测试快照**：所有 CLI 错误/摘要/进度文本均不含密码、口令、主密码、代理认证或含 userinfo 的 URL；
  测试使用一次性随机密码与临时目录，不写真实 `~/.config`。

### 2.5.3 退出码契约

| 退出码 | 含义 | 说明 |
| --- | --- | --- |
| `0..=255` | 远端命令退出码 / 成功 | `exec` 将远端 `ExitStatus` 原样透传；`cp`/`forward`/`import`/`hosts list` 成功为 0 |
| `125` | 本地错误 | 用法/参数解析、配置读写与校验、认证、连接前/连接失败、主机匹配不唯一、代理配置、目标已存在（无 `--force`）、转发启动/绑定失败；stderr 以 `wtui: ` 开头 |
| `124` | 本地超时 | `exec --timeout` 到期；stderr 以 `wtui: ` 开头（若远端恰好返回 124，则无 `wtui: ` 前缀，含义按 stderr 区分） |
| `128+signal` | 远端被信号终止 | 已知信号名（HUP=1、INT=2、QUIT=3、ILL=4、ABRT=6、FPE=8、KILL=9、USR1=10、SEGV=11、PIPE=13、ALRM=14、TERM=15 及常见 `Custom` 名称） |
| `255` | 远端未知信号 / 无退出状态 | 例如通道关闭前既无 `ExitStatus` 也无已知 `ExitSignal` |

> 远端恰好返回 124 或 125 时与本地退出码同值；stderr 是否带 `wtui: ` 本地错误前缀是区分依据（README 与实现一致）。
> `--help` / `-V` 正常退出 0；参数解析错误映射为 125 并以 `wtui: ` 开头。

> CLI 限制：`exec`/`cp`/`forward` 会使用 `[known_hosts]` 中已有指纹校验主机密钥（不一致拒绝并返回 125）；
> 首次连接 TOFU 接受指纹但 CLI 不写回 `config.toml`（仅 `import windterm` 保存配置），如需持久化指纹请先通过 TUI 连接一次或手动编辑；
> `exec` 不转发 stdin、不提供 `--ask-pass`；`cp` 不支持断点续传/并行传输；`forward` 仅前台运行，Dynamic SOCKS5 仅无认证。

---

## 3. 界面说明

| 区域 | 说明 |
| --- | --- |
| 顶部菜单条 | 屏幕顶部 1 行可点击菜单：**会话 / 主机 / 视图 / 帮助 / 转发**。单击展开下拉菜单（覆盖层，不破坏底层内容），支持方向键 + Enter 与 Esc 关闭 |
| 工作区栏 | 位于菜单条下方（`workspace_bar=true`；总高度过小时让位主体）。每个 chip 为 `编号[:名称]`，活动 chip 高亮；非活动工作区存在活动连接（Connected/Authenticating/Reconnecting）时名称前显示 `● `，未读标记因无事件源暂未定义。单击切换，右键 / Ctrl+左键打开「重命名工作区 / 关闭工作区」菜单；宽度不足时省略后续 chip，命中矩形随帧重算 |
| 会话栏 | 位于顶部菜单条下方 1 行（`session_bar=true` 且至少 1 条会话记录才显示；总高度 < 8 行时自动隐藏）。每条记录一个 chip `[编号] 名称 状态符号 ✕`，按状态显示不同颜色与符号（Pending `◌` 黄 / Authenticating `…` 蓝 / Connected `●` 绿 / Reconnecting `↻` 品红 / Disconnected `○` 灰 / Failed `!` 红），当前活动 chip 高亮；宽度不足时优先保证活动 chip 可见，其余截断为 `…` 或省略。单击 chip 切换会话，单击 `✕` 或右键“关闭会话”等价于 `w`；命中矩形记录在 `Layout.session_chips`（含 chip 主体与 `✕`），resize 后重算 |
| 主区域 | 当前会话的终端。渲染远端输出（含 16/256/truecolor、粗体/斜体/下划线/反色、宽字符、alt screen、光标形状）。切换记录时显示对应记录的终端内容或状态占位（连接中/等待认证/重连中/已断开/失败）；认证失败且终端为空的占位页中，`p` 恢复行与 `R` 重试行均可鼠标点击，分别等效键盘 `p`（重输/换凭证）与 `R`（重连）。支持**鼠标拖选 / 双击选词 / 中键粘贴**（选区高亮、拖到上下边缘自动滚动；Esc 取消拖选） |
| 右侧侧栏 | 主机列表。`●` 表示该主机已有活动会话。命令模式按 `b` 折叠/展开；获得焦点时标题显示 `▶ 主机` 且边框高亮；**右键 / Ctrl+左键**打开上下文菜单；长列表使用滚动窗口并在标题显示 `[位置/总数]`；按 `/` 过滤时标题显示 `过滤: 词 (匹配数/总数)`，无匹配显示“无匹配项” |
| SFTP 面板 | 位于终端区下方，命令模式按 `s` 开关。**仅当前活动会话处于 Live（Connected）时可用**；切到非 Live 会话时隐藏并禁用（`s` 略暗、焦点收回终端），但**保留各会话独立 runtime** 供切回或重连恢复。与终端**复用同一条 SSH 连接**（另开 `sftp` 子系统通道）；获得焦点时标题显示 `▶ SFTP` 且边框高亮，标题包含 `[位置/总数]` 与过滤计数；列表使用滚动窗口；行上**右键 / Ctrl+左键**打开上下文菜单；顶部消息行显示最近操作/错误，底部进度行显示活动传输进度/队列与 `Esc 取消` |
| 动态快捷键提示栏（key bar） | 位于状态栏上方 1 行，由单一的 `Line` / `Paragraph` 整行绘制并统一背景色 `Rgb(30,30,38)`（略亮于状态栏的同色系）。内容来自**单一按键绑定表**，随上下文动态变化：命令模式按焦点（终端 / 侧栏 / SFTP）、终端模式（Esc / 回滚键 / 复制粘贴）、过滤输入、菜单、各类模态框；不可用项（如无活动会话时的 `R`/`X`）略暗显示；宽度 ≤80 列只保留高优先级项；81–120 列隐藏 priority 3 的低优先级项（如 g/G）以容纳 f/o/? 等；任意宽度超出时按 Unicode 显示宽度截断并加 `…` |
| 状态栏 | **当前活动会话**的主机 / 连接状态 / SFTP 当前目录（仅当面板属于活动 Live 会话，否则 `-`）/ **焦点面板**（容器焦点时显示 `终端(容器)`）/ **键盘模式（命令 / 终端）** / 最大化时追加醒目的 ` ZOOM ` 标记 / 最近一条消息 / 快捷键提示（`?=帮助 b=侧栏 s=SFTP q=退出`）。整条状态栏由同一个 `Line` / `Paragraph` 一次绘制：固定字段与最近消息在左，右侧快捷键提示用填充空格顶到最右，整行统一背景色 `Rgb(24,24,24)` 连续填满（无分块、无缺口、不换行不溢出）。临时消息会自动过期消失（Info/Success 约 4 秒，Error 约 8 秒），重复触发只重新计时；宽度 >90 列才显示右侧提示（空间足够用完整提示，否则退化为 `?=帮助`），消息按剩余 Unicode 显示宽度截断并加 `…` |
| 模态框 | 主密码、密码选择列表、**凭证管理 / 凭证编辑 / 主机凭证选择**、主机编辑、确认框、文本输入、**端口转发管理 / 转发规则编辑 / 转发主机选择**、**覆盖确认**、**本地浏览器**、帮助（可滚动并显示位置）；长列表统一使用滚动窗口并显示 `[位置/总数]`；按钮与可见行可左键点击，弹窗内右键按 Esc 语义取消，滚轮移动列表/字段或滚动帮助，`TextInput`/`MasterPassword` 支持键盘光标与点击定位（见 4.5/4.8）。点击框外默认不关闭也不穿透，`modal_click_outside_closes=true` 时非受保护弹窗按 Esc 取消 |

**界面行数说明**：正常尺寸（宽 ≥10、高 ≥3）屏幕自上而下为 **顶部菜单条 1 行 +（会话栏 1 行，显示时）+ 主体区域 + 动态快捷键提示栏 1 行 + 状态栏 1 行**，
即底部固定占用 2 行；会话栏显示时主体高度 = 总行数 − 4，否则为总行数 − 3（菜单 1 + 提示栏 1 + 状态栏 1）。终端、侧栏、SFTP 均绘制在主体区域内，
SFTP 在主体内占下方约 1/3，因此不会被提示栏或状态栏遮挡；鼠标命中矩形（`Layout.terminal/sidebar/sftp/host_rows/sftp_rows`）
按同一布局每帧计算，resize 后自动重算。

---

## 4. 按键说明

### 4.1 命令模式单键总览

不再有前缀键 / leader 机制：原来的全局快捷键全部改为**命令模式（Command mode）单键**，
无需任何修饰键，也不需要先按前缀。命令模式下带 `Ctrl` / `Alt` / `Cmd` 的组合键会被忽略
（复制/粘贴除外）；**终端模式下的单键字母会作为输入发给远端**，所以下列命令单键只在命令模式生效。
原来的 `Ctrl+O` 不再被拦截：命令模式忽略，终端模式作为普通 `Ctrl+O`（`0x0f`）发给远端。

**全局单键（命令模式，任意焦点都可用）**

| 按键 | 功能 |
| --- | --- |
| `?` | 显示帮助 |
| `f` | 焦点在终端时打开**回滚搜索**（底部搜索栏；SFTP 焦点下 `f` 仍是刷新） |
| `o` | 命令模式**打开当前视口 URL**：1 个直接打开，多个弹出列表选择（任意焦点可用；见 4.8 / 7） |
| `S` | 打开**快捷命令片段**列表（R8；`Enter` 发送到当前已连接会话；见 4.5） |
| `q` | 退出程序（存在活动 / 连接中 / 待认证会话时先弹出确认框，见 4.9） |
| `b` | 显示 / 隐藏主机侧栏 |
| `s` | 显示 / 隐藏 SFTP 浏览器 |
| `R` | 重连当前会话（对已断开 / 失败记录新建 attempt 并清空终端） |
| `X` | 断开当前会话（保留记录与只读终端内容，状态栏显示断开原因） |
| `w` | 关闭当前会话：`Pending / Authenticating / Connected / Reconnecting` 先弹出确认框，`Failed / Disconnected` 直接移除；停止关联转发与 SFTP runtime（取消传输/清理临时文件/保留断点信息不残留）、丢弃凭据请求、移除记录与终端并校正活动会话 |
| `I` | 导入 `~/.ssh/config`（成功后保存配置） |
| `C` | 打开**凭证管理**（新建 / 编辑 / 重命名 / 删除凭证） |
| `[` / `]` | 循环切换到上一个 / 下一个会话记录 |
| `1`–`9` | 直接切到第 N 条会话记录（超出记录数时状态栏提示；终端模式下数字照常发给远端） |
| `Esc` | 向当前会话发送原始 ESC 字节 `0x1b` |
| `Tab` / `Shift+Tab`、`h` / `l`、`←` / `→` | 在所有可见面板间切换焦点（隐藏面板跳过） |
| `i` / `Enter` | 进入终端模式（`Enter` 的含义随焦点而定，见 4.2） |
| `Ctrl+Shift+C/V`、平台 Super 键 `Super+C/V`（macOS `Cmd+C/V`、Linux `Super+C/V`） | 复制 / 粘贴（命令模式与终端模式都可用） |

**侧栏焦点单键（命令模式，焦点在侧栏）**

| 按键 | 功能 |
| --- | --- |
| `j` / `k` 或 `↑` / `↓` | 上下移动选中主机 |
| `g` / `G` | 跳到首 / 尾 |
| `Enter` | 连接选中主机并进入终端模式 |
| `a` | 新建主机 |
| `e` | 编辑当前选中的主机 |
| `d` | 删除当前选中的主机（带确认框） |
| `p` | 打开当前主机绑定凭证的编辑框（未绑定则**新建命名凭证**并绑定；密码掩码输入，不再写 host_id 旧式条目） |
| `P` | 设置当前主机的**私钥口令**（写入绑定凭证 / 新命名条目或旧 ref 条目，密码掩码输入） |
| `/` | 开启列表过滤输入（见 4.9） |
| `l` / `→` / `Tab` / `Shift+Tab` | 切换离开侧栏 |

> **键位归属说明**：同名键在不同焦点下语义不同，程序按当前焦点路由，不会互相抢占：
> 侧栏焦点下 `a`/`e`/`d`/`p`/`P` 是主机管理；SFTP 焦点下沿用原有 `u` `d` `n` `r` `x` `h` `f`
> 等（`d` 仍是下载、`x` 仍是删除远端文件、`h` 仍是隐藏文件开关、`r` 仍是重命名）；
> 在其它焦点下 `a`/`e`/`p`/`P` 不触发主机管理动作，SFTP 焦点下 `p`/`P` 也不触发密码设置。
> 全局的 `R`、`X`、`I`、`C` 用大写，避免与 SFTP 的小写 `r`（重命名）、`x`（删除）等冲突。
> 旧的按 host_id 存放的凭据条目仍可读、可用、可原地编辑。

**发给远端的真实按键**

* **真实 Tab**：在**终端模式**下直接按 `Tab` 就会把真实 `\t` 发给远端；命令模式下 `Tab` 用于切换焦点。
* **真实 PgUp / PgDn**：
  * 命令模式、终端焦点下，`PgUp` / `PgDn` **直接发给远端**（分别发送 `ESC[5~` / `ESC[6~`）；
    命令模式下的本地翻页用 `j`/`k`（按行）、`g`/`G`（顶/底）与 `Home`/`End`；
  * 终端模式下 `PgUp` / `PgDn` / `Home` 默认属于**本地回滚键**（不发给远端）；
    若远端程序（如 `less`）需要真实 PgUp/PgDn，可以：按 `Esc` 回命令模式再按 `PgUp`/`PgDn`；
    或在 `config.toml` 里把 `send_scrollback_to_remote` 设为 `true`（既本地回滚也发给远端）；
    或把 `pgup`/`pgdn` 从 `scrollback_keys` 里删掉。

### 4.2 Vim 式键盘模式与焦点切换

程序启动后默认处于 **命令模式（Command）**，可按 Vim 习惯导航界面；按 `i`（或终端焦点下 `Enter`）进入
**终端模式（Terminal）** 向远端输入。状态栏始终显示当前 `焦点` 与 `模式（命令 / 终端）`；当前获得焦点的
侧栏 / SFTP 面板标题带 `▶` 标记且边框变黄。

**可见面板与焦点循环**：只有**可见**的面板参与焦点循环（侧栏由 `sidebar_visible` 决定，SFTP 由
`sftp_visible` 决定，终端始终可见）。顺序固定为 **终端 → 侧栏 → SFTP → 终端**，隐藏的面板会被跳过，
不会再出现“有 SFTP 时跳过侧栏”的问题。`h`/`l`、`←`/`→`、`Tab`/`Shift+Tab` 使用同一循环。

#### 命令模式（默认）

按键只做本地界面操作，**不会发给远端**：

| 按键 | 功能 |
| --- | --- |
| `?` `q` `b` `s` `R` `X` `w` `I` `C` `S` | 全局单键：帮助 / 退出 / 侧栏开关 / SFTP 开关（仅活动 Live 可用）/ 重连 / 断开 / 关闭会话 / 导入 `~/.ssh/config` / 凭证管理 / 快捷命令片段 |
| `h` / `←`、`l` / `→` | 在可见面板间移动焦点（上一个 / 下一个；有 SFTP 时也参与循环）。**例外**：SFTP 焦点下 `h` 保留为“隐藏文件开关”，可用 `←` / `Tab` / `Shift+Tab` 离开 SFTP |
| `j` / `k` | 侧栏主机列表、SFTP 列表上下移动选中项；焦点在终端时做本地回滚行（`k` 向上 / `j` 向下） |
| `g` / `G` | 列表跳到顶 / 底；终端焦点时回滚到最早 / 最新输出 |
| `i` | 进入**终端模式**（并把焦点移到终端） |
| `Enter` | 焦点在终端：进入终端模式；焦点在侧栏：连接选中主机并进入终端模式；焦点在 SFTP：进入目录 / 下载 |
| `Esc` | 向当前活动会话发送**原始 ESC 字节 `0x1b`**（方便退出远端 vim 的 insert 等）；**例外**：SFTP 焦点且存在活动传输时取消当前传输；拖选或分割线拖动进行中时取消拖动并消费该键（拖选清空，分割恢复原比例）；无会话且无活动传输时无操作 |
| `[` / `]` | 循环切换到上一个 / 下一个会话记录 |
| `1`–`9` | 直接切到第 N 条会话记录（超出记录数时状态栏提示；终端模式下数字照常发给远端） |
| `Tab` / `Shift+Tab` | 在所有可见面板间正向 / 反向循环焦点（命令模式下 `Tab` 不发给远端） |
| `a` / `e` / `d` / `p` / `P` | 焦点在侧栏时：新增 / 编辑 / 删除主机 / 编辑绑定凭证或新建登录凭证 / 设置私钥口令 |
| `/` | 焦点在侧栏或 SFTP 时开启列表过滤；终端焦点不支持过滤（状态栏短提示，不开启输入） |
| `PgUp` / `PgDn` | 焦点在终端时：把**真实 PgUp/PgDn** 发给远端（本地回滚用 `j`/`k`/`g`/`G`/`Home`/`End`） |
| `f` | 焦点在终端时打开**回滚搜索**（菜单「视图→搜索回滚」同效）；SFTP 焦点下 `f` 仍是刷新 |
| `o` | 命令模式（任意焦点）打开当前视口 URL（1 个直接打开，多个弹出列表选择）；模态/菜单/终端模式下不触发（终端模式 `o` 发给远端） |
| SFTP 快捷键 | 焦点在 SFTP 时保留 `u` `d` `n` `r` `x` `h` `f` `.` `Backspace` `Enter`（见 4.4）；`u` 现在打开本地浏览器，活动传输时 `Esc` 取消传输 |
| 复制 / 粘贴 | `Ctrl+Shift+C/V`、`Cmd+C/V` 在两种模式下都可用 |
| 鼠标 | 菜单条、右键上下文菜单、双击主机连接、终端拖选/双击选词/中键粘贴/边缘自动滚动、滚轮照常工作（见 4.8） |

#### 终端模式（Terminal）

所有按键按原规则编码后发给远端（普通字符、`Ctrl+字母`、`Alt+键`、方向键、功能键、`Tab`、`Backspace` 等）：

| 按键 | 功能 |
| --- | --- |
| 普通字符 / `Ctrl+字母` / `Alt+键` / 方向键 / 功能键 | 按 VT 规则编码发送（方向键遵循远端 application cursor mode；特殊键的 Shift/Ctrl/Alt 用 xterm 修饰序列，AltGr 可打印字符原样发送，见 4.7.1）；数字 `1`–`9`、`w`、`[`/`]` 等也作为普通输入发给远端，不触发命令模式 |
| `Enter` `Tab` `Backspace` `End` `Insert` `Delete` `F1`–`F12` | 编码后发送给远端（**`Tab` 是真实 Tab**，用于 shell 补全等） |
| `Ctrl+O` | 就是普通的 `Ctrl+O`（`0x0f`），原样发给远端（不再是 leader 前缀） |
| `Esc` | **只退出回命令模式，不发给远端**；若拖选或分割线拖动进行中则先取消该拖动并消费，不退出模式 |
| `PgUp` / `PgDn` | **本地回滚查看**（10 行 / 页），默认不发给远端（键组可配置，见 4.6） |
| `Home` | 回滚到最早（100000 行），默认不发给远端 |
| `Alt+↑` / `Alt+↓` | **按行回滚**（MacBook 没有 `PgUp`/`PgDn` 时用），键组可配置 |
| `Ctrl+Shift+C` / 平台 Super+C（macOS `Cmd+C`、Linux `Super+C`） | 复制选区文本到剪贴板 |
| `Ctrl+Shift+V` / 平台 Super+V（macOS `Cmd+V`、Linux `Super+V`） | 从剪贴板粘贴（远端开了 bracketed paste 时带标记） |
| 鼠标 | 左键点击终端区域只更新焦点，**不切换模式**；拖选/双击选词/中键粘贴/上下边缘自动滚动、滚轮回滚照常；双击主机或侧栏 `Enter` 连接后进入终端模式（占位页双击连接，已连接会话同格双击选词） |

> **如何给远端发真正的 ESC？** 终端模式下按 `Esc` 会先退回命令模式（不发送）；再按一次 `Esc`
> 就在命令模式下把原始 `0x1b` 发给远端。也就是“连按两次 Esc”：第一次退出模式，第二次发给远端。
>
> **如何切换会话？** 在命令模式下按 `]`（下一个）或 `[`（上一个）；原来的 `Tab` 已改作焦点循环。
>
> **如何切换焦点？** 在命令模式下按 `h` / `l`、`←` / `→`、`Tab` / `Shift+Tab`。
>
> **如何发送真实 PgUp/PgDn？** 终端模式下它们默认是本地回滚键；按 `Esc` 回命令模式后，
> 终端焦点下直接按 `PgUp`/`PgDn` 会发给远端；或设置 `send_scrollback_to_remote = true`
> （既本地回滚、也发给远端），或把它们从 `scrollback_keys` 里删掉。
>
> **如何发送真实 Tab？** 进入终端模式后直接按 `Tab`；命令模式下的 `Tab` 是切换焦点。

### 4.3 侧栏（命令模式，焦点在侧栏）

`j`/`k` 或 `↑`/`↓` 选择，`g`/`G` 跳到首 / 尾，`Enter` 连接并进入终端模式，`a` 新增，`e` 编辑，
`d` 删除（带确认框），`p` 打开当前主机绑定凭证的编辑框（未绑定则新建命名凭证并绑定），`P` 设置私钥口令；
按 `l` / `→` / `Tab` / `Shift+Tab` 切换离开侧栏。
`p`/`P` 已改为与命名凭证体系协同：**不会再把密码写进以 host_id 为 key 的旧式条目**；旧条目仍可读取和编辑。
侧栏条目显示收藏 `★`、分组 `[分组]` 与标签 `#标签`，收藏置顶并按 `general.host_sort` 排序（见「主机分组、标签、收藏与排序」）。
按 `/` 可过滤主机列表：支持旧式子串匹配（名称 / 地址 / 有效用户名 / 备注 / 分组 / 标签）以及 `group:` / `tag:` / `is:fav` 前缀语法；
过滤/排序后 `j`/`k`/`g`/`G`/`Enter`/`a`/`e`/`d`/`p`/`P` 以及鼠标单击 / 双击 / 右键都作用于当前可见条目；切换到其他焦点不会清空过滤，详见 4.9。

### 4.4 SFTP（命令模式，焦点在 SFTP）

| 按键 | 功能 |
| --- | --- |
| `Enter` | 进入目录 / 下载选中文件 |
| `j` / `k` 或 `↑` / `↓`，`g` / `G` | 上下移动 / 跳首尾（长列表滚动并保持选中项可见） |
| `u` | 打开**本地浏览器**选择本地文件/目录上传（递归目录；详见「SFTP 浏览器与传输（R5）」与 4.5） |
| `d` | 下载选中文件/目录到下载目录（目标已存在时先覆盖确认；目录递归，跳过符号链接） |
| `n` | 新建目录 |
| `r` | 重命名 |
| `x` | 删除（带确认框） |
| `h` | 显示 / 隐藏隐藏文件（保留原有快捷键，因此在 SFTP 中不用 `h` 移动焦点） |
| `f` | 刷新 |
| `.` / `Backspace` | 上一级目录 |
| `/` | 过滤文件列表（不区分大小写匹配文件名；进入目录或刷新后清空过滤，见 4.9） |
| `l` / `→` / `Tab` / `Shift+Tab` | 切换焦点 |
| `Esc` | 无活动传输时发送原始 ESC 给终端；**有活动传输时取消当前传输**（取消流程见「SFTP 浏览器与传输（R5）」） |

### 4.5 模态框

* **通用鼠标 / 光标 / 滚轮规则**：弹窗内右键等价该弹窗的 `Esc`（永不执行确认；`MasterPassword` 等 Esc 被忽略的弹窗右键也忽略，编辑中的表单先结束编辑并保留内容）；左键点击框外默认不关闭也不穿透，`general.modal_click_outside_closes=true` 时非受保护弹窗按 Esc 取消，`Confirm` 点外仅取消不确认，必须输入秘密/密钥的弹窗（`MasterPassword`/`Locked`/`PlaintextVerify`/`HostKeyConfirm`、修改主密码、导出/导入、代理认证、各文本编辑器等）忽略点外；滚轮移动列表选中项、表单当前字段（设置编辑中不移动）或滚动 Help/QuickHelp，无列表弹窗不穿透终端。
* **文本输入光标**：`TextInput` 与 `MasterPassword` 支持 `←`/`→`/`Home`/`End` 按 Unicode 字符移动光标，字符插入到光标处、Backspace 删除光标前字符；点击输入行按显示宽度定位光标（掩码每位按 1 列 `*`），渲染在字符边界显示 `▏`。点击不产生确认；掩码光标绝不显示明文。
* **设置面板**：左键点击分类标签切换；点击未选中设置项先选中，再次点击已选中项按 Enter 语义切换 Bool / 循环 Choice / 进入 Text·Integer 编辑；编辑中点击另一行先提交当前值再选中目标行（校验失败保留编辑与错误）。
* **凭证管理**（全局单键 `C` 或菜单 **主机 → 凭证管理…**）：
  * 列出所有凭证：名称、用户名、密码/口令是否已存（仅显示 `已存***`/`未存`，不显示明文）、被多少台主机引用。
  * 键盘：`↑`/`↓`（或 `j`/`k`）、`g`/`G` 选择，`Enter`/`e` 编辑，`n` 新建，`d` 删除，`Esc` 关闭。
  * 删除：未引用凭证弹出确认（`Enter`/`y` 确认，`Esc`/`n` 取消）；被引用凭证被阻止并显示中文提示与引用台数。
  * 鼠标：单击行选中；按钮「新建 / 编辑 / 删除 / 关闭」以及确认框的「删除 / 取消」均可点击。
* **凭证编辑 / 新建**：字段为 名称、用户名、密码、私钥口令；编辑已有凭证时额外有「清除已存密码」「清除已存口令」开关。
  * 密码与私钥口令输入一律以 `*` 掩码显示，绝不显示明文；编辑时留空表示保持原值，切换清除开关可显式清空。
  * 校验：名称不能为空、用户名不能为空、名称不能与其他凭证重复；失败时保留模态框并显示中文错误。
  * 键盘：`↑`/`↓`/`Tab`/`Shift+Tab` 选字段，`Enter` 进入文本编辑或切换清除开关，`Ctrl+S` 保存，`Esc` 第一次结束字段编辑、第二次返回；
    鼠标：单击字段行选中，点击「保存 / 取消」按钮（保存同样校验）。
* **主机凭证选择**（主机编辑器「凭证」字段按 `Enter` 或鼠标点击打开）：列出已有凭证（`名称（用户名）`）+
  「新建凭证…」+「不使用凭证 / 手动输入」；键盘 `↑`/`↓` + `Enter`，鼠标单击行即确认、或点「取消」返回主机编辑器。
  选择已有凭证会自动同步主机用户名；选「新建凭证…」保存后自动回到主机编辑器并绑定新凭证、填好用户名；
  选「不使用凭证 / 手动输入」清除 `credential_ref`。
* 凭据列表（密码提示）：`↑`/`↓` 选择，`Enter` 确认，`Esc` 取消；**鼠标单击某行即选中并确认发送该凭据**（包括“手动输入密码…”行）。
* **主机编辑 / 新建主机**：
  * `↑`/`↓` 或 `Tab`/`Shift+Tab` 选字段，`Enter` 进入字段编辑（认证方式字段按 `Enter` 循环切换），
    **`Ctrl+S` 在编辑状态和非编辑状态下都能保存**（编辑时不会把 `s` 插入字段），其它 `Ctrl`/`Alt` 组合不会插入字面字符。
  * **`Esc` 语义**：正在编辑字段时，第一次 `Esc` **只结束当前字段编辑并保留刚输入的内容**；再按一次 `Esc`
    （非编辑状态）才取消并关闭模态框。新建主机默认处于名称字段编辑中，所以同样是“第一次 Esc 结束编辑，第二次取消”。
  * **保存校验**：主机地址不能为空、端口必须是 `1..=65535` 的整数；未绑定凭证时用户名不能为空
    （绑定凭证时用户名自动取凭证用户名，主机字段可留空）。校验失败时模态框保持打开，
    在弹窗内以红字显示中文错误（不会静默用默认端口 22 保存错误数据）。新建主机成功后侧栏会自动选中新主机。
  * **凭证字段**（字段 8）：显示当前绑定凭证名称，未绑定显示「（无）」；按 `Enter` 或鼠标点击行打开「主机凭证选择」列表。
  * 编辑已有主机保存时会**保留** `credential_ref` / `key_passphrase_ref`（凭据库引用不会被清空）。
  * **鼠标可单击字段行切换选中，也可点击“保存”/“取消”按钮**（点击“保存”同样会校验，失败时保留弹窗并显示错误；该编辑器字段的字符输入仍用键盘，`TextInput`/`MasterPassword` 的光标定位见上）。
* **端口转发管理**（顶部菜单 **转发 → 端口转发管理…**）：
  * 列表显示：名称、类型（本地 / 远端 / 动态 SOCKS5）、绑定地址→目标（dynamic 显示 `SOCKS5`）、所属主机、状态（停止 / 启动中 / 运行中 (`:实际端口`) / 错误：原因）。
  * 键盘：`↑`/`↓`（或 `j`/`k`）选择，`a` 新建，`e` 编辑，`d` 删除，`Enter` 或 `Space` 启动/停止当前规则，`Esc`/`q` 关闭。
  * 鼠标：单击行选中；按钮「新建 / 编辑 / 删除 / 启停 / 关闭」可点击。
* **转发规则编辑**：字段为 名称、主机（`Enter` 或点击打开主机选择列表）、类型（`Enter` 循环 `本地 → 远端 → 动态 SOCKS5`）、绑定地址、绑定端口、目标地址、目标端口、自动启动（`Enter`/`Space` 切换）。
  * `↑`/`↓`/`Tab`/`Shift+Tab` 选字段，`Enter` 进入编辑/选择/切换，`Ctrl+S` 保存，`Esc` 返回列表；编辑字段时 `Enter`/`Esc` 结束编辑。
  * 校验：主机必选且存在、绑定地址非空、端口必须为 `1..=65535` 的整数；Local/Remote 目标地址非空、目标端口合法；Dynamic 忽略目标；失败时保留模态框并显示中文错误。
  * 主机选择列表：`↑`/`↓`、`Enter` 确认、`Esc` 返回编辑；鼠标单击行即选中返回。
* **本地浏览器**（SFTP 焦点 `u` / 右键「上传（本地文件…）」/ 菜单打开）：
  * 标题显示当前位置与目标远端目录；第 0 行为路径栏（可点击或按 `p` 进入路径编辑，支持绝对路径与 `~`），其下为过滤/隐藏文件状态、可见条目、提示/错误与按钮。
  * 键盘：`j`/`k`/`↑`/`↓` 移动，`g`/`G`（`Home`/`End`）首尾，`Enter` 进入目录或选择文件上传，`Space` 上传当前文件或目录（递归），`Backspace`/`.` 上级，`h` 显示/隐藏点文件，`/` 过滤，`p` 路径输入，`Esc` 关闭/退出路径编辑或过滤。
  * 路径输入：`Enter` 应用（目录则进入；文件则定位并选中），错误显示中文原因；`Esc` 取消编辑。
  * 符号链接不跟随：不当作目录，选择时提示「不跟随符号链接」；`download_dir` 不存在时自动回退 `$HOME` 并在弹窗内提示。
  * 鼠标：可见行单击选中、双击进入目录/选择文件；路径栏、按钮「上传/确定」「上级/取消编辑」「隐藏文件」「关闭」可点击；滚动窗口下鼠标映射当前可见行。
* **覆盖确认**（传输预扫描有冲突 / 重命名目标已存在时弹出）：
  * 文案「覆盖 n 个已存在文件？」并列出冲突文件（超出时提示另有若干）。
  * 键盘：`Enter`/`y` 覆盖当前，`a` 全部覆盖（本批后续不再询问），`s` 全部跳过（本批跳过已存在文件），`p` 跳过当前，`Esc`/`n` 取消当前任务。
  * 鼠标：按钮「覆盖 / 全部覆盖 / 跳过 / 全部跳过 / 取消」可点击；切换或关闭会话时该确认与对应任务会被取消。
* **快捷命令片段列表 / 编辑（R8）**：列表显示 `名称 [回车/不回车] 内容预览`，支持滚动窗口、键盘 `↑`/`↓`/`j`/`k`/`g`/`G`、`Enter` 发送、`a` 新建、`e` 编辑、`d` 删除、`Esc`/`q` 关闭；鼠标可点击行与「发送 / 新建 / 编辑 / 删除 / 关闭」按钮。编辑弹窗字段为名称、内容、发送回车，`↑`/`↓`/`Tab`/`Shift+Tab` 选字段，`Enter` 编辑/切换，`Ctrl+S` 保存，`Esc` 结束编辑/返回；校验失败保留弹窗并红字提示。
* **主机密钥变更确认（R7）**：显示角色与名称、地址、旧/新指纹与中间人攻击警告；`Enter`/`y` 或「信任」更新 `known_hosts` 并重连一次，`Esc`/`n` 或「取消」保持失败；过期/保存失败显示中文错误。
* **凭据库已锁定 / 修改主密码 / 导出配置 / 导入配置（R7）**：锁定与修改主密码密码框都以 `*` 掩码（修改主密码含旧密码/新密码/确认三字段，`Tab`/`↑`/`↓` 切换，`Enter` 下一项/提交）；导出为路径/导出密码/确认密码（路径首字段可编辑，密码掩码），导入为路径/导入密码；均支持「确定/导出/导入/取消/解锁」按钮点击（导出/导入有单独按钮文案与 Esc 取消），错误在弹窗内红字显示。
* 文本输入：直接输入，`←`/`→`/`Home`/`End` 移动字符光标，`Enter` 提交，`Esc` 取消；点击输入行定位光标；**可点击“确定”/“取消”按钮**。当目标是手动密码或私钥口令时，输入内容同样以 `*` 掩码显示并显示 `▏` 光标标记。
* 确认框：`Enter`/`y` 确认，`Esc`/`n` 取消；**“确定”/“取消”按钮可点击**。有活动 / 连接中 / 待认证会话时按 `q` 或菜单“会话 → 退出”也会弹出确认框（文案 `当前有 N 个活动会话，确定退出？`），`Esc`/`n`/「取消」留在界面。
* 帮助 / 关于弹窗：`Esc`/`Enter`/`q` 关闭；**“关闭”按钮可点击**。`?` 打开的是**上下文帮助**（由按键绑定表按当前焦点 / 模式生成，标题显示滚动位置），支持 `j`/`k`/`↑`/`↓`/`PgUp`/`PgDn`/`g`/`G` 滚动；终端模式下 `?` 仍作为普通字符发给远端。

### 4.6 可配置的回滚键

回滚键分两组，都在 `[general]` 里配置：

```toml
[general]
# 页级回滚键组（默认）：PgUp / PgDn / Home
scrollback_keys = ["pgup", "pgdn", "home"]

# 行滚动键组（默认）：Alt+↑ / Alt+↓（MacBook 没有 PgUp/PgDn 时用）
scroll_line_keys = ["alt+up", "alt+down"]

# true = 这些键既做本地回滚、也发给远端（例如让 less / vim 也能用 PgUp）
send_scrollback_to_remote = false
```

行为约定：

* 命中 `scrollback_keys` 的键 → **按页**回滚（`PgUp`/`PgDn` = 10 行，`Home` = 回到最早，`End` = 回到最新）；
* 命中 `scroll_line_keys` 的键 → **按行**回滚（1 行）；
* 同一组里页级优先于行级；
* 组里的键**不发给远端**（除非 `send_scrollback_to_remote = true`）；
* 组里的键只写**键名**即可（`pgup` / `home` / `up` / `down`），也可以带修饰键（`alt+up`、`shift+pgup`）；
* 字母按键区分大小写：大写字母按 Shift+大写键解释（`R` 等价 `shift+r`），小写字母只匹配无 Shift 的小写键；修饰键名仍不区分大小写（详见第 3 节“按键配置语法”）；
* 非法条目会被跳过，并在状态栏提示错误，其余条目照常生效；
* 想让某个键回到“发给远端”的行为，把它从两组里删掉即可。

### 4.7 macOS 说明

macOS 下平台 Super 标签显示为 `Cmd`（Linux 显示 `Super`）；终端类型探测、`auto` 原因与适配建议见 §4.7.1。
macOS 上有几个和 Linux 明显不同的地方，这里逐条说明：

| 主题 | 说明 |
| --- | --- |
| **命令模式单键** | 全局功能全部是命令模式下的单键（`? q b s R X I` 等），不再有 leader 前缀键；命令模式忽略带修饰键的组合，终端模式把 `Ctrl+O` 等原样发给远端 |
| **复制 / 粘贴** | `Cmd+C` / `Cmd+V` 都会接到 windterm-tui 的复制 / 粘贴；但**外层终端（Terminal.app、iTerm2 等）可能先截走 `Cmd+C`/`Cmd+V`**（Terminal.app 里 `Cmd+C` 是发 `SIGINT`）。被截走时请改用 `Ctrl+Shift+C` / `Ctrl+Shift+V` |
| **剪贴板依赖** | macOS 用系统的 `pbcopy` / `pbpaste`（macOS 自带，无需安装）。命令不存在时会退回到 **OSC 52**（把转义序列交给外层终端写入剪贴板），粘贴则没有等价方案，会明确提示“剪贴板不可用” |
| **Option / Alt** | `Option+键` 仍然是 **ESC 前缀**编码（`Option+B` → `ESC b`），和 Linux 的 Alt 一致。注意 macOS 终端可能把 `Option+字母` 直接显示成特殊字符（`Option+e` → `´`），这属于外层终端的行为 |
| **Shift+数字窗口键** | `Mod+Shift+1..9` 同时接受 kitty/CSI-u 形式的 `1..9`+SHIFT 与传统终端上报的 `! @ # $ % ^ & * (`+SHIFT（`0` 对应 `)`）；符号形态必须带 SHIFT，因此无 Shift 的字面符号不会误触窗口键 |
| **没有 PgUp / PgDn / Home** | MacBook 键盘没有 `PgUp`/`PgDn`/`Home`：用 `Alt+↑` / `Alt+↓` 按行回滚（默认已启用），或用滚轮；也可以在 `config.toml` 里把 `scroll_line_keys` 改成任意组合 |
| **Fn 键** | `Fn+↑`/`Fn+↓` 在 macOS 上通常是翻页（Page Up/Down）而不是方向键；本程序按终端上报的键位处理，因此 `Fn+↑` 会走到 `PgUp`（本地回滚）这条路径 |
| **Command 键** | macOS 下 `Cmd+任意键` 组合**不会**被当作普通输入发给远端（否则 `Cmd+C` 会在远端变成 `Ctrl+C` 甚至乱码）；`Cmd+C`/`Cmd+V` 单独接到复制 / 粘贴（Linux 对应 `Super+C/V`，标签与终端适配见 §4.7.1） |
| **Ctrl+空格** | 在装了中文输入法的 macOS 上 `Ctrl+空格` 通常被系统拿去**切换输入法**；本程序不再把它当作特殊前缀键，命令模式忽略组合键，终端模式下由外层终端决定是否转发 |
| **鼠标拖选** | 终端区域按住左键拖动即可选中文字（选区高亮），然后 `Cmd+C` 或 `Ctrl+Shift+C` 复制 |
| **鼠标右键** | Terminal.app 等可能截走右键事件：此时用顶部菜单条里的对应命令，或 **Ctrl+左键**打开上下文菜单（见 4.8） |
| **手工验证清单** | macOS 真机逐项验证步骤与预期结果见 [`docs/MACOS_TEST_CHECKLIST.md`](docs/MACOS_TEST_CHECKLIST.md)（Homebrew 安装、剪贴板、右键/Ctrl+左键、拖选、resize、中文输入、快捷键覆盖、SFTP/转发/代理/CLI 冒烟、`brew test wtui`） |

### 4.7.1 终端与按键适配

windterm-tui 不自动启用外层终端的增强键盘协议；它读取启动时的环境变量并按保守规则选择窗口 `Mod`，
把分类、原因与建议显示在 `?` 速查和 `H` 完整手册的「终端与按键适配」章节（只读，且只显示分类结果，不回显原始环境值或任何秘密）。

#### 终端分类与建议

| 分类 | 识别依据（`TERM_PROGRAM` / `TERM`） | `auto` 与适配建议 |
| --- | --- | --- |
| Apple Terminal | `TERM_PROGRAM=Apple_Terminal` | Cmd 常被终端占用，`auto` 回退 `Alt` 属预期；需要 Super 时显式设 `window_mod_key = "super"` 并在终端设置中调整映射；Alt 组合请在 Terminal.app 开启“将 Option 作为 Meta 发送” |
| iTerm2 | `TERM_PROGRAM=iTerm.app` / `iterm2` | 同上；Cmd 易被终端菜单占用，Alt 需确认 iTerm2 的 Option as Meta 映射，或在设置中显式选 `window_mod_key` |
| kitty | `TERM_PROGRAM=kitty` 或 `TERM` 含 `xterm-kitty` | 确认键盘协议/增强按键上报已启用；确认后可在启动前设 `WTUI_SUPER_KEYS=1` 让 `auto` 选择 `Super` |
| WezTerm | `TERM_PROGRAM=WezTerm` 或 `TERM` 含 `wezterm` | 确认键盘协议与修饰键透传；确认后设 `WTUI_SUPER_KEYS=1` |
| Ghostty | `TERM_PROGRAM=ghostty` 或 `TERM` 含 `ghostty` | 确认键盘协议与修饰键透传；确认后设 `WTUI_SUPER_KEYS=1` |
| tmux（外层包装） | `TERM_PROGRAM=tmux` 或 `TERM` 含 `tmux` | 复用器可能拦截/改写修饰键，且优先于内层终端分类；需确认 tmux 与外层终端都支持并透传扩展键（较新 tmux 可了解 `set -g extended-keys on`）；`WTUI_*` 不会修改 tmux 配置 |
| screen（外层包装） | `TERM_PROGRAM=screen` 或 `TERM` 含 `screen` | 复用器可能限制扩展修饰键；确认版本能力，或尽量在外层终端直接运行 |
| generic / unknown | 未命中以上规则 / 两个变量都为空 | 未能确认键盘协议时 `auto` 回退 `Alt`；检查终端键盘设置或显式设置 `window_mod_key` / `WTUI_SUPER_KEYS` |

> 说明：以上分类与建议为通用提示，不代表对所有终端版本的能力断言；实际 Super/修饰键可达性仍受外层终端、复用器和桌面环境影响。

#### `window_mod_key` 与 `WTUI_*`

| 配置 / 环境变量 | 含义 |
| --- | --- |
| `window_mod_key = "auto"`（默认） | 仅当显式确认（`WTUI_SUPER_KEYS=1`，或 `WTUI_KEYBOARD_PROTOCOL` 为 `kitty`/`kitty-enhanced`）时选择 `Super`；否则安全回退 `Alt`。不靠“按键事件丢失”猜测。 |
| `window_mod_key` 显式值：`super` / `alt` / `ctrl+alt` / `ctrl+shift` | 显式指定窗口 Mod 层；状态栏/提示栏/帮助/报错统一按平台显示（macOS `Cmd`、Linux `Super`；Windows `Win` 仅标签抽象，未支持）。 |
| `WTUI_SUPER_KEYS=1` / `0` | 显式确认 / 否定 Super 键可达；设为 `0` 时即使存在协议标记也不选 `Super`。 |
| `WTUI_KEYBOARD_PROTOCOL=kitty` / `kitty-enhanced` | 仅用于确认探测；程序不会在运行时自动向终端推送增强协议序列。 |
| `window_mod_in_terminal = false`（默认） | 终端模式下 Alt/Ctrl/Super 组合按终端输入语义透传；`true` 时窗口 Mod 绑定在终端模式也优先拦截（状态栏标注 `拦截`）。 |

#### 平台标签、分屏别名与冲突规则

* **统一标签**：`Super` 修饰在 macOS 显示 `Cmd`、Linux 显示 `Super`、Windows（未支持）标签为 `Win`；`KeySpec::label()`、`WindowMod::label()`、状态栏、键位提示栏、帮助/QuickHelp 与冲突报错使用同一平台标签，不混用 `Cmd` 与 `Super`。
* **分屏别名按 Mod 区分**：`Alt` / `Ctrl+Alt` 使用 `Mod+v/b`；`Mod=Super` 统一使用 `Mod+Shift+v/b`（`Super+v` 让位给粘贴）；`Mod=Ctrl+Shift` 使用 `Ctrl+Alt+Shift+v/b`（`Ctrl+Shift+v/b` 被保留的粘贴快捷键抢占，不能声称可用）；`Mod+Shift+space` 切回 Split 布局不受影响。
* **保留快捷键**：`Ctrl+Shift+C/V` 与平台 Super 键 `Super+C/V`（macOS `Cmd+C/V`，不含 Shift；`Cmd+Shift+V` 保留给 `Super` 模式分屏别名）由剪贴板层最高优先级处理。`[keybindings]` 若把命令模式或窗口 intent 绑到这些键，或把窗口 intent 绑到 `Esc`（终端模式 `Esc` 固定切回命令模式），该覆盖会被忽略并在启动/保存时于状态栏报中文冲突错误；合法条目继续生效。默认绑定本身不含这类冲突。
* **AltGr / 欧洲键位**：现代终端通常把 AltGr 上报为 `CONTROL|ALT`。对可打印字符（alpha/digit/symbol/space，例如 `@`、`€`、`{}`），程序直接发送字符本身（UTF-8，不加 `ESC`、不转 C0 控制码），且 `SUPER` 仍不转发。终端无法仅凭 modifier 区分 AltGr 与真实 `Ctrl+Alt`，因此该组合优先保证文本输入正确；但 `window_mod_key = "ctrl+alt"` 且 `window_mod_in_terminal = true` 时，已注册窗口键（如 `Ctrl+Alt+h/j/k/l`）仍会优先拦截，字母冲突不可避免，欧洲键位建议优先选 `Alt` 或 `Super`。

#### 特殊键 xterm 修饰编码

终端模式（`encode_key`）对方向键、Home/End、Insert/Delete/PgUp/PgDn、F1–F12 等特殊键采用标准 xterm 修饰序列：
`CSI 1;{mod}{final}`（方向键/Home/End/F1–F4）或 `CSI {n};{mod}~`（Insert/Delete/PgUp/PgDn/F5–F12），
其中 `mod = 1 + Shift(1) + Alt(2) + Ctrl(4)`（例如 `Ctrl+Up = \x1b[1;5A`、`Alt+Shift+Right = \x1b[1;4C`）。
无修饰时保持原有序列：方向键在应用光标模式（DECCKM）下为 `ESC O A/B/C/D`，Home/End 在应用键盘模式（APP_KEYPAD）下为 `ESC O H/F`，F1–F4 为 `ESC O P/Q/R/S`，F5–F12 为 `ESC [15~/17~/18~/19~/20~/21~/23~/24~`；
带修饰时即使处于应用模式也改用上述 CSI 序列。`Shift+Tab` 使用 `ESC [Z`，`Ctrl+Tab` 保持保守的 `\t`（不发明无标准序列），`Enter`/`Space` 不新增非标准组合序列；`Cmd`/`Super` 组合永不发送给远端（本地复制/粘贴除外）。

### 4.8 鼠标菜单、右键上下文菜单与弹窗点击

#### 鼠标操作总表

| 操作 | 效果 | 适用平台 |
| --- | --- | --- |
| 顶部菜单条左键单击 | 展开/切换菜单；点击菜单条或弹层外关闭，不穿透底层控件 | Linux / macOS |
| 主机/SFTP/会话栏/工作区栏右键或 Ctrl+左键 | 打开上下文菜单；Ctrl+左键作为终端截走右键时的替代入口 | Linux / macOS（Terminal.app 优先 Ctrl+左键） |
| 终端左键拖选 / 拖到上下边缘 | 选区高亮；越界时主循环每 tick 自动滚动 2 行并扩展选区；松开 Up 结束，Esc 取消 | Linux / macOS |
| 终端同格双击 | 已连接会话选择所在“词”（Unicode 字母数字/中文 + `_ . / : - ~ @`，空白及其它符号分隔）；占位页双击仍优先连接 | Linux / macOS |
| 终端中键按下 | 触发主选区粘贴：Linux 依次尝试 `wl-paste --primary`/`xclip primary`/`xsel primary` 后回退普通剪贴板；macOS 回退 `pbpaste` | Linux / macOS；Windows 不支持 |
| 弹窗左键 | 点击按钮/列表行；设置项首次点击选中、再次点击执行 Enter 语义；编辑中点另一行先提交 | Linux / macOS |
| 弹窗内右键 | 等价该弹窗 `Esc` 取消/返回，永不确认；`MasterPassword` 等 Esc 无效的弹窗不改变输入 | Linux / macOS |
| 点击弹窗框外 | 默认 `false`：不关闭也不穿透；`modal_click_outside_closes=true` 时非受保护弹窗取消，`Confirm` 仅取消；秘密/受保护表单忽略 | Linux / macOS |
| 滚轮 | 终端回滚、侧栏/SFTP 列表、弹窗列表/表单字段、Help/QuickHelp 滚动；模态打开时吞掉且不穿透 | Linux / macOS |
| `Mod+f` / 最大化下方向键 / 容器焦点 | `Mod+f` 显示 `ZOOM` 状态栏与标题/徽标；方向键先退出最大化并保留焦点；容器焦点高亮分割线或标题条并在状态栏显示 `终端(容器)` | Linux / macOS |
| 远端鼠标事件 | v0.6 **不向远端程序转发**；鼠标始终用于本地选择、滚动与界面操作 | Linux / macOS |

#### 顶部菜单条

屏幕顶部（第 1 行）是可点击的菜单条，不占用状态栏，终端区域相应下移 1 行：

| 菜单 | 菜单项 |
| --- | --- |
| **会话** | 重连、断开、**关闭会话**、退出、**快捷命令片段…** |
| **主机** | 新建、编辑、删除、导入 `~/.ssh/config`、**凭证管理…**、设置登录密码、设置私钥口令、**修改主密码…**、**导出配置…**、**导入配置…** |
| **视图** | 显示/隐藏主机侧栏、显示/隐藏 SFTP、切换焦点、**搜索回滚** |
| **帮助** | 帮助/按键说明、关于 |
| **转发** | **端口转发管理…**、全部启动、全部停止 |

操作规则：

* 鼠标单击菜单名展开下拉菜单；再次单击同一菜单名关闭；单击其他菜单名可直接切换；**单击菜单外任意处关闭**（这次点击不会穿透到底层控件）。
* 键盘：菜单打开后 `↑`/`↓` 选择菜单项、`←`/`→` 在顶部菜单间切换、`Enter` 执行、`Esc` 关闭。
* 菜单是**覆盖层**：用 ratatui `Clear` 清背景并画边框，弹在终端 / 侧栏之上而不破坏底层内容。
* 每一帧计算并记录菜单条与菜单项的命中矩形（`Layout.menu_bar_items` / `Layout.menu_items`），**终端 resize 后下一帧会按新尺寸重新计算**。
* 菜单操作与命令模式单键（`? q b s R X w I C S 1`–`9` 及侧栏 `a/e/d/p/P`）互不冲突；菜单打开时按键由菜单处理。

#### 右键上下文菜单

* **主机列表项右键**（或 Ctrl+左键）：连接、编辑、删除、设置登录密码、设置私钥口令、**复制地址**
  （把 `user@host:port` 复制到剪贴板，复用现有剪贴板后端；失败时在状态栏给出错误提示）。
* **SFTP 文件列表项右键**（或 Ctrl+左键）：下载、上传（本地文件…）、重命名、删除（确认）、新建目录、刷新、隐藏文件开关。
* **会话栏 chip 右键**（或 Ctrl+左键）：**关闭会话**（等价于 `w`：活动/连接中先确认，Failed/Disconnected 直接关闭）。单击 chip 主体切换会话，单击 chip 右侧 `✕` 同样等价于关闭该会话。
* **工作区栏 chip 右键**（或 Ctrl+左键）：**重命名工作区**、**关闭工作区**。关闭空工作区立即生效；非空工作区先确认并显示 Pane/会话数量，取消不变；最后一个工作区不可关闭。嵌套 Tabbed/Stacked 标题子项右键会先切换 active，再打开该 Pane 的上下文菜单。
* 右键使用 crossterm 的 `MouseButton::Right`；上下文菜单同样是带边框的覆盖层，并记录每项矩形做命中测试。
* 右键会先选中对应行：主机行更新 `selected_host`，SFTP 行更新面板选中项并把焦点切到 SFTP。
* **外层终端截走右键时的替代入口**（如 macOS Terminal.app）：
  1. 使用顶部菜单条里的对应命令（主机菜单已覆盖新建/编辑/删除/导入/设置登录密码/设置私钥口令）；
  2. 或按住 **Ctrl + 鼠标左键** 点击主机行 / SFTP 行 / 会话栏或工作区栏 chip，等价于右键打开上下文菜单。

#### 弹窗内的可点击控件

* **确认框**（删除主机 / 删除文件 / 断开等）：“确定”“取消”按钮可点击，分别等价于 `Enter`/`y` 与 `Esc`/`n`。
* **认证失败占位页**：终端为空且处于认证失败时，`p` 恢复行与 `R` 重试行整行可点击，分别等效键盘 `p` 与 `R`；非认证失败占位页不生成鼠标命中区。
* **凭据选择列表**：**单击某一行即选中并确认发送该凭据**（等价于键盘选中后按 `Enter`），
  “手动输入密码…”那一行也可以点击；另有“取消”按钮。仍然**绝不自动发送**，必须由用户显式点击/按键。
* **主机编辑框**：字段行可点击切换当前选中字段（点击后退出文本编辑状态；按 `Enter` 再进入该字段编辑，字符输入仍走键盘）；
  点击「凭证」字段行会直接打开主机凭证选择列表；“保存”“取消”按钮可点击（分别等价于 `Ctrl+S`（编辑态也可用）与取消）；
  点击保存同样会校验并显示中文错误。`Esc` 第一次结束字段编辑、第二次取消（见 4.5）。
* **凭证管理弹窗**：凭证行可点击选中，「新建 / 编辑 / 删除 / 关闭」按钮以及删除确认的「删除 / 取消」按钮可点击。
* **凭证编辑弹窗**：字段行可点击选中，「保存 / 取消」按钮可点击；密码/口令始终掩码。
* **主机凭证选择列表**：行可点击（单击即选中并回到主机编辑器/继续新建），「取消」按钮可点击返回主机编辑器。
* **端口转发管理 / 编辑 / 主机选择**：列表行与编辑字段行可点击选中；转发管理「新建 / 编辑 / 删除 / 启停 / 关闭」按钮、编辑器「保存 / 取消」按钮、主机选择行与「取消」按钮均可点击。
* **覆盖确认弹窗**：「覆盖 / 全部覆盖 / 跳过 / 全部跳过 / 取消」按钮可点击，分别等价于 `Enter`/`y`、`a`、`p`、`s`、`Esc`/`n`。
* **本地浏览器**：路径栏与可见条目行可点击（单击选中、双击进入目录/选择文件）；「上传/确定」「上级」「隐藏文件」「关闭」按钮可点击；滚动后按可见行映射回原始条目。
* **快捷命令片段 / 主机密钥确认 / 锁定 / 修改主密码 / 导出导入**（R7/R8）：片段行与「发送/新建/编辑/删除/关闭」按钮、主机密钥「信任/取消」、锁定「解锁」、修改主密码「确定/取消」、导出/导入「导出/导入」按钮与字段行均可点击；密码字段始终掩码。
* **长列表滚动**：凭据管理 / 凭据选择 / 跳板机选择 / 转发主机选择 / 转发管理 / 本地浏览器 / 快捷片段 / 侧栏主机列表均只渲染滚动窗口内的可见行，鼠标映射与视觉一致。
* **设置面板**：分类标签可点击切换；设置行首次点击选中、再次点击已选中行按 Enter 语义激活（Bool 切换、Choice 循环、Text/Integer 进入编辑）；编辑中点击其它行先提交当前输入，校验失败则保留错误。
* **文本输入框 / 主密码框**：“确定”“取消”按钮可点击；输入行可点击定位字符光标（`TextInput`/`MasterPassword` 渲染 `▏`，掩码每位 1 列 `*`）；点击文本行不确认。**帮助 / 快速帮助 / 关于弹窗**：“关闭”按钮可点击，右键或 Esc 取消。
* **弹窗右键与点击框外**：在 `ModalLayout.rect` 内右键严格复用该弹窗的 `Esc` 语义且永不确认（`Confirm`/`UpdateVaultPassword` 取消，不写凭据库；`MasterPassword` 等无 Esc 取消的弹窗保持输入不变）；框外左键默认不关闭也不穿透，`modal_click_outside_closes=true` 时按 Esc 取消非破坏性弹窗，`Confirm` 点外只取消，受保护输入/编辑弹窗忽略点外。
* **弹窗滚轮**：HostPicker、凭证/分组/颜色/跳板/转发/URL/片段/本地浏览器/主机密钥选项、各编辑表单字段、设置项（编辑中不动）、Help/QuickHelp 行滚动；无列表弹窗吞掉滚轮且不穿透终端。
* 模态框的按钮和行矩形记录在 `Layout.modal` 中；resize 后随重绘更新。

#### 终端 URL 打开（R11）

* 终端当前视口中识别 `http://`、`https://`、`ssh://`、`sftp://`、`mailto:` 链接；自动去除 ANSI/控制字符并清理尾部标点（`.,;:!?)]}>'"` 等）与不配对的括号；
* 命令模式按 `o`（任意焦点）：视口内 1 个 URL 直接打开，多个 URL 弹出**选择 URL** 列表（`↑`/`↓` 或 `j`/`k` 选择、`Enter` 或单击行打开、`Esc`/取消关闭）；无视口 URL 时状态栏提示；
* 终端区域 **Ctrl + 左键单击** URL：按下时记录命中，若释放前未拖动则打开；若发生拖动则保持原有文本拖选、不打开。模态框 / 菜单 / 终端模式下不触发（终端区域 Ctrl+左键拖动仍可拖选）；
* 打开方式：macOS 使用 `open`，Linux 使用 `xdg-open`，以参数数组直接 `Command::new(opener).arg(url)` 启动（**不经过 shell**）；测试/自定义可用环境变量 `WTUI_OPENER=<程序路径>` 覆盖。子进程异步等待最长 2 秒，不阻塞 UI 事件循环；
* 成功状态栏提示 `已打开 <URL>`；spawn 失败 / 非零退出 / 超时则复制 URL 到现有剪贴板并提示 `已复制（无法打开：<原因>）`；若剪贴板也失败则提示两者原因；状态栏/错误文本会清理控制字符与转义序列。

#### 外层终端的鼠标捕获说明

* 程序启动时会启用鼠标捕获（crossterm `EnableMouseCapture`）。这会让**外层终端在捕获期间把鼠标事件交给本程序**，
  因此外层终端自身的原生拖选 / 原生右键菜单会被本程序的拖选、菜单、点击处理取代——这是终端程序的正常行为。
* 需要复制文本时，请使用本程序内置的**鼠标拖选 + 复制快捷键**（`Ctrl+Shift+C` / macOS `Cmd+C`）；
  如果确实要用外层终端的原生选择，多数终端支持按住 `Shift` 再拖选（具体行为取决于外层终端）。
* 如果外层终端（尤其是 macOS Terminal.app）截走了右键事件，使用顶部菜单条或 **Ctrl+左键** 替代（见上）。
* 鼠标事件只用于本地选择/滚动/界面操作；**v0.6 不支持向远端程序转发鼠标协议**，也不会向 PTY 写入 `?1000h`/`?1006h` 等序列。未来可考虑 `Shift` 临时切换本地区域等增强，但当前不提供。

### 4.9 键盘发现性：统一绑定表、动态提示栏、上下文帮助、列表过滤与退出确认

#### 单一按键绑定表（`src/keymap.rs`）

所有命令模式 / 焦点 / 终端模式 / 过滤输入 / 菜单 / 模态框的按键提示都来自 `src/keymap.rs` 的同一张绑定表：
每条绑定包含 `display`（显示键名）、`keys`（匹配按键，可含多个别名如 `j/↓`）、`intent`（动作标识）、`label`（中文提示）、
`shown` / `enabled`（按 `App` 状态决定是否显示、是否可用）、`priority`（窄终端优先级）与 `hidden`。
命令模式 / 焦点按键由该表统一解析并派发；提示栏与帮助弹窗也由同一张表生成。字母按键区分大小写
（`p` 与 `P`、`a` 与 `A` 不同），SFTP 焦点下 `h` 覆盖为隐藏文件开关；命令模式忽略 `Ctrl`/`Alt`/平台 Super（macOS `Cmd`）组合；
既有键位行为（含大小写区分、焦点例外、终端模式除 Esc / 回滚键 / 复制粘贴外全部发给远端）保持完全兼容。
绑定表内置；阶段 0 已实现统一匹配器、稳定英文 `IntentId`、`KeyOverrides` 覆盖解析与冲突检测；R8 起已接通 `config.toml` 的 `[keybindings]`（intent 名 → 键名），覆盖在命令模式解析时生效，提示栏/帮助同步显示覆盖后的键名；回滚键组仍可在 `config.toml` 配置。

**可覆盖的 IntentId 完整列表（`IntentId::ALL`，顺序固定）：**

```text
help                 quit                 toggle_sidebar       toggle_sftp
reconnect            disconnect           close_session        import_ssh_config
manage_credentials   prev_session         next_session         select_session
send_raw_esc         cycle_focus_next     cycle_focus_prev     enter_terminal_mode
start_filter         scroll_line_down     scroll_line_up       scroll_top
scroll_bottom        send_page_up         send_page_down       search_scrollback
open_url             send_snippet         list_prev            list_next
list_first           list_last            sidebar_activate     new_host
edit_host            delete_host          set_host_password    set_host_key_passphrase
sftp_activate        sftp_upload          sftp_download        sftp_mkdir
sftp_rename          sftp_remove          sftp_toggle_hidden   sftp_refresh
sftp_parent
```

兼容别名：`set_password` → `set_host_password`、`set_key_passphrase` → `set_host_key_passphrase`、
`focus_next` → `cycle_focus_next`、`focus_prev` → `cycle_focus_prev`、`enter_terminal` → `enter_terminal_mode`、
`filter` → `start_filter`。未知 intent、非法键名与冲突条目会被忽略并在状态栏给出中文错误；冲突检测按配置顺序逐个检测，
保留先写入的有效绑定。模态框 / 菜单 / 终端模式 intent 无 `IntentId`，不可覆盖。

#### 动态快捷键提示栏

* 位于状态栏上方 1 行，单一 `Line` / `Paragraph` 整行绘制、统一背景色 `Rgb(30,30,38)`；
* 命令模式按焦点（终端 / 侧栏 / SFTP）显示当前可用键；终端模式显示 `Esc 回命令模式`、回滚键、复制 / 粘贴；
  过滤输入显示确认 / 清空 / 编辑键；菜单与模态框显示对应按键；
* 只显示 `shown` 为真的绑定；`enabled` 为假的绑定保留但**略暗**（例如无活动会话时 `R`/`X` 不高亮）；SFTP 隐藏时不显示 SFTP 文件键；
* 宽度 ≤80 列只显示高优先级项；任意宽度超出时按 Unicode 显示宽度截断并加 `…`，不会挤坏布局或遮挡终端。

#### 上下文帮助（`?`）

* 命令模式 `?` 打开一屏 **QuickHelp**（当前上下文、生效 Mod/终端诊断、鼠标操作要点、当前上下文/全局/窗口常用键）；任一绑定表被截断时末尾追加「（仅显示常用项，完整见 H 或 F1）」。`H`/`F1` 打开完整手册，包含通用/上下文/其它面板键位、窗口 Mod、终端与按键适配、**鼠标操作**、帮助与冲突诊断及手册说明（Vim 模式、Esc 双击语义、回滚键、凭证管理、macOS 说明）；只读诊断只输出固定分类/建议，不回显原始环境值或秘密；
* 完整手册可上下滚动：`j`/`k`/`↑`/`↓` 按行，`PgUp`/`PgDn` 翻页，`g`/`G`（或 `Home`/`End`）到顶 / 底；标题显示 `帮助 [起始-结束/总行数]`；滚动值始终钳制在 `help_max_scroll`；
* **帮助搜索**：完整手册按 `/` 输入查询，`Enter` 或导航态 `n` 顺序循环下一匹配（到末尾回绕首个），`N` 反向循环；有匹配时状态栏显示 `匹配 k/n`，无匹配显示 `帮助中未找到 “…”` 且不移动滚动位置；
* **按键冲突诊断**：完整手册末尾列出当前 `[keybindings]` 覆盖与默认/其它绑定的冲突摘要；无冲突时显示「未检测到按键冲突」，不输出任何秘密；
* `Esc`/`Enter`（查询为空时）/`q` 或点击「关闭」按钮关闭（查询非空时 `Enter` 跳到首个并进入循环导航）；终端模式下 `?` 仍作为普通字符发给远端。

#### 列表过滤（`/`）

* 命令模式下焦点在侧栏或 SFTP 时按 `/` 开启过滤输入；**终端焦点不支持过滤**（状态栏给出短提示，不开启输入）；
* 过滤输入期间所有可打印字符、`Backspace`、`Delete`、`←`/`→`、`Home`/`End`、`↑`/`↓` 都用于过滤框（优先于命令模式单键），
  `Enter` 确认并退出输入（保留过滤结果与焦点），`Esc` 清空过滤并退出输入，`Ctrl+U` 清空过滤词；
* 过滤框显示在对应面板标题：`过滤: 词 (匹配数/总数)`；无匹配时列表显示“无匹配项”；
* 匹配规则：SFTP 匹配文件名（不区分大小写子串）；主机匹配名称 / 地址 / 有效用户名 / 备注 / 分组 / 标签（不区分大小写子串），
  并支持 R13 前缀语法 `group:` / `tag:` / `is:fav`（按空白分词 AND；只要含任意前缀 token 即按 AND 逐 token 处理，
  无前缀 token 时保持整串 trim 子串匹配）；主机侧栏始终收藏置顶并按 `general.host_sort` 排序；
* 过滤后选中项指向第一个匹配条目，`j`/`k`/`g`/`G`/`Enter`/`a`/`e`/`d`/`p`/`P` 以及鼠标单击 / 双击 / 右键（含命中矩形）都映射到过滤后的正确条目；
* 切换焦点保留过滤；SFTP 进入目录、返回上级或刷新（含切换隐藏文件）后清空 SFTP 过滤；Esc 清空后恢复完整列表；
* 无匹配时主机 / 文件操作不作用于隐藏条目。

#### 退出确认

* 当存在 `Pending / Authenticating / Connected / Reconnecting`（活动任务）记录时，命令模式 `q` 与菜单 **会话 → 退出** 不立即退出，
  而是弹出确认框 `当前有 N 个活动会话，确定退出？`（`Disconnected / Failed` 不计入）；
* `Enter`/`y` 确认退出，`Esc`/`n`/「取消」按钮留在界面；确认框支持键盘与鼠标按钮点击，样式与现有确认框一致；
* 没有这类会话时 `q` 仍立即退出；`Ctrl+C` 行为不变。

---

## 5. 密码提示弹窗

windterm-tui 在两种情况下会弹出**已保存凭据列表**：

1. **SSH 协议层认证**：服务器要求密码认证时弹出；
2. **远端 shell 内部提示**：解析终端屏幕最后一行，命中可配置正则
   （默认 `(?i)(password|passphrase|密码|口令).*[:：]\s*$`）时弹出 —— 覆盖 `sudo`、`su`、嵌套 `ssh` 等场景。

行为约定：

* 列表展示命名凭证为 **`名称（用户名）`**（旧格式条目没有用户名时只显示名称）：密码请求只列出**有密码**的凭证，
  私钥口令请求只列出**有私钥口令**的凭证；当前主机绑定的凭证会**排在最前并默认选中**，但只是光标默认位置，**绝不自动发送**。
* 每跳认证/口令/代理请求通过结构化 `CredentialRequest`（含 `request_id / session_id / attempt / role / kind / host_label`）
  进入 App 侧队列，一次只显示一个弹窗；取消或关闭会话会丢弃该会话的所有排队请求并取消等待中的连接，不会污染其它会话。
* **绝不自动发送**密码：必须由用户用 `↑`/`↓` + `Enter`，或**鼠标单击某一行**显式选择（单击行即确认发送该凭据）。
* 列表最后一项是 **“手动输入密码…”**（现场输入，不落盘；输入框以 `*` 掩码显示）。
* `Esc` 取消本次选择。
* **同一个提示不会重复弹出**（提示文本不变时不再弹）。
* **协议层认证**：用户选中凭证后，若凭证的 `username` 非空，认证会使用该用户名（优先于 `host.username`），
  同时使用凭证密码；手动输入时仍用 `host.username`。
* **远端 shell 提示**：选中的密码会连同回车一起发往当前会话。
* 私钥口令优先取主机绑定凭证里的 `key_passphrase`，否则回退旧的 `host.key_passphrase_ref`；取用/输入的秘密以
  `Zeroizing<String>` 存入 `SessionCreds`（供后续重连复用），不会写入配置或日志。私钥需要口令而当前没有可用口令时会请求
  `KeyPassphrase`；凭据等待没有 300 秒硬超时，取消会话即中止。

---

## 6. 主机密钥策略（TOFU）

* 每一跳（目标主机；R1 的跳板机同样）在认证成功进入就绪阶段时发出结构化的
  `HostKeyAccepted` 事件，携带 `session_id`、`attempt`、角色、`host:port`、presented 指纹与结论
  （`Accepted` = 首次 TOFU 接受 / `Matched` = 与已知一致）；跳板事件带目标会话的 `session_id` 与 `Jump` 角色。
* 首次连接某台主机时记录其 **SHA256 指纹**（按 `host:port` 写入 `config.toml` 的 `[known_hosts]`）。
* App 收到 `HostKeyAccepted` 后更新内存 `config.known_hosts` 与主机的 `last_connected_at`，
  并通过**显式配置路径**合并保存**一次** `config.toml`（`--config` 的路径由 App 持有；没有配置路径的测试
  构造会静默跳过保存而不崩溃）。从 `~/.ssh/config` 导入主机后也会保存配置。
* 之后每次连接都会比对：**不一致则拒绝连接**并分类为 `SshFailure::HostKeyMismatch`（含角色、host:port、
  期望值与实际值），状态栏给出清晰中文提示。
* 不会静默降级，也不会在失败时崩溃；错误显示会脱敏且不包含任何密码/口令。

---

## 7. 功能列表

- [x] 左侧终端 + 右侧可折叠主机列表侧栏
- [x] 主机增 / 删 / 改（名称、地址、端口、用户名、认证方式、私钥路径、备注）
- [x] 导入 `~/.ssh/config`
- [x] 鼠标**双击连接**（500 ms 判定窗口，连接后进入终端模式）、单击选中、侧栏 `Enter` 连接
- [x] **Vim 式模式**：默认命令模式（`h/l`/`j/k`/`g/G`/`i`/`Esc`/`[`/`]`/`Tab`），`i` 或 `Enter` 进入终端模式，终端模式 `Esc` 回命令模式、命令模式 `Esc` 向远端发原始 `0x1b`
- [x] **统一焦点循环**：`Tab`/`Shift+Tab`、`h`/`l`、`←`/`→` 在所有可见面板间循环（隐藏面板跳过）
- [x] **主机编辑修复**：`Ctrl+S` 编辑态可保存且不插入字符、保存校验与中文错误提示、保留凭据引用、新建后自动选中新主机
- [x] 断开 / 重连 / 多会话切换（命令模式 `[` / `]`、`1`–`9`、会话栏鼠标点击）
- [x] **可见会话栏**：状态颜色/符号、活动高亮、宽度不足保证活动 chip 可见并截断 `…`、`✕`/右键关闭会话；`Layout.session_chips` 随 resize 重算
- [x] **会话关闭确认与清理**：`w`/`✕`/菜单对活动会话先确认，移除记录与任务/凭据请求/对应 SFTP runtime（取消传输、清理临时文件）并校正活动会话；退出确认统计 Pending/Authenticating/Connected/Reconnecting
- [x] **需求复核批次 C（C1–C5）**：弹窗右键严格等价 Esc 且永不确认、`modal_click_outside_closes` 默认 false（受保护表单不点外关闭、Confirm 点外只取消）、TextInput/MasterPassword Unicode 光标与点击定位及掩码 `▏` 标记、设置行点选/二次激活、弹窗完整滚轮覆盖；终端拖选上下边缘自动滚动、Esc 取消拖选/分割拖动并恢复比例、2 秒 Up 丢失与 `FocusLost` 兜底、已连接会话双击选词、中键主选区粘贴（Linux primary → 普通剪贴板；macOS pbpaste）、最大化 `ZOOM` 标记与方向键退出、容器焦点高亮、帮助《鼠标操作》/搜索循环/匹配计数/无匹配提示/QuickHelp 截断提示/冲突诊断；远端鼠标转发明确不支持。
- [x] **需求复核批次 A**：kitty/增强键盘协议实际 push 并在退出/panic 清理前 pop、`auto` 成功时选 Super 失败回退 Alt、Shift+数字双形态；认证失败占位页 `p`/`R` 鼠标点击；嵌套 Tabbed/Stacked 标题点击与 `Mod+[`/`Mod+]`；工作区右键/Ctrl+左键重命名与关闭、非空确认、活动连接 `●` 标记
- [x] **跳板机 ProxyJump**：主机编辑器“跳板机”选择器、自引用/缺失/循环/多跳中文校验、`role=Jump` 凭据提示、direct-tcpip 通道、跳板句柄随会话存活与清理、两跳 TOFU 持久化与跳板主机密钥不匹配标识
- [x] **`~/.ssh/config` 增强导入**：Host 多模式/通配符、HostName/Port/User/IdentityFile/ProxyJump/ProxyCommand、单跳 `user@host[:port]` 与别名解析、自动创建/复用跳板机、不覆盖已有 proxy_jump、跳过并报告多跳/ProxyCommand
- [x] **SSH 代理（HTTP CONNECT / SOCKS5）**：严格 URL 解析与 userinfo 拒绝、HTTP Basic/407 结构化认证、SOCKS5 无认证与用户名密码子协商、16 KiB 响应头上限、代理凭据引用计数与删除阻止、主机/全局代理优先级、ProxyJump 仅跳板机走代理并警告忽略目标代理、交互式代理认证每个 attempt 最多重试 1 次
- [x] **保活与超时**：keepalive 配置映射（间隔 0 关闭并 600s 空闲超时，开启时按 `alive_timeouts > max` 即第 N+1 次判断）、连接超时不误杀凭据等待、KeepaliveTimeout/InactivityTimeout 结构化中文原因
- [x] **自动重连**：可配置开关与次数、2 秒可取消延迟、Reconnecting 状态、同 SessionId/attempt+1、清空终端占位、重连耗尽落 Failed 保留最后错误、手动 R 重置计数、X/w/退出不自动重连、仅复用 SessionCreds 且缺失时重新提示凭据、重连成功恢复 SFTP
- [x] **端口转发（R4）**：`forwards.toml` 规则（0600 原子保存、校验中文错误）、顶部「转发」菜单与端口转发管理/编辑/主机选择模态框、Local / Remote / Dynamic SOCKS5（仅无认证）引擎、Remote `server_channel_open_forwarded_tcpip` 注册表匹配与拒绝、会话绑定/断开停止/重连恢复（`auto_start` 或重连前运行）、端口占用与远端拒绝错误态、每连接独立任务与错误限流
- [x] **SFTP 实用增强（R5）**：每会话 `SftpRuntime`（切换保留目录/选择/过滤/队列/传输）、按 generation 丢弃旧事件、每会话串行传输队列与自动推进、进度行（方向/文件名/字节/百分比/`Esc 取消`）与中文完成/失败/取消消息、活动传输 Esc 取消→限时 close→强制 abort→重建 SFTP 会话并清理临时文件、原子临时文件（远端 `posix_rename` 回退备份；本地 rename 保留权限/新建 0600）、递归目录上传下载（跳过符号链接、深度 32）、覆盖确认（覆盖/全部覆盖/跳过/全部跳过/取消 + 重命名覆盖确认 + 切换/关闭会话取消）、本地浏览器（导航/隐藏/过滤/路径输入/双击/按钮/下载目录缺失回退 HOME 提示）、通用滚动窗口（SFTP/侧栏/凭据/选择器/转发/本地浏览器，位置总数与鼠标可见行映射）
- [x] 凭据加密保存（Argon2id + ChaCha20-Poly1305，主密码解锁，文件 0600）
- [x] **独立命名凭证体系**：名称 + 用户名 + 密码 / 可选私钥口令，可被多台主机共享引用；重命名不改引用，改用户名/密码对引用主机生效；名称唯一校验
- [x] **凭证管理界面**：全局 `C` / 菜单「主机 → 凭证管理…」打开，键盘与鼠标可新建、编辑/重命名、删除（被引用阻止并提示引用数，未引用带确认）
- [x] **主机编辑器凭证集成**：凭证字段可选择已有凭证（自动同步用户名）、内联新建凭证并绑定、或不使用凭证手动输入；显示已绑定凭证名
- [x] **旧格式凭据库兼容**：旧 `label` / host_id 条目自动补 `name` 与空 `username`，旧 `credential_ref` / `key_passphrase_ref` 仍可读可用可原地编辑
- [x] **密码掩码**：凭证编辑、手动密码输入、私钥口令输入全部以 `*` 掩码显示，绝不明文
- [x] 密码弹窗（协议层 + 远端 shell 提示），列表显示 `名称（用户名）`、绑定凭证置顶/默认选中，绝不自动发送，同一提示不重复弹
- [x] 完整 VT 模拟：16/256/truecolor、粗体/斜体/下划线/反色/删除线、宽字符、alt screen、光标形状
- [x] 终端每帧整屏渲染当前可见区（不再按 `Term::damage()` 脏行裁剪；ratatui 每帧缓冲区全新清空，只画脏行会丢失历史内容），滚动历史 10000 行
- [x] 本地回滚查看（滚轮 / `PgUp` / `PgDn` / `Home`），**回滚键组可配置**（页级 + 行级）
- [x] 窗口尺寸变化时 `term.resize` + 向远端发送 `window-change`
- [x] 独立可单测的按键编码器（遵循 `TermMode` 的 application cursor / keypad 模式；特殊键标准 xterm 修饰序列、AltGr 可打印字符原样发送、SUPER 不转发）
- [x] **去掉 leader，改为命令模式单键**：`?` 帮助、`q` 退出、`b` 侧栏、`s` SFTP、`R` 重连、`X` 断开、`I` 导入；侧栏 `a/e/d/p/P`；真实 Tab/PgUp/PgDn 分别见 4.1–4.2；旧配置里的 `leader` 字段被忽略
- [x] **终端鼠标选区增强**（alacritty_terminal selection 机制，选区高亮绘制；拖到上下边缘每 tick 自动滚 2 行并扩展；Esc 取消；Up 丢失 2 秒/FocusLost 收尾；已连接会话双击选词）
- [x] **真正的复制 / 粘贴**：`Ctrl+Shift+C/V` 与平台 Super 键组合（macOS `Cmd+C/V`、Linux `Super+C/V`）；剪贴板后端可替换（trait），macOS 用 `pbcopy`/`pbpaste`，Linux 用 `wl-copy`/`xclip`/`xsel`，失败退到 OSC 52；终端中键触发主选区粘贴（Linux 依次尝试 `wl-paste --primary`/`xclip primary`/`xsel primary`，空或不可用时回退普通剪贴板；macOS 回退 `pbpaste`；Windows 不支持）
- [x] bracketed paste（远端开了 `DECSET 2004` 才加标记，否则发送原始文本）
- [x] macOS 适配：Command（SUPER）键不误触发终端输入编码，Option/Alt 的 ESC 前缀保留
- [x] SFTP 浏览器：列目录（含隐藏文件开关）、进入/返回目录、上传（本地文件浏览器/递归目录）、下载（文件/递归目录，覆盖确认）、新建目录、重命名（覆盖确认）、删除（带确认）、刷新、进度/队列显示、Esc 取消与重建
- [x] 状态栏：主机、连接状态、当前目录、焦点、快捷键提示、错误提示
- [x] **鼠标点击的 GUI 式菜单**：顶部菜单条（会话 / 主机 / 视图 / 帮助 / 转发）+ 下拉覆盖层菜单，鼠标点击与键盘（方向键 + Enter / Esc）都可操作，点击外部关闭
- [x] **右键上下文菜单**：主机行（连接 / 编辑 / 删除 / 设置登录密码 / 设置私钥口令 / 复制地址）与 SFTP 行（下载 / 上传 / 重命名 / 删除 / 新建目录 / 刷新 / 隐藏文件开关）；**Ctrl+左键**等价入口
- [x] **弹窗鼠标与输入增强**：按钮/行左键点击、弹窗内右键等价 Esc（永不确认）、点外默认不穿透且可配置取消、设置项二次点击激活、TextInput/MasterPassword 字符光标与点击定位（掩码 `▏`）、弹窗列表/字段/Help/QuickHelp 滚轮
- [x] 菜单 / 按钮 / 列表行命中矩形随布局每帧记录，终端 resize 后位置自动更新
- [x] **单一按键绑定表（`src/keymap.rs`）**：命令模式 / 焦点按键由绑定表统一解析，提示栏与帮助由同一张表生成
- [x] **底部动态快捷键提示栏**：状态栏上方 1 行、统一背景、随上下文变化、不可用略暗、≤80 列高优先级、Unicode 宽度截断加 `…`
- [x] **上下文帮助（`?` / `H` / `F1`）**：QuickHelp 由绑定表生成并在截断时提示完整手册；完整手册可滚动、含《鼠标操作》与按键冲突诊断，`/` 搜索支持 Enter/`n`/`N` 循环匹配并显示 `匹配 k/n`，无匹配提示且不移动；包含只读终端与按键适配诊断；终端模式 `?` 仍发给远端
- [x] **列表过滤（`/`）**：主机 / SFTP 不区分大小写子串过滤，标题显示计数，无匹配提示，选中与鼠标映射、目录/刷新清空
- [x] **退出确认**：有活动 / 连接中 / 待认证会话时 `q` / 菜单退出先确认，`Enter`/`y` 确认，`Esc`/`n`/取消留在界面
- [x] **终端回滚搜索（R6）**：命令模式终端焦点 `f` 或菜单「视图→搜索回滚」打开底部 `搜索: ` 栏；单行不区分大小写子串增量搜索全部历史 + 当前屏幕（alt screen 仅当前屏幕），自动定位最靠底部（最新）匹配并滚动到视口；`Enter` 进入导航态、`n`/`N` 循环下/上一个、`Esc` 退出清除高亮并保留滚动位置；支持 Backspace/左右/Home/End/Ctrl+U；匹配黄色背景高亮、当前匹配额外反色加粗，状态栏/搜索栏显示 `第 k/n 个匹配` 或 `无匹配`；查询/清除/退出走整屏重绘刷新高亮；SFTP 焦点 `f` 仍为刷新、终端模式 `f` 照常发远端
- [x] **滚轮手势合并与滚动速度（R12）**：`WheelReducer` 在同一手势内合并同方向滚轮事件（静默窗口 `wheel_gesture_quiet_ms` 默认 145ms，0..=1000），反向立即另起手势，任意按键/非滚轮鼠标事件结束手势，单批累计步数上限 12 步；每批应用 `步数 × wheel_scroll_lines`（默认 3，1..=50）；终端滚轮按新速度回滚，弹窗列表/侧栏/SFTP 列表滚轮移动选中项，帮助滚轮滚动；主循环每个 tick 在静默到点后应用批次（不丢事件、不阻塞 SSH 输出）；保留 PgUp/PgDn/Alt+↑↓ 本地回滚与配置行为
- [x] **响铃（R12）**：`term.rs` 本地 `BellListener { flag: Arc<AtomicBool> } implements EventListener`，`Term<BellListener>` 每会话独立标志；`TerminalState::take_bell` 消费清除；App 每帧/tick 消费后状态栏 Info 显示 `🔔 响铃`（1 秒节流合并），`bell_enabled=false` 时只消费不显示；不发声
- [x] **终端 URL 识别与打开（R11）**：`src/url.rs` 识别 `http/https/ssh/sftp/mailto`，去 ANSI/控制字符、清理尾部标点与不配对括号、按行返回列范围并去重；命令模式 `o`（任意焦点）打开当前视口 URL（1 个直接打开 / 多个弹滚动列表选择）；终端区域命令模式 Ctrl+左键单击 URL 打开、拖动仍拖选（模态/菜单/终端模式不触发）；opener 按平台 `open`/`xdg-open` 或 `WTUI_OPENER` 注入，参数数组不经 shell、异步有界等待 ≤2s；失败/非零退出复制 URL 到现有剪贴板并提示 `已复制（无法打开：<原因>）`，状态/错误文本清理控制字符
- [x] **主机分组、标签、收藏、排序与过滤增强（R13）**：主机编辑器新增分组/标签/收藏字段（共 14 字段）；侧栏显示 `★`、`[分组]`、`#标签` 并安全截断；`host_sort = manual/name/recent`（收藏始终置顶、稳定排序、非法值状态栏报错回退 manual）；过滤支持 `group:`/`tag:`/`is:fav` 前缀 AND 与旧整串子串；`last_connected_at` 连接成功更新并保存；删除主机同时删除引用它的转发规则（确认框显示数量）
- [x] **自定义按键绑定（R8）**：`[keybindings]` 解析稳定 IntentId（含别名）为 `KeyOverrides`，非法/未知/冲突/保留剪贴板快捷键/窗口层 Esc 冲突忽略并中文报错；提示栏/帮助同步；`S`/`send_snippet` 打开快捷片段
- [x] **快捷命令片段（R8）**：`[[snippets]]` 名称/内容/send_newline，校验非空唯一与无 NUL；`src/snippet.rs` bracketed paste 编码（payload 包裹后单独 `\r`）；列表/编辑模态框（新建/编辑/删除/发送、滚动窗口、鼠标点击、持久化回滚）；无活动会话提示「请先连接到一个主机」
- [x] **主机密钥变更确认（R7）**：不匹配时显示旧/新指纹确认框（目标/跳板角色与名称、队列）；信任时校验 known_hosts 仍为旧值、保存新指纹（失败回滚）并重连一次；取消保持失败；二次不匹配不再弹框
- [x] **修改主密码（R7）**：旧/新/确认三字段掩码，校验后 Argon2id 新 salt 重加密、0600 临时文件 + `.bak` + 原子 rename、失败清理、内存旧密钥清零
- [x] **空闲自动锁定（R7）**：`vault_auto_lock_secs`（0..=86400）任意输入刷新计时，超时清空 vault 与 SessionCreds、关闭敏感模态框并重排队凭据请求、活跃 SSH 保持连接、锁定模态框输入主密码解锁（错误提示、不绕过）；锁定期间凭据管理/导出/导入/改密被阻止
- [x] **加密导出 / 导入（R7）**：`src/export.rs` WTEX1（Argon2id + ChaCha20-Poly1305，16 MiB / 参数上限）；凭据明文仅在 AEAD 内；导出覆盖确认与 0600 原子写；导入需解锁 vault（含凭据包）、合并计划确认（凭据改名/主机覆盖/转发跳过/known_hosts/悬空引用清理/general 安全字段报告/keybindings/snippets 替换）；多文件原子提交与失败回滚
- [x] **WindTerm 会话导入（R10）**：`src/windterm.rs` `parse_windterm_sessions` / `parse_windterm_file` / `import_into_config`；容错解析 `profiles/*/terminal/user.sessions` 等结构，缺失/类型异常/未知字段中文警告，16 MiB 上限，按 host+port+user 去重，新 id 不覆盖已有主机；**绝不导入或解密密码/口令/加密字段**（计数并提示「请绑定 wtui 凭证」）；`wtui import windterm <dir-or-file> [--dry-run]` CLI 子命令接入（仅导入主机、dry-run 不写盘、原子保存配置）
- [x] **CLI 非交互模式（R9）**：`hosts list`（不解锁 vault）、`exec`（stdout/stderr 分流、退出码/信号/超时契约、`--request-pty`、`--identity`、`--timeout`）、`cp`（SFTP 原子临时文件、目录递归、`--force`、进度 stderr）、`forward`（Local/Dynamic/Remote 前台运行、Ctrl+C 清理）、`import windterm`；全局选项可前后置；延迟解锁、主密码/代理认证来源优先级、`--proxy` userinfo 拒绝与优先级、不引入 `--ask-pass`；README 单列退出码契约
- [x] **跨平台按键适配与输入语义（v0.6 批次 B）**：`src/platform.rs` 终端分类（Apple Terminal / iTerm2 / kitty / WezTerm / Ghostty / tmux / screen / generic / unknown）与 `WTUI_*` 探测；`?`/`H` 只读诊断（不回显原始环境值）；`Cmd`/`Super`/`Win` 平台标签统一用于状态栏、提示栏、帮助与报错；特殊键 xterm 修饰编码与 AltGr 直通；保留剪贴板快捷键（`Ctrl+Shift+C/V`、平台 Super+C/V）与窗口 `Esc` 冲突校验；`Super` 模式下分屏使用 `Mod+Shift+v/b`，`Ctrl+Shift` 模式下改用 `Ctrl+Alt+Shift+v/b`；Windows 未支持（仅标签抽象，不在 v0.6 发行范围）
- [x] **macOS 真机验证清单（R15）**：`docs/MACOS_TEST_CHECKLIST.md` 覆盖 Homebrew 安装/默认路径、Cmd+C/V 与 Ctrl+Shift+C/V、pbcopy/pbpaste、Terminal.app/iTerm2 右键与 Ctrl+左键、拖选、resize、菜单/会话栏点击、中文输入、快捷键覆盖、SFTP/转发/代理/CLI 冒烟与 `brew test wtui`；macOS 真机待验证，不阻塞 Linux 自动验收

---

## 8. 安全说明

* 主密码只用于派生密钥，**从不落盘、不进日志**。
* 凭据以 AEAD 加密存放，文件权限 0600；配置与凭据分文件存放。
* 所有错误信息都不包含密码内容；`ConnectRequest` / `CredentialAnswer` / `SessionCreds` / `SshFailure` / `Vault`
  的 `Debug`/显示实现都对密码与口令做了脱敏；测试里使用的都是一次性随机密码。
* 界面上的密码/私钥口令输入（凭证编辑、手动密码、私钥口令）一律以 `*` 掩码显示；凭证列表只显示“已存/未存”。
* 主机密钥采用 TOFU 并在不一致时**拒绝连接**；认证成功后的接受事件通过结构化事件回传并合并保存一次配置。
* 会话凭据（`CredentialAnswer.secret`、`SessionCreds` 的登录密码 / 私钥口令 / 跳板机凭据 / 代理用户名与密码）仅保存在内存的
  `Zeroizing<String>` 中，关闭/丢弃时清零；凭据选择弹窗与请求队列不会自动读取或发送未选择过的密码，自动重连也不会静默加载
  未选择过的凭据库密码。
* 代理 URL 禁止包含 userinfo（任何 `@` 直接拒绝且错误信息不回显原始 URL）；代理认证优先使用凭据库命名凭证引用
  （`proxy_auth_ref` / `general.ssh_proxy_auth_ref`），交互输入的代理用户名+密码只存当前会话内存、不写配置；
  代理 URL、用户名与密码不会出现在日志、状态栏、错误文本或测试快照中。
* 握手阶段底层流包装为 `GuardedStream`：连接超时或取消会唤醒并关闭底层 socket，避免 russh 内部任务残留；
  凭据等待不设 300 秒硬超时，由会话取消中止。
* 端口转发规则文件 `forwards.toml` 只保存规则元数据，不保存任何密码或代理/SOCKS5 认证信息；Dynamic SOCKS5 仅提供无认证模式，默认只绑定 `127.0.0.1`（如需对外监听请自行确保网络边界安全）。
* 程序不会把密码写进 shell 历史、日志或崩溃信息。
* **主机密钥变更（R7）**：不匹配时拒绝连接并显示确认框（旧/新指纹、中间人攻击警告）；只有用户显式信任且 `known_hosts`
  当前值仍等于旧指纹时才更新保存并重连一次；保存失败回滚；取消/再次不匹配保持失败，不静默降级。
* **修改主密码 / 自动锁定（R7）**：主密码/新主密码/导出密码均不落盘、不进日志，输入框以 `*` 掩码，内存中导出密码使用 `Zeroizing<String>`；
  修改主密码使用新随机 salt 重加密并保留 0600 `.bak`；自动锁定会清空内存 vault 解密条目与全部 `SessionCreds`，关闭敏感模态框并重排队凭据请求，
  已建立的 SSH 会话不中断但重连需重新选择凭据，不会静默复用已清除的秘密。
* **加密导出/导入（R7）**：`WTEX1` 外层 AEAD 包裹配置、凭据和转发规则；凭据明文只在已解锁内存与外层密文内存在，**绝不写明文临时文件**；
  导出/导入文件写 0600 临时文件并 fsync，旧文件 `.bak`，导入多文件原子提交失败回滚；解密限制包 ≤16 MiB 与 Argon2id 参数上限（防 DoS）；
  导入时重新校验 `proxy_url`（拒绝 userinfo）、清理悬空引用/非法 proxy_jump，并在确认框列出安全相关 general 字段变化；所有错误/摘要不含密码明文。
* **WindTerm 导入（R10）**：解析器只读取主机字段（名称/地址/端口/用户名/认证方式/私钥路径），**绝不读取、解密或导入密码、口令、加密字段**，
  仅对检测到的敏感字段计数并提示「请绑定 wtui 凭证」；未知字段警告只输出字段名不输出字段值，警告/错误/摘要不含敏感原文；
  输入上限 16 MiB，嵌套深度/会话数上限防 DoS。
* 已知不足：TOFU 首次连接仍自动接受并记录指纹；之后若指纹变化，需要用户在确认框中人工核对新指纹后选择信任（更新并重连一次）
  或取消，不会自动信任，也可手动编辑 `config.toml` 的 `[known_hosts]`。

---

## 9. 已知限制

* 只支持 SSH-2（本项目未实现 SSH-1）。
* **Windows 未支持（不在 v0.6 发行范围）**：仅支持 Linux x86_64 与 macOS arm64；Unix 文件锁/0600 私有权限、剪贴板后端、信号与终端输入协议未移植，Windows 仅保留可编译的键名标签抽象（`Win`），不提供未验证运行时；非 Linux/macOS 剪贴板操作返回明确不支持错误。
* **macOS 真机待验证**：Linux 自动化验收已完成，macOS 真机上的 Homebrew 安装、`Cmd+C/V`、右键/Ctrl+左键、中文输入、窗口 resize、SFTP/转发/代理/CLI 冒烟与 `brew test wtui` 需按 [`docs/MACOS_TEST_CHECKLIST.md`](docs/MACOS_TEST_CHECKLIST.md) 手工确认（不阻塞 Linux 自动验收）。
* **R10 样本待复核**：WindTerm 导入基于公开已知 JSON 结构与合成夹具，已支持 macOS WindTerm 的 `session.*`/`ssh.*` 前缀字段与仅导入 SSH 协议会话；真实 macOS `user.sessions` 文件仍待用 `wtui import windterm --dry-run` 复核（只导入主机，不支持凭据解密）。
* **CLI 限制**：`wtui exec` 不转发 stdin、不提供 `--ask-pass`，参数按单空格拼接（引号请作为单参数传入）；`exec/cp/forward` 首次 TOFU 接受指纹但不写回 `config.toml`（仅使用 `[known_hosts]` 已有记录拒绝对不匹配指纹，`import windterm` 才保存配置）；`forward` 仅前台运行，Dynamic SOCKS5 仅无认证；`cp` 无断点续传/并行。
* 主机密钥首次连接自动写入指纹，之后不一致时拒绝连接并弹出确认框；信任需人工核对旧/新指纹后显式确认（每个会话最多信任重连一次，再次不匹配报错失败），也可手动编辑 `config.toml` 的 `[known_hosts]`。
* SFTP 上传使用内置**本地文件浏览器**（`u`），路径栏可输入绝对路径或 `~` 路径；下载默认落到 `download_dir`（默认 `~/Downloads`；目录不存在时回退 `$HOME` 并提示）。本地/远端符号链接均不跟随。
* 剪贴板**读取**没有 OSC 52 这样的兜底：在没有 `pbcopy`/`pbpaste`、`wl-paste`、`xclip`、`xsel` 的
  环境里（例如无显示的 SSH 会话）粘贴会明确报错；复制仍可用 OSC 52 兜底。Linux 中键粘贴优先读取 primary selection，失败或为空时回退普通剪贴板；macOS 无 primary selection，回退 `pbpaste`；Windows 不在 v0.6 发行范围，剪贴板不支持。
* macOS 上 `Cmd+C`/`Cmd+V` 可能被**外层终端截走**（Terminal.app 把 `Cmd+C` 当成发 `SIGINT`），
  此时请改用 `Ctrl+Shift+C`/`Ctrl+Shift+V`。
* macOS Terminal.app 等外层终端可能**截走鼠标右键**：请改用顶部菜单条里的对应命令，或 **Ctrl+左键** 打开上下文菜单（见 4.8）。
* 启用鼠标捕获后，**外层终端的原生拖选 / 右键菜单会被本程序接管**；复制请用内置拖选 + `Ctrl+Shift+C`/`Cmd+C`，
  需要外层终端原生选择时多数终端可按住 `Shift` 拖选（见 4.8）。
* 弹窗字段的**字符输入**仍依赖键盘（不提供系统输入法/文本框控件）；`TextInput` 与 `MasterPassword` 额外支持 `←`/`→`/`Home`/`End` 字符光标、光标处插入/退格与点击输入行定位，主机/凭据等表单字段的文字仍通过键盘输入。
* `modal_click_outside_closes` 默认 `false`（点击框外不关闭也不穿透）；开启后仅对非受保护弹窗按 Esc 取消，`Confirm` 点外仅取消，必须输入秘密/密钥的弹窗与各文本编辑器会忽略点外点击。
* 弹窗右键只在模态框矩形内生效并严格复用 Esc 语义（永不确认）；若 Esc 本身被忽略（如 `MasterPassword`），右键也忽略；表单编辑中右键先结束编辑并保留输入。
* 凭证名称要求唯一且非空、用户名非空；旧格式条目缺少用户名时需在编辑时补填用户名（连接时若用户名仍为空会回退 `host.username`）。
* 被主机引用的凭证不能删除，需要先编辑这些主机并解除绑定（或在主机编辑器里换绑/选择“不使用凭证”）。
* 旧 `vault.bin` 条目不会在启动时自动批量改写：读取时兼容为 `name` + 空 `username`，首次编辑保存后写成新格式。
* 不支持串口 / 串口转发 / 密钥代理（ssh-agent）。
* 端口转发的 Dynamic SOCKS5 **仅支持无认证方法 0x00**（不在 `forwards.toml` 保存认证信息）；不支持 UDP ASSOCIATE / BIND。Remote 转发地址匹配为精确字符串比较（`127.0.0.1` 与 `localhost` 不互认；`0.0.0.0`/`::`/空串按通配处理）；`forwards.toml` 规则校验要求绑定端口 1–65535（引擎与 CLI `forward -R ...:0:...` 支持 Remote 端口 0 由远端分配）；同一条规则的本地/远端监听同一时刻仅一个实例。
* 窗口尺寸变化后需要一帧才同步到远端（最多 60 ms）。
* 状态栏临时消息会自动过期（Info/Success 约 4 秒、Error 约 8 秒），过期后只保留固定字段与快捷键提示，不保留消息历史；需要复查的长错误请留意或重新触发。
* `PgUp`/`PgDn`/`Home` 在终端模式下默认被本地回滚占用（见 4.2、4.6）；命令模式终端焦点下 `PgUp`/`PgDn` 会直接发给远端，也可用配置改键或让它们同时发给远端。
* 自定义按键绑定通过 `config.toml` 的 `[keybindings]` 配置（设置面板不提供按键文本编辑器），可覆盖命令模式 `IntentId::ALL` 列出的 intent 与窗口 Mod intent（模态/菜单/终端模式单键不可覆盖）；非法、未知或冲突条目忽略并在启动/保存时于状态栏报错，冲突按配置顺序保留先写入者；保留剪贴板快捷键（`Ctrl+Shift+C/V`、平台 Super+C/V）及窗口层 `Esc` 绑定会被拒绝并提示冲突；回滚键组仍独立配置。
* 快捷片段仅支持纯文本（编辑器为单行输入，不通过界面插入换行；配置文件中可含换行但不得含 NUL），不经过 shell/变量展开；发送只针对当前活动且 Connected 的会话，无会话时仅提示；片段保存在 `config.toml`，批量导入/导出随配置包整体替换。
* 主机侧栏排序支持 `manual` / `name` / `recent`，可通过设置面板或 `config.toml` 的 `general.host_sort` 修改；收藏始终置顶，分组侧栏按组名不区分大小写排序（未分组最后），组内保持收藏置顶与 host_sort，不实现折叠；标签按逗号分隔、精确去重（区分大小写）；过滤前缀为精确匹配（`group:`/`tag:`）或仅 `is:fav`，非前缀整串子串匹配使用有效用户名（绑定凭证用户名优先，否则 `host.username`）与名称/地址/备注/分组/标签。
* 空闲自动锁定按主循环 tick 检查（约 60ms 粒度），只在本地清空凭据库内存与 `SessionCreds`，不主动断开已建立的 SSH 会话；锁定模态框不可用 `Esc` 绕过；`--no-vault` 或未启用凭据库时不启用自动锁定；配置值超范围启动报错并回退 0。
* 导出/导入包仅包含配置、凭据库条目与端口转发规则（不含 `forwards.toml` 之外的运行状态，也不含主机密钥之外的文件）；导入合并时 `[keybindings]`/`[[snippets]]` 整体替换，转发规则仅按 id 合并、无效 host_id 跳过；导入提交需要显式配置路径（无路径时报错），旧文件备份 `.bak` 会被后续操作覆盖；未启用凭据库时不能导出凭据；导入含凭据的包要求本地凭据库已启用且解锁。
* WindTerm 导入基于公开已知结构的假设（`profiles/*/terminal/user.sessions` 等 JSON 变体、合成夹具验证），已兼容 `session.*`/`ssh.*` 前缀字段（`session.target` 优先）且仅导入 SSH 协议会话（显式 Shell/非 SSH 跳过并计数），**真实 macOS WindTerm 文件仍需 `--dry-run` 复核**；已提供 `wtui import windterm <dir-or-file> [--dry-run]` CLI 子命令（仅导入主机，不导入/解密凭据），TUI 未添加菜单入口；不支持 WindTerm 的加密/凭据数据（一律跳过并计数提示）；同一 host+port+user 去重，新主机 id 形如 `windterm-<纳秒>-<序号>`，不覆盖已有主机。
* 阶段 1 的跳板机仅支持**单跳**：不支持多跳链式跳板（编辑器/导入校验会拒绝并给出中文错误）；`~/.ssh/config` 导入遇到多跳、嵌套跳板或 `ProxyCommand` 会跳过并报告。
* 代理仅支持 HTTP CONNECT（Basic 认证）与 SOCKS5（无认证 / 用户名密码）；不支持 HTTPS 代理、SOCKS4 或代理链；HTTP CONNECT 响应头上限 16 KiB，超时/格式错误报中文代理错误。
* CLI `--proxy <url>` 仅作用于直接拨号那一跳（优先于该跳 `proxy_url` 与 `general.ssh_proxy`；含 userinfo 拒绝），并与主机/全局代理配置共享认证来源规则（见 §2.5.2）；不支持 HTTPS 代理、SOCKS4、代理链或 TLS 代理。
* 交互式代理认证来源（无 `proxy_auth_ref`）每个连接尝试最多提示 1 次，再失败直接报代理错误；代理凭据不持久化到配置或凭据库。
* 自动重连只复用当前会话内存 `SessionCreds`；缺失凭据时重新弹窗，不会自动尝试凭据库中未选择的密码；重试间隔固定 2 秒，不提供指数退避。
* SFTP 传输为每会话串行队列（一次一个任务），不支持并行传输、断点续传、限速或覆盖策略的逐文件差异化选择（只有“全部覆盖/全部跳过”批次级记忆）；取消后通过重建 SFTP 会话恢复，旧 generation 的迟到事件会被丢弃。
* SFTP 递归上传/下载不跟随符号链接，目录深度上限 32 层；上传到当前远端目录时按本地 basename 创建/覆盖子目录内容，不提供任意远端目标路径输入（通过切换远端目录定位）。
* 本地浏览器中路径输入仍依赖键盘（鼠标可点击路径栏与条目/按钮）；隐藏文件开关不持久化到配置。
* 会话栏在总高度 < 8 行时隐藏；宽度不足时非活动 chip 可能被截断名称或省略，完整列表可用 `[`/`]`、`1`–`9` 或加宽终端查看。
* 动态快捷键提示栏受终端宽度限制：≤80 列只显示高优先级项并省略其余，81–120 列隐藏 priority 3 的低优先级项（如 g/G）以容纳 f/o/? 等，仍超出时剩余提示以 `…` 截断；完整键位可随时按 `?` 查看。
* 滚轮手势合并依赖主循环约 60ms 的 tick：滚轮批次在最后一次滚轮事件后约一个 `wheel_gesture_quiet_ms` 静默窗口（默认 145ms，最多多等一个 tick）应用；`wheel_scroll_lines`/`wheel_gesture_quiet_ms` 超出范围时启动状态栏报中文错误并回退默认值（3 / 145）。响铃仅在状态栏显示提示（1 秒内多次合并显示一次，不发声）；alt screen 中滚轮仍按终端网格显示偏移处理。
* 列表过滤是不区分大小写的子串匹配（不支持正则 / 模糊匹配）；过滤输入只作用于侧栏主机列表与 SFTP 文件列表，终端焦点按 `/` 只给提示不开启过滤；列表过滤不改变主机 / 文件顺序。
* 上下文帮助按行滚动，若窗口极窄导致长说明自动折行，滚动位置以折行后的行数计；完整手册 `/` 搜索支持 Enter/`n` 正向循环回绕、`N` 反向循环并显示 `匹配 k/n`，无匹配提示且不移动，搜索不做高亮/正则/多词语义；`?` 速查不启用搜索，绑定列表被截断时显示「仅显示常用项，完整见 H 或 F1」；当前打开的菜单 / 模态框不参与上下文帮助生成。
* **终端双击选词**只选单行连续词，词边界为 Unicode 字母/数字（含中文）与 `_ . / : - ~ @`，空白及其它标点视为分隔；不实现三击选行，仅已连接会话同格双击才选词，占位页双击仍优先触发连接。
* **拖选自动滚动与失焦兜底**：鼠标越出终端上下边缘时每个约 60ms tick 自动滚 2 行；Esc 取消拖选清空选区、取消分割拖动恢复拖动前比例；超过 2 秒无新拖动事件或收到 `FocusLost` 自动结束（拖选保留当前文本，分割拖动恢复原比例）。不支持终端不产生 `FocusLost` 时依赖 2 秒兜底。
* **最大化与容器焦点**：`Mod+f` 仅缩放当前可见 Pane，状态栏显示 ` ZOOM `、单 Pane 显示右上角徽标、多 Pane 标题带 `[ZOOM]`；最大化下方向键只退出缩放并保留当前焦点，其它窗口键按既有语义执行；`Mod+a` 只做 Pane ↔ active 叶子往返，不提供逐级祖先循环；容器焦点高亮只在容器可见时生效。
* **远端鼠标转发**在 v0.6 不支持：鼠标事件始终由本程序本地处理，不向远端 PTY 发送 `?1000h`/`?1002h`/`?1003h`/`?1006h` 等鼠标协议，也不新增远端鼠标输入路径。
* v0.6 的 `theme`/主机色块/`color_mode` 三者解耦；主机/组自定义 `#RRGGBB` 按外层终端 `COLORTERM`/`TERM` 能力降级，`color_mode` 只控制远端 PTY/输出。`persist_scrollback_lines` 默认 0，开启后回滚纯文本可能含敏感输出，文件权限 0600；`workspace.json` 默认直接恢复占位、不自动连接，`restore_auto_connect` 仅对安全公钥候选自动连接。
* 增强键盘协议只在 kitty/WezTerm/Ghostty/foot 环境标记或显式 `WTUI_KEYBOARD_PROTOCOL=kitty|kitty-enhanced` 时探测/尝试 push，避免普通终端等待探测超时；`WTUI_SUPER_KEYS=1/0` 具有最高优先级。`auto` 仅在协议实际启用成功或显式环境覆盖时选择 Super，探测或 push 失败静默回退 Alt，不通过“丢键”猜测。终端分类、生效 Mod、原因与建议在 `?` 速查和 `H` 手册的「终端与按键适配」章节只读显示（不回显原始环境值）。真实 kitty/WezTerm/Ghostty/foot/Terminal.app/iTerm2 的 Mod 可达性与协议恢复仍按 `docs/MACOS_TEST_CHECKLIST.md` §11 手工矩阵复核，不阻塞 Linux 自动验收。
* 嵌套 Tabbed/Stacked 标题条支持单击切换与右键/`Mod+[`/`Mod+]` 循环；暂未实现标题 `✕` 或中键关闭（关闭 Pane/Tab 仍用 `Mod+Shift+q/x`、命令模式 `w` 或会话栏 `✕`）。
* 工作区栏 `● ` 仅表示该工作区绑定 Pane 存在 `Connected / Authenticating / Reconnecting` 会话；`Pending`、`Disconnected`、`Failed` 不显示。未读消息没有事件源，尚未定义/实现。
* **AltGr 与 Ctrl+Alt 窗口 Mod 的取舍**：现代终端无法仅凭 modifier 区分 AltGr 与真实 Ctrl+Alt；`encode_key` 优先把 `CONTROL|ALT` + 可打印字符按字符本身（UTF-8、无 ESC、非 C0）发送，但 `window_mod_key = "ctrl+alt"` 且 `window_mod_in_terminal = true` 时已注册的 `Ctrl+Alt+h/j/k/l` 等窗口键仍会优先拦截，欧洲键位建议选 `Alt` 或 `Super`。
* `Mod=Alt`/`Ctrl+Alt` 分屏使用 `Mod+v/b`；`Mod=Super` 时 `Mod+v/b` 统一改为 `Mod+Shift+v/b` 别名；`Mod=Ctrl+Shift` 时 `Ctrl+Shift+v/b` 被保留的粘贴快捷键抢占，分屏改用 `Ctrl+Alt+Shift+v/b`，`Mod+Shift+space` 不受影响。
* 退出确认统计 `Pending / Authenticating / Connected / Reconnecting` 记录；`Disconnected` / `Failed` 记录不计入。
* 回滚搜索仅做**单行内**不区分大小写子串匹配（不支持正则、跨行查询或循环历史搜索）；alt screen 中只扫描当前屏幕；匹配基于网格坐标，新输出继续写入时可能使已有行号位移，重新输入查询词即可刷新。
* URL 识别仅支持 `http://`、`https://`、`ssh://`、`sftp://`、`mailto:` 这几种 scheme（不识别 `ftp://`、裸域名或 OMARC/OSC 超链接），只在单行内匹配；尾部标点/不配对括号会被清理，URL 内配对的括号保留。Ctrl+左键打开仅在命令模式且未拖动时触发，终端模式/模态框/菜单展开时不触发；`o` 仅处理当前视口（不扫描回滚历史），去重后的多个 URL 通过滚动列表选择。opener 以程序名/路径 + 单个 URL 参数直接启动，不经过 shell；`WTUI_OPENER` 仅作为程序路径（不支持附带参数）；等待上限 2 秒（超时会杀掉子进程），失败回退剪贴板复用现有剪贴板后端（无可用剪贴板时同样报错）；`ssh://`/`sftp://`/`mailto:` 的打开效果取决于本机 opener/桌面环境配置。

---

## 10. 测试

完整的功能点测试报告见 **[docs/TEST_REPORT.md](docs/TEST_REPORT.md)**。

常用命令：

```bash
cargo test                    # 全部 693 个测试（见 docs/TEST_REPORT.md 顶部与 §27 批次 C 汇总）
cargo test --lib              # 库单元测试（配置/会话/代理/保活/会话栏/凭据/keymap/keys/平台终端探测/转发/SFTP/滚动/搜索/滚轮/响铃/URL/导出导入/WindTerm/CLI/i3 树/持久化/主题/颜色/批次 A/B/C 等）
cargo test --bin wtui         # 主程序单元测试（关闭/断开/重连/定时器/导入/凭据/跳板/代理/SFTP 动作/恢复自动连接/占位 Tab 切换/键盘协议与工作区关闭）
cargo test --test jump_integration        # 跳板机双 sshd、双 TOFU、Jump 角色密码提示、跳板指纹不匹配（3 个）
cargo test --test proxy_integration       # 模拟 HTTP/SOCKS5 代理、407/认证重试/大响应头/超时、ProxyJump+代理（6 个）
cargo test --test keepalive_integration   # 真实 sshd 短保活不误断、超时不误杀凭据等待、加密私钥口令、自动重连流转（4 个）
cargo test --test ssh_integration     # SSH 连接 / key 认证 / resize / 主机密钥 / GuardedStream 超时取消 / 事件模型（8 个）
cargo test --test sftp_integration    # SFTP 兼容客户端上传 / 下载 / 目录操作（2 个）
cargo test --test transfer_integration   # R5 传输引擎：递归/原子替换/权限/覆盖策略/取消保留目标/重建后续传（5 个）
cargo test --test sftp_ui             # R5 界面：本地浏览器/覆盖确认/进度与 Esc 取消/通用滚动窗口/鼠标映射/失败消息（15 个）
cargo test --test sftp_workflow       # R5 App 级真实 sshd 工作流：上传下载递归/覆盖批量/重命名/取消重建/队列推进/恢复 cwd/会话切换（7 个）
cargo test --test forward_integration # R4 端口转发 Local/Dynamic/Remote/生命周期集成（6 个）
cargo test --test forward_ui          # R4 端口转发菜单/管理/编辑/主机选择界面（8 个）
cargo test --test password_prompt     # 密码认证 + 凭据请求 + 命名凭证/旧 host_id 凭据认证（6 个）
cargo test --test ui_tests            # TestBackend 界面断言 + 占位/只读 + 凭证 + 会话栏/切换/关闭 + key bar/帮助搜索/过滤/退出确认 + 搜索/响铃/URL + v0.6 分组色块/设置/主题/占位恢复 + 终端诊断/平台标签回归（68 个）
cargo test --test mouse_menu          # 菜单条 / 上下文菜单 / 弹窗点击 + 凭证 + 过滤后鼠标映射/退出确认 + 片段/主机密钥/导出导入点击（40 个）
cargo test --test r7_integration      # R7 真实 sshd：主机密钥变更确认→信任→known_hosts→重连成功；自动锁定保持活 SSH 会话（2 个）
cargo test --test cli_integration      # R9 真实二进制 + 临时 sshd：hosts list/import windterm（含真实 WindTerm 前缀字段 52→45 与 52→39 重复去重夹具）/exec/cp/forward 与退出码契约（8 个）
cargo test --test jump_integration    # 跳板机（3 个） / proxy_integration（6 个） / keepalive_integration（4 个）
cargo test --test ssh_integration     # SSH 连接/认证/resize/主机密钥/事件模型（8 个） / password_prompt（6 个）
cargo clippy --all-targets -- -D warnings   # 静态检查（0 warning）
cargo fmt --check              # 格式检查
cargo build --release
python3 scripts/pty_smoke.py --binary target/release/wtui   # 真实二进制 PTY 冒烟测试
```

集成测试会在**临时目录**里启动一个独立的 `/usr/sbin/sshd`（临时主机密钥、临时
`authorized_keys`、临时配置含 `AllowTcpForwarding yes` / `Subsystem sftp`、`127.0.0.1` 高位随机端口；
端口启动失败自动换端口重试最多 5 次），**不会修改系统 sshd 配置**，测试结束后进程与临时文件全部清理。
密码认证用例会临时创建带随机后缀的系统用户与一次性随机密码，经 `TestUser` 的 `Drop` 删除用户/家目录；
`tests/common` 还提供监听 `127.0.0.1:0` 的 echo/普通 TCP 服务辅助。PTY 冒烟脚本也使用临时
`HOME` / `XDG_CONFIG_HOME`，绝不写真实用户目录；脚本覆盖连接、会话栏、SFTP 面板与本地浏览器基本流程。

---

## 11. 项目结构

```
src/
  main.rs        入口：命令行、终端初始化、事件循环、动作执行
  lib.rs         模块导出
  app.rs         应用状态机、事件 → 动作、菜单与鼠标命中测试
  ui.rs          ratatui 绘制（终端 / 侧栏 / SFTP / 动态快捷键提示栏 / 状态栏 / 菜单覆盖层 / 模态框）
  keymap.rs      单一按键绑定表（上下文 / 显示键 / 匹配 / 动作 / 中文提示 / 显示与可用谓词；窗口 Mod 分屏别名、冲突校验、终端诊断与帮助生成）
  menu.rs        顶部菜单条与右键上下文菜单的菜单定义（命令 / 文案）
  config.rs      配置（TOML）、凭据配对迁移、分组/颜色、PTY TERM/color_mode
  fsutil.rs      0600 原子写、0700 目录、配置目录 .lock 单实例写锁（Unix/macOS；Windows 未移植）
  workspace.rs   i3 风格工作区树（arena/ContainerId/binary Split/Tabbed/Stacked/PaneId）
  persist.rs     workspace.json 恢复、损坏备份、纯文本 scrollback、防抖保存
  theme.rs       6 套 TUI chrome 主题常量
  color.rs       主机/组颜色解析与外层终端 24-bit/256 降级
  vault.rs       凭据保险库（Argon2id + ChaCha20-Poly1305；改主密码轮换/备份/合并编码）
  export.rs      R7 加密配置导出/导入（WTEX1 容器、合并计划、多文件原子提交与回滚）
  snippet.rs     R8 快捷命令片段模型、校验与 bracketed paste 编码
  windterm.rs    R10 WindTerm 会话 JSON 容错解析与导入合并（不含任何密码/口令解密）
  cli.rs         R9 CLI 非交互子命令（hosts list / exec / cp / forward / import windterm）、延迟解锁与凭据来源、退出码契约
  ssh.rs         SSH 连接核心（GuardedStream / connect_over_stream / 直连 / 跳板 direct-tcpip / 代理拨号 / 保活映射）、认证、主机密钥 TOFU 与结构化事件
  proxy.rs       HTTP CONNECT / SOCKS5 代理 URL 解析、握手、认证与中文错误（脱敏）
  forward.rs     端口转发引擎（Local / Dynamic SOCKS5 / Remote 注册表与 handler 桥接）、规则配置与校验、错误限流
  transfer.rs    SFTP 传输引擎（递归规划、32KiB 分块、取消与限时关闭、原子临时文件/替换回退、覆盖策略、临时跟踪）
  scrolling.rs   通用垂直滚动窗口（选中保持可见、位置/总数、可见行→原始下标映射）
  session.rs     会话记录、状态机（Pending/Authenticating/Connected/Reconnecting/Disconnected/Failed）与凭据模型
  sftp.rs        `Arc<SftpSession>` 并发 SFTP 会话包装、目录操作、兼容旧 SftpClient
  term.rs        alacritty_terminal 集成、终端整屏渲染（`Term::damage()` 仅作库 API/测试）、颜色/样式映射、鼠标选区、BellListener 响铃标志、视口 URL 提取
  search.rs      终端回滚搜索（网格扫描、宽字符列映射、负行坐标、状态机与高亮查询）
  input.rs       滚轮手势合并 WheelReducer（静默窗口 / 方向翻转 / 打断 / 单批上限）
  url.rs         URL 识别/清理/去重/列范围、opener 构造与异步有界打开
  platform.rs    平台/终端能力探测与键名标签（macOS Cmd / Linux Super / Windows Win 标签抽象；TERM_PROGRAM/TERM 分类与 WTUI_* 探测）
  keys.rs        按键 → 远端字节序列编码器（xterm 特殊键修饰序列、AltGr 可打印直通、SUPER 不转发、bracketed paste）
  keybind.rs     按键解析与唯一匹配器（大小写语义 / KeyChord / 回滚键组 / 平台标签显示）
  clipboard.rs   剪贴板后端抽象（trait）+ macOS pbcopy / Linux wl-copy·xclip·xsel / OSC 52；非 Linux/macOS 明确不支持
  ssh_config.rs  ~/.ssh/config 解析与增强导入（多模式/通配符/跳板机创建复用/跳过报告）
  prompt.rs      终端外的主密码输入（不回显）
docs/
  ROADMAP.md     功能路线图与最终实现状态（v3.1 + R1–R15 实现总览与差异汇总）
  MACOS_TEST_CHECKLIST.md  R15 macOS 真机手工验证清单（待真机验证，不阻塞 Linux 自动验收）
  TEST_REPORT.md 功能点测试报告
tests/
  common/mod.rs  临时 sshd / TestUser（随机用户+一次性密码）/ echo 服务夹具
  ssh_integration.rs / sftp_integration.rs / password_prompt.rs / ui_tests.rs
  jump_integration.rs / proxy_integration.rs / keepalive_integration.rs  阶段 1 跳板/代理/保活重连集成测试
  forward_integration.rs / forward_ui.rs  阶段 2 R4 端口转发集成与界面测试
  transfer_integration.rs  阶段 2 R5 传输引擎集成测试（真实 sshd）
  sftp_ui.rs / sftp_workflow.rs  阶段 2 R5 SFTP 界面/鼠标/滚动与 App 级真实 sshd 工作流测试
  stage 3（R6 搜索 / R12 滚轮与响铃 / R11 URL）测试位于 src/search.rs、src/input.rs、src/url.rs、src/term.rs、src/app.rs 与 tests/ui_tests.rs
  mouse_menu.rs  菜单条 / 右键上下文菜单 / 弹窗可点击控件 / 凭证管理·编辑·选择鼠标测试 / resize 命中测试
  r7_integration.rs  R7 真实 sshd 主机密钥变更信任重连与自动锁定集成测试
  stage 4（R13 / R8 / R7 / R10）测试位于 src/{config,app,keymap,ui,export,vault,snippet,windterm}.rs、tests/{ui_tests,mouse_menu,r7_integration}.rs
  cli_integration.rs  R9 CLI（真实二进制 + 临时 sshd）：help/参数解析、hosts list 不解锁、import windterm、exec（输出/退出码/PTY/超时/信号/凭据/identity/KeyOrPassword/口令缺失）、cp（文件/目录/--force/临时替换）、forward（-L/-D/-R/Ctrl+C/绑定失败）
scripts/
  pty_smoke.py   真实二进制的 PTY 冒烟测试（含 SGR 鼠标点击菜单条、SFTP 面板与本地浏览器基本流程）
```

## 12. 许可

MIT

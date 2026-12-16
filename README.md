# windterm-tui

一个用 Rust 写的、类 [WindTerm](https://github.com/kingtoolbox/WindTerm) 的 **TUI SSH 客户端**。

* 左侧是当前 SSH 会话的**终端**（基于 `alacritty_terminal` 的完整 VT 模拟）；
* 右侧是可折叠的**主机列表侧栏**（`user@host:port`），**鼠标双击即可连接**；
* 内置 **SFTP 文件浏览器**（复用同一条 SSH 连接）；
* 凭据（密码 / 私钥口令）用 **Argon2id + ChaCha20-Poly1305** 加密后落盘，主密码保护。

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
│ 主机 alpha (root@1.2.3.4) 状态 已连接 目录 /home/user 焦点 终端 模式 命令 │
└────────────────────────────────────────────────────────────────────────┘
```

顶部还有一条可点击的**菜单条**（会话 / 主机 / 视图 / 帮助），主机和 SFTP 行支持**右键上下文菜单**，
所有主要弹窗都提供**可点击按钮 / 列表行**。

---

## 1. 安装与构建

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
| `--config <PATH>` | 指定配置文件，默认 `~/.config/windterm-tui/config.toml` |
| `--vault <PATH>` | 指定凭据库，默认 `~/.config/windterm-tui/vault.bin` |
| `--no-vault` | 不使用凭据库，也不提示主密码（只能私钥认证或手动输入密码） |
| `--verbose` | 打开日志（输出到 stderr） |

---

## 2. 配置位置

| 文件 | 内容 | 权限 |
| --- | --- | --- |
| `~/.config/windterm-tui/config.toml` | 主机列表、通用设置、**已知主机密钥指纹**（**不含任何密码**） | 0600 |
| `~/.config/windterm-tui/vault.bin` | 加密后的凭据（密码 / 私钥口令） | 0600 |

**配置与凭据分开存放**：配置文件里只有主机元数据与一个凭据条目 id（`credential_ref` /
`key_passphrase_ref`），真正的秘密只在加密后的 `vault.bin` 里。

### config.toml 示例

```toml
[general]
sidebar_visible = true
sidebar_width = 34
download_dir = "~/Downloads"
password_prompt_pattern = "(?i)(password|passphrase|密码|口令).*[:：]\\s*$"
show_hidden_files = false
scrolling_history = 10000

# 全局快捷键的前缀键（leader）。默认 ctrl+o；旧默认 ctrl+space 仍然可用。
leader = "ctrl+o"

# 本地回滚键组：这些键只做本地回滚查看，默认不发给远端。
scrollback_keys = ["pgup", "pgdn", "home"]

# 行滚动键组：MacBook 没有 PgUp/PgDn 时用来按行滚动。
scroll_line_keys = ["alt+up", "alt+down"]

# 是否把上面的回滚键同时发给远端（false = 只在本地回滚）。
send_scrollback_to_remote = false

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
credential_ref = "alpha"          # 凭据库中的条目 id
key_passphrase_ref = "alpha"
note = "生产机"
```

### 按键配置语法

`leader` / `scrollback_keys` / `scroll_line_keys` 都用同一套语法：

```
<修饰键>+<主键>
```

* 修饰键：`ctrl` / `control`、`alt` / `opt` / `option`、`shift`、`super` / `cmd` / `command` / `meta`，可组合；
* 主键：单个字母（`o`）、`space`、或功能键名（`up` `down` `left` `right` `home` `end` `pgup` `pgdn` `enter` `tab` `esc` `backspace` `insert` `delete` `f1`–`f12`）；
* **字母不区分大小写**：`"CTRL+O"` 与 `"ctrl+o"` 等价；
* `leader` 只允许 `Ctrl+某键`（例如 `ctrl+o`、`ctrl+space`、`ctrl+b`）。

配置非法时**回退到默认值**（leader 回退为 `ctrl+o`），并在状态栏给出明确的错误提示，
不会导致程序无法启动；回滚键组里非法的条目会被跳过，其余条目照常生效。

### 凭据库

* 首次启动会提示 **设置主密码**（直接回车 = 不启用凭据库）。
* 之后每次启动都会提示 **主密码** 解锁；主密码错误会明确报错，不会崩溃。
* 文件格式：`magic("WTV1") | 版本 | Argon2id 参数 | salt(16B) | nonce(12B) | ChaCha20-Poly1305 密文`。
* KDF：**Argon2id**（m=19 MiB, t=2, p=1）→ 32 字节密钥；AEAD：**ChaCha20-Poly1305**。
* 密钥与明文凭据在内存里 `zeroize`，**任何日志、报错、git 历史里都不会出现密码**。

---

## 3. 界面说明

| 区域 | 说明 |
| --- | --- |
| 顶部菜单条 | 屏幕顶部 1 行可点击菜单：**会话 / 主机 / 视图 / 帮助**。单击展开下拉菜单（覆盖层，不破坏底层内容），支持方向键 + Enter 与 Esc 关闭 |
| 主区域 | 当前会话的终端。渲染远端输出（含 16/256/truecolor、粗体/斜体/下划线/反色、宽字符、alt screen、光标形状）。支持**鼠标拖选文本**（选区高亮） |
| 右侧侧栏 | 主机列表。`●` 表示该主机已有活动会话。`<leader> h` 折叠/展开；获得焦点时标题显示 `▶ 主机` 且边框高亮；**右键 / Ctrl+左键**打开上下文菜单 |
| SFTP 面板 | 位于终端区下方，`<leader> s` 开关。与终端**复用同一条 SSH 连接**（另开 `sftp` 子系统通道）；获得焦点时标题显示 `▶ SFTP` 且边框高亮；行上**右键 / Ctrl+左键**打开上下文菜单 |
| 状态栏 | 当前主机 / 连接状态 / 当前目录 / **焦点面板** / **键盘模式（命令 / 终端）** / 最近一条消息 / 快捷键提示（提示里显示**当前生效的 leader**） |
| 模态框 | 主密码、凭据列表、主机编辑、确认框、文本输入、帮助；主要按钮与列表行可点击（见 4.8） |

---

## 4. 按键说明

### 4.1 leader 键

全局快捷键统一挂在 **leader 键**之后。

* **默认 leader = `Ctrl+O`**（macOS 上 `Ctrl+空格` 常常被输入法 / 系统快捷键占用，`Ctrl+O` 更安全）；
* leader 键**可以在 `config.toml` 里改**（`[general] leader = "..."`），旧默认 `Ctrl+空格` 仍然可用：
  `leader = "ctrl+space"`；
* leader 键本身**不会**被转发到远端；按下 leader 后如果紧跟的键不是有效命令，该键会被丢弃（不会误发给远端）。

下表里的 `<leader>` 代表**当前配置生效的** leader 键（默认 `Ctrl+O`）：

| 组合 | 功能 |
| --- | --- |
| `<leader> h` | 显示 / 隐藏主机侧栏 |
| `<leader> s` | 显示 / 隐藏 SFTP 浏览器 |
| `<leader> f` | 在所有可见面板间循环切换焦点（终端 → 侧栏 → SFTP → 终端；隐藏面板跳过） |
| `<leader> n` | 新建主机 |
| `<leader> e` | 编辑当前选中的主机 |
| `<leader> d` | 删除当前选中的主机（带确认框） |
| `<leader> i` | 导入 `~/.ssh/config` |
| `<leader> p` | 设置当前主机的**登录密码**（加密存入凭据库） |
| `<leader> k` | 设置当前主机的**私钥口令**（加密存入凭据库） |
| `<leader> r` | 重连当前会话 |
| `<leader> x` | 断开当前会话 |
| `<leader> q` | 退出程序 |
| `<leader> ?` | 显示帮助 |
| `<leader> Tab` | 把**真实的 Tab** 发送给远端 |
| `<leader> PgUp/PgDn` | 把**真实的 PgUp/PgDn** 发送给远端 |

### 4.2 Vim 式键盘模式与焦点切换

程序启动后默认处于 **命令模式（Command）**，可按 Vim 习惯导航界面；按 `i`（或终端焦点下 `Enter`）进入
**终端模式（Terminal）** 向远端输入。状态栏始终显示当前 `焦点` 与 `模式（命令 / 终端）`；当前获得焦点的
侧栏 / SFTP 面板标题带 `▶` 标记且边框变黄。

**可见面板与焦点循环**：只有**可见**的面板参与焦点循环（侧栏由 `sidebar_visible` 决定，SFTP 由
`sftp_visible` 决定，终端始终可见）。顺序固定为 **终端 → 侧栏 → SFTP → 终端**，隐藏的面板会被跳过，
不会再出现“有 SFTP 时跳过侧栏”的问题。`<leader> f` 使用同一循环。

#### 命令模式（默认）

按键只做本地界面操作，**不会发给远端**：

| 按键 | 功能 |
| --- | --- |
| `h` / `←`、`l` / `→` | 在可见面板间移动焦点（上一个 / 下一个；有 SFTP 时也参与循环）。**例外**：SFTP 焦点下 `h` 保留为“隐藏文件开关”，可用 `←` / `Tab` / `Shift+Tab` 离开 SFTP |
| `j` / `k` | 侧栏主机列表、SFTP 列表上下移动选中项；焦点在终端时做本地回滚行（`k` 向上 / `j` 向下） |
| `g` / `G` | 列表跳到顶 / 底；终端焦点时回滚到最早 / 最新输出 |
| `i` | 进入**终端模式**（并把焦点移到终端） |
| `Enter` | 焦点在终端：进入终端模式；焦点在侧栏：连接选中主机并进入终端模式；焦点在 SFTP：进入目录 / 下载 |
| `Esc` | 向当前活动会话发送**原始 ESC 字节 `0x1b`**（方便退出远端 vim 的 insert 等）；没有会话时无操作 |
| `[` / `]` | 上一个 / 下一个会话（替代原来的 `Tab` 切会话） |
| `Tab` / `Shift+Tab` | 在所有可见面板间正向 / 反向循环焦点 |
| `a` / `e` / `d` | 焦点在侧栏时：新增 / 编辑 / 删除主机 |
| SFTP 快捷键 | 焦点在 SFTP 时保留原有 `u` `d` `n` `r` `x` `h` `f` `.` `Backspace` `Enter`（见 4.4） |
| `<leader> …` | 全部 leader 快捷键在命令模式和终端模式下都可用（见 4.1） |
| 复制 / 粘贴 | `Ctrl+Shift+C/V`、`Cmd+C/V` 在两种模式下都可用 |
| 鼠标 | 菜单条、右键上下文菜单、双击主机连接、拖选与滚轮照常工作 |

#### 终端模式（Terminal）

所有按键按原规则编码后发给远端（普通字符、`Ctrl+字母`、`Alt+键`、方向键、功能键、`Tab`、`Backspace` 等）：

| 按键 | 功能 |
| --- | --- |
| 普通字符 / `Ctrl+字母` / `Alt+键` / 方向键 / 功能键 | 按 VT 规则编码发送（方向键遵循远端 application cursor mode） |
| `Enter` `Tab` `Backspace` `End` `Insert` `Delete` `F1`–`F12` | 编码后发送给远端（**`Tab` 是真实 Tab**，用于 shell 补全等） |
| `Esc` | **只退出回命令模式，不发给远端** |
| `PgUp` / `PgDn` | **本地回滚查看**（10 行 / 页），默认不发给远端（键组可配置，见 4.6） |
| `Home` | 回滚到最早（100000 行），默认不发给远端 |
| `Alt+↑` / `Alt+↓` | **按行回滚**（MacBook 没有 `PgUp`/`PgDn` 时用），键组可配置 |
| `Ctrl+Shift+C` / `Cmd+C` | 复制选区文本到剪贴板 |
| `Ctrl+Shift+V` / `Cmd+V` | 从剪贴板粘贴（远端开了 bracketed paste 时带标记） |
| `<leader> …` | leader 快捷键仍可用（leader 本身不发给远端） |
| 鼠标 | 左键点击终端区域只更新焦点，**不切换模式**；拖选文本、滚轮回滚照常；双击主机或侧栏 `Enter` 连接后进入终端模式 |

> **如何给远端发真正的 ESC？** 终端模式下按 `Esc` 会先退回命令模式（不发送）；再按一次 `Esc`
> 就在命令模式下把原始 `0x1b` 发给远端。也就是“连按两次 Esc”：第一次退出模式，第二次发给远端。
>
> **如何切换会话？** 在命令模式下按 `]`（下一个）或 `[`（上一个）；原来的 `Tab` 已改作焦点循环。
>
> **如何切换焦点？** 在命令模式下按 `h` / `l`、`←` / `→`、`Tab` / `Shift+Tab` 或 `<leader> f`。
>
> **取舍说明**：`PgUp` / `PgDn` / `Home` 默认被占用为本地回滚键。
> 如果远端程序（如 `less`）需要这些键，可以用 `<leader> PgUp/PgDn` 发送真实按键，
> 或把 `[general] send_scrollback_to_remote` 设为 `true`（既本地回滚、也发给远端）。

### 4.3 侧栏（命令模式，焦点在侧栏）

`j`/`k` 或 `↑`/`↓` 选择，`g`/`G` 跳到首 / 尾，`Enter` 连接并进入终端模式，`a` 新增，`e` 编辑，
`d` 删除；按 `l` / `→` / `Tab` 切换离开侧栏。

### 4.4 SFTP（命令模式，焦点在 SFTP）

| 按键 | 功能 |
| --- | --- |
| `Enter` | 进入目录 / 下载选中文件 |
| `j` / `k` 或 `↑` / `↓`，`g` / `G` | 上下移动 / 跳首尾 |
| `u` | 上传（输入本地文件路径） |
| `d` | 下载到下载目录 |
| `n` | 新建目录 |
| `r` | 重命名 |
| `x` | 删除（带确认框） |
| `h` | 显示 / 隐藏隐藏文件（保留原有快捷键，因此在 SFTP 中不用 `h` 移动焦点） |
| `f` | 刷新 |
| `.` / `Backspace` | 上一级目录 |
| `l` / `→` / `Tab` / `Shift+Tab` | 切换焦点（`Esc` 在命令模式下是发送原始 ESC 给终端，不再用于离开 SFTP） |

### 4.5 模态框

* 凭据列表：`↑`/`↓` 选择，`Enter` 确认，`Esc` 取消；**鼠标单击某行即选中并确认发送该凭据**（包括“手动输入密码…”行）。
* **主机编辑 / 新建主机**：
  * `↑`/`↓` 或 `Tab`/`Shift+Tab` 选字段，`Enter` 进入字段编辑（认证方式字段按 `Enter` 循环切换），
    **`Ctrl+S` 在编辑状态和非编辑状态下都能保存**（编辑时不会把 `s` 插入字段），其它 `Ctrl`/`Alt` 组合不会插入字面字符。
  * **`Esc` 语义**：正在编辑字段时，第一次 `Esc` **只结束当前字段编辑并保留刚输入的内容**；再按一次 `Esc`
    （非编辑状态）才取消并关闭模态框。新建主机默认处于名称字段编辑中，所以同样是“第一次 Esc 结束编辑，第二次取消”。
  * **保存校验**：主机地址不能为空、端口必须是 `1..=65535` 的整数、用户名不能为空；校验失败时模态框保持打开，
    在弹窗内以红字显示中文错误（不会静默用默认端口 22 保存错误数据）。新建主机成功后侧栏会自动选中新主机。
  * 编辑已有主机保存时会**保留** `credential_ref` / `key_passphrase_ref`（凭据库引用不会被清空）。
  * **鼠标可单击字段行切换选中，也可点击“保存”/“取消”按钮**（点击“保存”同样会校验，失败时保留弹窗并显示错误；文本输入仍用键盘）。
* 文本输入：直接输入，`Enter` 提交，`Esc` 取消；**可点击“确定”/“取消”按钮**。
* 确认框：`Enter`/`y` 确认，`Esc`/`n` 取消；**“确定”/“取消”按钮可点击**。
* 帮助 / 关于弹窗：`Esc`/`Enter`/`q` 关闭；**“关闭”按钮可点击**。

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
* 非法条目会被跳过，并在状态栏提示错误，其余条目照常生效；
* 想让某个键回到“发给远端”的行为，把它从两组里删掉即可。

### 4.7 macOS 说明

macOS 上有几个和 Linux 明显不同的地方，这里逐条说明：

| 主题 | 说明 |
| --- | --- |
| **leader 键** | 默认用 `Ctrl+O` 而不是 `Ctrl+空格`：`Ctrl+空格` 在 macOS 上被输入法 / 系统键盘导航占用，常常按不到。想用旧默认就写 `leader = "ctrl+space"` |
| **复制 / 粘贴** | `Cmd+C` / `Cmd+V` 都会接到 windterm-tui 的复制 / 粘贴；但**外层终端（Terminal.app、iTerm2 等）可能先截走 `Cmd+C`/`Cmd+V`**（Terminal.app 里 `Cmd+C` 是发 `SIGINT`）。被截走时请改用 `Ctrl+Shift+C` / `Ctrl+Shift+V` |
| **剪贴板依赖** | macOS 用系统的 `pbcopy` / `pbpaste`（macOS 自带，无需安装）。命令不存在时会退回到 **OSC 52**（把转义序列交给外层终端写入剪贴板），粘贴则没有等价方案，会明确提示“剪贴板不可用” |
| **Option / Alt** | `Option+键` 仍然是 **ESC 前缀**编码（`Option+B` → `ESC b`），和 Linux 的 Alt 一致。注意 macOS 终端可能把 `Option+字母` 直接显示成特殊字符（`Option+e` → `´`），这属于外层终端的行为 |
| **没有 PgUp / PgDn / Home** | MacBook 键盘没有 `PgUp`/`PgDn`/`Home`：用 `Alt+↑` / `Alt+↓` 按行回滚（默认已启用），或用滚轮；也可以在 `config.toml` 里把 `scroll_line_keys` 改成任意组合 |
| **Fn 键** | `Fn+↑`/`Fn+↓` 在 macOS 上通常是翻页（Page Up/Down）而不是方向键；本程序按终端上报的键位处理，因此 `Fn+↑` 会走到 `PgUp`（本地回滚）这条路径 |
| **Command 键** | `Cmd+任意键` 组合**不会**被当作普通输入发给远端（否则 `Cmd+C` 会在远端变成 `Ctrl+C` 甚至乱码）；`Cmd+C`/`Cmd+V` 单独接到复制 / 粘贴 |
| **Ctrl+空格** | 在装了中文输入法的 macOS 上 `Ctrl+空格` 通常是**切换输入法**，会被系统截走 —— 这也是默认 leader 改成 `Ctrl+O` 的原因 |
| **鼠标拖选** | 终端区域按住左键拖动即可选中文字（选区高亮），然后 `Cmd+C` 或 `Ctrl+Shift+C` 复制 |
| **鼠标右键** | Terminal.app 等可能截走右键事件：此时用顶部菜单条里的对应命令，或 **Ctrl+左键**打开上下文菜单（见 4.8） |

### 4.8 鼠标菜单、右键上下文菜单与弹窗点击

#### 顶部菜单条

屏幕顶部（第 1 行）是可点击的菜单条，不占用状态栏，终端区域相应下移 1 行：

| 菜单 | 菜单项 |
| --- | --- |
| **会话** | 重连、断开、退出 |
| **主机** | 新建、编辑、删除、导入 `~/.ssh/config`、设置登录密码、设置私钥口令 |
| **视图** | 显示/隐藏主机侧栏、显示/隐藏 SFTP、切换焦点 |
| **帮助** | 帮助/按键说明、关于 |

操作规则：

* 鼠标单击菜单名展开下拉菜单；再次单击同一菜单名关闭；单击其他菜单名可直接切换；**单击菜单外任意处关闭**（这次点击不会穿透到底层控件）。
* 键盘：菜单打开后 `↑`/`↓` 选择菜单项、`←`/`→` 在顶部菜单间切换、`Enter` 执行、`Esc` 关闭。
* 菜单是**覆盖层**：用 ratatui `Clear` 清背景并画边框，弹在终端 / 侧栏之上而不破坏底层内容。
* 每一帧计算并记录菜单条与菜单项的命中矩形（`Layout.menu_bar_items` / `Layout.menu_items`），**终端 resize 后下一帧会按新尺寸重新计算**。
* 旧的全部 leader 快捷键仍然可用；状态栏的快捷键提示保持不变。

#### 右键上下文菜单

* **主机列表项右键**（或 Ctrl+左键）：连接、编辑、删除、设置登录密码、设置私钥口令、**复制地址**
  （把 `user@host:port` 复制到剪贴板，复用现有剪贴板后端；失败时在状态栏给出错误提示）。
* **SFTP 文件列表项右键**（或 Ctrl+左键）：下载、上传（输入路径）、重命名、删除（确认）、新建目录、刷新、隐藏文件开关。
* 右键使用 crossterm 的 `MouseButton::Right`；上下文菜单同样是带边框的覆盖层，并记录每项矩形做命中测试。
* 右键会先选中对应行：主机行更新 `selected_host`，SFTP 行更新面板选中项并把焦点切到 SFTP。
* **外层终端截走右键时的替代入口**（如 macOS Terminal.app）：
  1. 使用顶部菜单条里的对应命令（主机菜单已覆盖新建/编辑/删除/导入/设置登录密码/设置私钥口令）；
  2. 或按住 **Ctrl + 鼠标左键** 点击主机行 / SFTP 行，等价于右键打开上下文菜单。

#### 弹窗内的可点击控件

* **确认框**（删除主机 / 删除文件 / 断开等）：“确定”“取消”按钮可点击，分别等价于 `Enter`/`y` 与 `Esc`/`n`。
* **凭据选择列表**：**单击某一行即选中并确认发送该凭据**（等价于键盘选中后按 `Enter`），
  “手动输入密码…”那一行也可以点击；另有“取消”按钮。仍然**绝不自动发送**，必须由用户显式点击/按键。
* **主机编辑框**：字段行可点击切换当前选中字段（点击后退出文本编辑状态；按 `Enter` 再进入该字段编辑，文本输入仍走键盘）；
  “保存”“取消”按钮可点击（分别等价于 `Ctrl+S`（编辑态也可用）与取消）；点击保存同样会校验并显示中文错误。`Esc` 第一次结束字段编辑、第二次取消（见 4.5）。
* **文本输入框**：“确定”“取消”按钮可点击；**帮助弹窗 / 关于弹窗**：“关闭”按钮可点击。
* 模态框的按钮和行矩形记录在 `Layout.modal` 中；resize 后随重绘更新。模态框打开时点击框外/空白处不会穿透到底层界面。

#### 外层终端的鼠标捕获说明

* 程序启动时会启用鼠标捕获（crossterm `EnableMouseCapture`）。这会让**外层终端在捕获期间把鼠标事件交给本程序**，
  因此外层终端自身的原生拖选 / 原生右键菜单会被本程序的拖选、菜单、点击处理取代——这是终端程序的正常行为。
* 需要复制文本时，请使用本程序内置的**鼠标拖选 + 复制快捷键**（`Ctrl+Shift+C` / macOS `Cmd+C`）；
  如果确实要用外层终端的原生选择，多数终端支持按住 `Shift` 再拖选（具体行为取决于外层终端）。
* 如果外层终端（尤其是 macOS Terminal.app）截走了右键事件，使用顶部菜单条或 **Ctrl+左键** 替代（见上）。

---

## 5. 密码提示弹窗

windterm-tui 在两种情况下会弹出**已保存凭据列表**：

1. **SSH 协议层认证**：服务器要求密码认证时弹出；
2. **远端 shell 内部提示**：解析终端屏幕最后一行，命中可配置正则
   （默认 `(?i)(password|passphrase|密码|口令).*[:：]\s*$`）时弹出 —— 覆盖 `sudo`、`su`、嵌套 `ssh` 等场景。

行为约定：

* **绝不自动发送**密码：必须由用户用 `↑`/`↓` + `Enter`，或**鼠标单击某一行**显式选择（单击行即确认发送该凭据）。
* 列表最后一项是 **“手动输入密码…”**（现场输入，不落盘）。
* `Esc` 取消本次选择。
* **同一个提示不会重复弹出**（提示文本不变时不再弹）。
* 选中的密码会连同回车一起发往当前会话（shell 提示场景）。

---

## 6. 主机密钥策略（TOFU）

* 第一次连接某台主机时记录其 **SHA256 指纹**（写入 `config.toml` 的 `[known_hosts]`）。
* 之后每次连接都会比对：**不一致则拒绝连接**并在状态栏给出清晰提示（含期望值与实际值）。
* 不会静默降级，也不会在失败时崩溃。

---

## 7. 功能列表

- [x] 左侧终端 + 右侧可折叠主机列表侧栏
- [x] 主机增 / 删 / 改（名称、地址、端口、用户名、认证方式、私钥路径、备注）
- [x] 导入 `~/.ssh/config`
- [x] 鼠标**双击连接**（500 ms 判定窗口，连接后进入终端模式）、单击选中、侧栏 `Enter` 连接
- [x] **Vim 式模式**：默认命令模式（`h/l`/`j/k`/`g/G`/`i`/`Esc`/`[`/`]`/`Tab`），`i` 或 `Enter` 进入终端模式，终端模式 `Esc` 回命令模式、命令模式 `Esc` 向远端发原始 `0x1b`
- [x] **统一焦点循环**：`Tab`/`Shift+Tab`、`h`/`l`、`←`/`→`、`<leader> f` 在所有可见面板间循环（隐藏面板跳过）
- [x] **主机编辑修复**：`Ctrl+S` 编辑态可保存且不插入字符、保存校验与中文错误提示、保留凭据引用、新建后自动选中新主机
- [x] 断开 / 重连 / 多会话切换（命令模式 `[` / `]`）
- [x] 凭据加密保存（Argon2id + ChaCha20-Poly1305，主密码解锁，文件 0600）
- [x] 密码弹窗（协议层 + 远端 shell 提示），绝不自动发送，同一提示不重复弹
- [x] 完整 VT 模拟：16/256/truecolor、粗体/斜体/下划线/反色/删除线、宽字符、alt screen、光标形状
- [x] 脏行优化（`Term::damage()`），滚动历史 10000 行
- [x] 本地回滚查看（滚轮 / `PgUp` / `PgDn` / `Home`），**回滚键组可配置**（页级 + 行级）
- [x] 窗口尺寸变化时 `term.resize` + 向远端发送 `window-change`
- [x] 独立可单测的按键编码器（遵循 `TermMode` 的 application cursor / keypad 模式）
- [x] **可配置 leader 键**（默认 `Ctrl+O`，旧默认 `Ctrl+空格` 仍可启用；非法配置回退并提示）
- [x] **鼠标拖选文本**（alacritty_terminal 的 selection 机制，选区高亮绘制）
- [x] **真正的复制 / 粘贴**：`Ctrl+Shift+C/V` 与 macOS 的 `Cmd+C/V`；剪贴板后端可替换（trait），macOS 用 `pbcopy`/`pbpaste`，Linux 用 `wl-copy`/`xclip`/`xsel`，失败退到 OSC 52
- [x] bracketed paste（远端开了 `DECSET 2004` 才加标记，否则发送原始文本）
- [x] macOS 适配：Command（SUPER）键不误触发终端输入编码，Option/Alt 的 ESC 前缀保留
- [x] SFTP 浏览器：列目录（含隐藏文件开关）、进入/返回目录、上传、下载、新建目录、重命名、删除（带确认）、刷新、进度显示
- [x] 状态栏：主机、连接状态、当前目录、焦点、快捷键提示、错误提示
- [x] **鼠标点击的 GUI 式菜单**：顶部菜单条（会话 / 主机 / 视图 / 帮助）+ 下拉覆盖层菜单，鼠标点击与键盘（方向键 + Enter / Esc）都可操作，点击外部关闭
- [x] **右键上下文菜单**：主机行（连接 / 编辑 / 删除 / 设置登录密码 / 设置私钥口令 / 复制地址）与 SFTP 行（下载 / 上传 / 重命名 / 删除 / 新建目录 / 刷新 / 隐藏文件开关）；**Ctrl+左键**等价入口
- [x] **弹窗可点击控件**：确认框确定/取消、凭据列表行单击即确认（含“手动输入密码…”）、主机编辑字段行与保存/取消按钮、文本输入确定/取消、帮助/关于关闭按钮
- [x] 菜单 / 按钮 / 列表行命中矩形随布局每帧记录，终端 resize 后位置自动更新

---

## 8. 安全说明

* 主密码只用于派生密钥，**从不落盘、不进日志**。
* 凭据以 AEAD 加密存放，文件权限 0600；配置与凭据分文件存放。
* 所有错误信息都不包含密码内容；测试里使用的都是一次性字符串。
* 主机密钥采用 TOFU 并在不一致时**拒绝连接**。
* 程序不会把密码写进 shell 历史、日志或崩溃信息。
* 已知不足：TOFU 只在**首次**连接时无人值守，之后需要人工确认（当前实现是自动比对并拒绝，
  不提供“更新指纹”的交互入口，更新需手工编辑 `config.toml` 的 `[known_hosts]`）。

---

## 9. 已知限制

* 只支持 SSH-2（本项目未实现 SSH-1）。
* 主机密钥的“更新/信任新指纹”没有图形化入口，需要手动编辑配置文件。
* SFTP 的本地文件选择是**输入路径**（TUI 下没有文件选择器），下载默认落到 `~/Downloads`。
* 剪贴板**读取**没有 OSC 52 这样的兜底：在没有 `pbcopy`/`pbpaste`、`wl-paste`、`xclip`、`xsel` 的
  环境里（例如无显示的 SSH 会话）粘贴会明确报错；复制仍可用 OSC 52 兜底。
* macOS 上 `Cmd+C`/`Cmd+V` 可能被**外层终端截走**（Terminal.app 把 `Cmd+C` 当成发 `SIGINT`），
  此时请改用 `Ctrl+Shift+C`/`Ctrl+Shift+V`。
* macOS Terminal.app 等外层终端可能**截走鼠标右键**：请改用顶部菜单条里的对应命令，或 **Ctrl+左键** 打开上下文菜单（见 4.8）。
* 启用鼠标捕获后，**外层终端的原生拖选 / 右键菜单会被本程序接管**；复制请用内置拖选 + `Ctrl+Shift+C`/`Cmd+C`，
  需要外层终端原生选择时多数终端可按住 `Shift` 拖选（见 4.8）。
* 弹窗内的文本输入仍依赖键盘（鼠标只负责字段切换、列表选择和按钮点击）。
* 不支持串口 / 串口转发 / 端口转发 UI / 密钥代理（ssh-agent）。
* 窗口尺寸变化后需要一帧才同步到远端（最多 60 ms）。
* `PgUp`/`PgDn`/`Home` 默认被本地回滚占用（见 4.2、4.6；可用配置改键或让它们同时发给远端）。

---

## 10. 测试

完整的功能点测试报告见 **[docs/TEST_REPORT.md](docs/TEST_REPORT.md)**。

常用命令：

```bash
cargo test                    # 全部单元测试 + 集成测试（161 个）
cargo test --lib              # 仅单元测试（109 个）
cargo test --test ssh_integration     # SSH 连接 / 渲染 / resize / 主机密钥（5 个）
cargo test --test sftp_integration    # SFTP 上传 / 下载 / 目录操作（2 个）
cargo test --test password_prompt     # 密码认证 + 远端提示弹窗（4 个）
cargo test --test ui_tests            # ratatui TestBackend 界面断言 + 双击 + 模式测试（14 个）
cargo test --test mouse_menu          # 菜单条 / 右键上下文菜单 / 弹窗可点击控件（27 个）
cargo clippy --all-targets     # 静态检查（0 warning）
cargo fmt --check              # 格式检查
python3 scripts/pty_smoke.py   # 真实二进制的 PTY 冒烟测试（含鼠标点击菜单条）
```

集成测试会在**临时目录**里启动一个独立的 `/usr/sbin/sshd`（临时主机密钥、临时
`authorized_keys`、临时配置、`127.0.0.1` 高位随机端口），**不会修改系统 sshd 配置**，
测试结束后进程与临时文件全部清理。密码认证用例会临时创建一个系统用户，测完立即删除。

---

## 11. 项目结构

```
src/
  main.rs        入口：命令行、终端初始化、事件循环、动作执行
  lib.rs         模块导出
  app.rs         应用状态机、事件 → 动作、菜单与鼠标命中测试
  ui.rs          ratatui 绘制（终端 / 侧栏 / SFTP / 状态栏 / 菜单覆盖层 / 模态框）
  menu.rs        顶部菜单条与右键上下文菜单的菜单定义（命令 / 文案）
  config.rs      配置（TOML）
  vault.rs       凭据保险库（Argon2id + ChaCha20-Poly1305）
  ssh.rs         SSH 连接、认证、主机密钥 TOFU
  sftp.rs        SFTP 后台任务与文件操作
  term.rs        alacritty_terminal 集成、脏行渲染、颜色/样式映射、鼠标选区
  keys.rs        按键 → 远端字节序列编码器（含 bracketed paste）
  keybind.rs     可配置按键的解析 / 匹配（leader、回滚键组）
  clipboard.rs   剪贴板后端抽象（trait）+ pbcopy / wl-copy / xclip / OSC 52
  ssh_config.rs  ~/.ssh/config 解析与导入
  prompt.rs      终端外的主密码输入（不回显）
tests/
  common/mod.rs  临时 sshd 测试夹具
  ssh_integration.rs / sftp_integration.rs / password_prompt.rs / ui_tests.rs
  mouse_menu.rs  菜单条 / 右键上下文菜单 / 弹窗可点击控件 / resize 命中测试
scripts/
  pty_smoke.py   真实二进制的 PTY 冒烟测试（含 SGR 鼠标点击菜单条）
```

## 12. 许可

MIT

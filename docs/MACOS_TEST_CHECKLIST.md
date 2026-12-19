# macOS 真机手工验证清单（R15）

> 状态：**macOS 真机待验证，不阻塞 Linux 自动验收**。
> Linux 自动化验收（`cargo test` / clippy / fmt / release / `scripts/pty_smoke.py`）已完成（见
> [`TEST_REPORT.md`](TEST_REPORT.md) §20）；本清单用于在 macOS 真机（仅 Apple Silicon / arm64）上逐项手工确认
> 终端交互、剪贴板、鼠标事件与 Homebrew 分发。每项记录「通过 / 失败 / 不适用」与备注（macOS 版本、终端类型、版本号）。
> 自 v0.2.3 起停止提供 macOS Intel（x86_64）预编译构建与 Homebrew 预编译安装，Intel Mac 可从源码自行构建。

## 0. 环境准备

- [ ] 记录环境：`sw_vers`、`uname -m`、`wtui --version`、Homebrew 版本、外层终端（Terminal.app / iTerm2 / 其他）。
- [ ] 准备一台可连接的测试主机（本机 `sshd` 或局域网/云主机；如需密码认证请准备一次性测试账号）。
- [ ] 准备一处临时配置目录用于部分手工用例（例如 `export XDG_CONFIG_HOME="$HOME/tmp/wtui-xdg"`），避免污染真实配置。

## 1. Homebrew 安装、升级与默认路径

| # | 步骤 | 预期结果 |
| --- | --- | --- |
| 1.1 | `brew tap milktjj/tap && brew install wtui`（仅在 Apple Silicon 上；Intel Mac 自 v0.2.3 起不再提供预编译版本，应报错提示并改为源码构建） | 安装成功，`which wtui` 指向 Homebrew bin（如 `/opt/homebrew/bin/wtui`） |
| 1.2 | `wtui --version` / `wtui --help` | 输出 `wtui 0.1.0`（或当前版本）；帮助显示 TUI 选项与 `hosts / exec / cp / forward / import` 子命令，退出码 0 |
| 1.3 | 不带 `--config` 首次运行 `wtui` | 配置根目录为 `~/.config/windterm-tui`（**不是** `~/Library/Application Support`）；退出后目录中存在 `config.toml`（0600），如创建凭据库则存在 `vault.bin`（0600） |
| 1.4 | 检查 `ls -la ~/.config/windterm-tui` | `config.toml` / `vault.bin` / `forwards.toml` 权限均为 0600（若存在） |
| 1.5 | `brew test wtui` | Formula 的 test 块通过（执行 `wtui --help` 并断言包含 `wtui`），退出码 0 |
| 1.6 | `brew upgrade wtui`（有新版本时）或 `brew reinstall --build-from-source ./Formula/wtui.rb` | 升级/重装成功，旧配置目录与凭据库保持可读 |
| 1.7 | `wtui --config /tmp/wtui-test/config.toml`（目录可不存在） | 配置根目录为该文件的父目录 `/tmp/wtui-test`；`vault.bin` / `forwards.toml` 派生到同一目录；不会写 `~/.config` |

## 2. 剪贴板：Cmd+C/V、Ctrl+Shift+C/V、pbcopy/pbpaste

| # | 步骤 | 预期结果 |
| --- | --- | --- |
| 2.1 | 终端中拖选一段远端输出，按 `Cmd+C` | 内容进入系统剪贴板（另开终端 `pbpaste` 可见）；状态栏提示已复制字符数 |
| 2.2 | 在终端模式按 `Cmd+V` | 剪贴板内容粘贴到远端输入（远端 `cat > /tmp/x` 验证） |
| 2.3 | 在 Terminal.app 中按 `Ctrl+Shift+C` / `Ctrl+Shift+V` | 与 2.1/2.2 等效（若外层终端截走 Cmd+C/V，此组合仍可用） |
| 2.4 | 在 iTerm2 中重复 2.1–2.3 | 同上；无重复粘贴或丢字符 |
| 2.5 | 在没有 `pbcopy`/`pbpaste` 的 PATH 下测试复制/粘贴（`PATH=/usr/bin:/bin` 之外的临时环境） | 复制仍尝试现有后端/OSC 52；粘贴明确报中文错误（不崩溃） |
| 2.6 | 远程 Linux 主机上 `printf 'abc' | pbcopy` 逻辑不适用；在 macOS 本机终端复制含中文/多行文本后粘贴到远端 | 中文与多行内容完整；不泄露到状态栏日志 |

## 3. 右键菜单与 Ctrl+左键（Terminal.app / iTerm2）

| # | 步骤 | 预期结果 |
| --- | --- | --- |
| 3.1 | 主机侧栏中右键点击某台主机（Terminal.app 与 iTerm2 各测一次） | 弹出上下文菜单（连接 / 编辑 / 删除等），中文文案正确 |
| 3.2 | 若外层终端截走右键，按住 `Ctrl` 左键点击主机行 | 同样弹出上下文菜单 |
| 3.3 | 终端区域命令模式下右键 / Ctrl+左键 | 弹出上下文菜单（复制 / 粘贴 / 搜索等，与当前焦点相关） |
| 3.4 | 点击顶部菜单条（会话 / 主机 / 视图 / 帮助 / 转发） | 对应下拉菜单出现，鼠标可点击菜单项；点击外部关闭 |
| 3.5 | 在菜单展开时按 `Esc` | 菜单关闭，不发送多余按键到远端 |

## 4. 拖选与鼠标交互

| # | 步骤 | 预期结果 |
| --- | --- | --- |
| 4.1 | 在终端区域按住左键拖动选择多行输出 | 出现反色选区；释放后选区保持 |
| 4.2 | 选区内双击/三击（如实现）或拖动到窗口边缘滚动 | 选择行为符合预期，无崩溃 |
| 4.3 | 终端区域命令模式下 `Ctrl+左键` 点击 URL | 打开浏览器/对应应用；若失败则复制 URL 并状态栏提示 |
| 4.4 | 在 URL 上按下左键并拖动（发生拖动） | 只形成选区，不触发打开 URL |
| 4.5 | 滚轮在终端 / SFTP / 模态列表 / 侧栏滚动 | 按 `wheel_scroll_lines` 与手势合并窗口滚动；列表滚轮可移动选中项 |
| 4.6 | 在 SFTP 面板点击文件行、按钮、滚动条/列表 | 行选中与动作命中正确（视觉行与点击行一致） |
| 4.7 | 打开 HostPicker / Help / TextInput / Confirm 等弹窗，在弹窗矩形内右键（分别测试普通取消、编辑中表单、`ConfirmAction::UpdateVaultPassword`） | 右键等价 Esc：列表/帮助/输入关闭返回；编辑中先结束编辑并保留内容；`Confirm` 仅取消不执行；`UpdateVaultPassword` 取消后不写凭据库并按内存密码重试；主密码框右键忽略并保留输入 |
| 4.8 | 默认 `modal_click_outside_closes=false` 时点击弹窗框外；再到设置面板“行为→点击弹窗外关闭”双击/Enter 开启后重复（分别测 HostPicker、`Confirm` 删除、MasterPassword、HostEditor 编辑中） | 默认不关闭也不穿透；开启后 HostPicker 取消；`Confirm` 点外只取消不删除；MasterPassword/受保护编辑器保持打开且内容不变 |
| 4.9 | 终端已连接会话中先复制一段文本到系统剪贴板，再在终端区域中键单击；随后打开模态/菜单后中键单击 | 终端中键触发粘贴（macOS 回退 `pbpaste`；远端开启 bracketed paste 时带标记，状态栏提示字节数）；模态/菜单打开时不穿透、不粘贴 |
| 4.10 | 终端已连接会话输出 `hello /tmp/a_b-1.txt 中文测试`，在同一词+路径单元格 500ms 内左键双击；再在待连接占位 Pane 双击 | 已连接会话按 `_ . / : - ~ @` 与 Unicode 字母数字/中文选词，双击不触发连接/不新增会话；占位 Pane 双击仍优先打开连接流程；空白/标点双击不选词 |
| 4.11 | 终端拖选后把鼠标拖到终端区域上方/下方边缘并保持 1–2 秒，再拖回内部并在外部松开或模拟失焦 | 每约 60ms tick 自动滚 2 行并扩展选区；拖回停止；松开保留选区；Esc 取消并清空选区且不退终端模式/不发送远端；`FocusLost` 或超过 2 秒无新拖动时自动结束（保留文本） |
| 4.12 | 拖动并调整 Split 比例，中途按 Esc；再重复拖动后切换窗口/模拟 `FocusLost` | Esc 结束拖动并恢复原比例，状态提示“已取消调整大小”，不退出终端模式；失焦/2 秒超时同样恢复原比例 |
| 4.13 | 在 HostPicker/若干设置字段/凭证列表/Help/QuickHelp 上滚轮上下，并观察底层终端 | 列表移动选中项、字段移动当前索引（Settings 编辑中不移动）、Help/QuickHelp 按行滚动且边界钳制；无列表弹窗吞掉事件，底层终端不滚动 |
| 4.14 | 完整手册按 `/` 搜索“鼠标”，Enter 后连续按 `n`、`N`，再搜索一个随机不存在词 | 正向/反向循环并在末尾/首项回绕，状态显示 `匹配 k/n`；无匹配显示 `帮助中未找到 “…”` 且滚动位置不变；滚动值不超过 `help_max_scroll` |

## 5. 窗口 resize 与布局

| # | 步骤 | 预期结果 |
| --- | --- | --- |
| 5.1 | 拖动窗口改变 Terminal.app / iTerm2 尺寸（宽高都变化） | 界面重排无 panic；终端区域与 SFTP 面板尺寸跟随 |
| 5.2 | 缩小到很小（如 60×10） | 会话栏 < 8 行自动隐藏；状态栏/提示栏截断而不重叠、不越界 |
| 5.3 | 连接会话后调整窗口大小，远端执行 `stty size` | 远端行列数更新为新的终端区域尺寸（允许最多一帧/60ms 延迟） |
| 5.4 | 放大回原尺寸 | 布局恢复，选区/滚动位置不异常 |
| 5.5 | 在 SFTP 打开时 resize | SFTP 面板与终端同时重算；鼠标命中矩形随之更新 |

## 6. 菜单与会话栏点击

| # | 步骤 | 预期结果 |
| --- | --- | --- |
| 6.1 | 新建 2 个以上会话，点击会话栏 chip | 切换到对应会话；活动 chip 高亮 |
| 6.2 | 点击 chip 上的关闭 `✕` | 按确认规则关闭该会话（活动连接会先确认） |
| 6.3 | 会话栏右键 chip → “关闭会话” | 与 `w`/`✕` 行为一致 |
| 6.4 | 点击顶部各菜单并执行连接/新建主机/编辑主机/删除主机/端口转发/搜索回滚/快捷命令片段 | 对应模态框打开且可键盘/鼠标操作 |
| 6.5 | 点击主机侧栏行（单击选中、双击连接） | 选中高亮与连接行为正确；过滤/排序后点击仍对应正确主机 |

## 7. 中文输入与显示

| # | 步骤 | 预期结果 |
| --- | --- | --- |
| 7.1 | 在主机编辑器输入中文名称、分组、备注、标签 | 显示正常；保存到 `config.toml` 后重启仍保留 |
| 7.2 | 在远端 shell（Linux 测试机）输入中文命令/回显 `echo 中文测试` | 终端网格正确显示宽字符占位（每字占两列），无错位花屏 |
| 7.3 | 在 SFTP 过滤栏、搜索栏、片段名称/内容、凭据名称中输入中文 | 输入、退格、过滤结果均正常 |
| 7.4 | 拖选中文文本并复制/粘贴 | 剪贴板往返后中文完整 |
| 7.5 | 在 Terminal.app 使用 macOS 中文输入法（拼音）输入 | 候选窗正常，提交后字符进入程序；不误触发快捷键 |

## 8. 快捷键与自定义按键覆盖（R8）

| # | 步骤 | 预期结果 |
| --- | --- | --- |
| 8.1 | 默认键：`?` 帮助、`q` 退出、`b` 开关侧栏、`s` 开关 SFTP、`Tab` 切焦点、`i` 进终端模式、`Esc` 回命令模式、`f` 搜索回滚、`o` 打开 URL、`S` 片段、`w` 关闭会话、`X` 断开 | 提示栏与 `?` 帮助列出同一组键；行为正确 |
| 8.2 | 命令模式 `R` 与 `r`、`shift+r` 区分；终端模式按键透传远端 | 大小写按最终实现语义匹配（大写需 Shift/大写事件） |
| 8.3 | 在 `config.toml` 加 `[keybindings]` 将 `quit = "z"` 等覆盖命令模式 intent 并重启 | 覆盖生效，提示栏/帮助显示新键；原默认键不再触发该 intent |
| 8.4 | 写入非法键名/未知 intent/冲突键/不可覆盖 intent | 启动状态栏报中文错误并忽略该条，其余覆盖仍生效 |
| 8.5 | 在 modal 打开（编辑主机/凭据/导出/片段）时按 `[keybindings]` 中的键 | 不触发被覆盖的命令模式 intent（模态/菜单/终端模式不可覆盖） |
| 8.6 | 配置 `[[snippets]]` 并命令模式 `S` → Enter 发送 | 远端收到 payload 与换行（bracketed paste 开启时先包裹再单独 `\r`）；无 Live 会话提示「请先连接到一个主机」 |
| 8.7 | 在 SFTP 焦点/终端模式测试 `f`、`o`、`S` 等冲突键 | SFTP `f` 仍刷新、终端模式按键照常发远端；提示栏上下文一致 |

## 9. 功能冒烟：SFTP / 端口转发 / 代理 / CLI

### 9.1 SFTP
- [ ] 连接测试主机，`s` 打开 SFTP：列目录、进入/返回目录、隐藏文件开关、`/` 过滤、滚动长列表。
- [ ] SFTP 焦点 `u` 打开本地浏览器：导航到文件/目录（含 `~` 路径输入）、上传单文件与目录（递归、跳过符号链接、深度上限 32）。
- [ ] 下载单文件/目录到 `download_dir`（默认 `~/Downloads`；不存在回退 `$HOME` 并提示），进度显示与 `Esc` 取消。
- [ ] 目标存在时弹出覆盖确认（覆盖/全部覆盖/跳过/全部跳过/取消）；取消/失败不破坏既有目标、不残留 `.wtui-*` 临时文件。
- [ ] 大文件传输中 `Esc` 取消后重建 SFTP 会话，可继续列目录/传输。

### 9.2 端口转发（R4）
- [ ] 转发管理新增 Local 规则（绑定 `127.0.0.1:随机端口` → 本机/远端 echo 服务），启动后本地连接可双向通信。
- [ ] Dynamic SOCKS5 规则启动后，用 `curl --socks5-hostname 127.0.0.1:<port> http://...` 或测试脚本 CONNECT 成功。
- [ ] Remote 规则（测试 sshd `AllowTcpForwarding yes`）在远端监听端口并转发到客户端侧目标。
- [ ] 关闭会话/断开/退出时自动停止关联转发并清理；重连后 `auto_start` 或重连前运行的规则恢复。
- [ ] 绑定端口被占用时规则显示中文错误并保持停止态。

### 9.3 代理（R14）
- [ ] 配置 `proxy_url = "http://..."` 或 `general.ssh_proxy` 连接测试 sshd（可配合本地 mock HTTP CONNECT / SOCKS5 代理）。
- [ ] 含 `@`/userinfo 的代理 URL 被拒绝且错误/日志/状态栏不回显原始 URL。
- [ ] `proxy_auth_ref` 使用命名凭证认证；无 ref 时弹 `role=Proxy` 用户名+密码输入框（不持久化）。
- [ ] ProxyJump 场景下仅跳板机使用代理、目标 `proxy_url` 被忽略并提示。
- [ ] `--proxy` CLI 选项覆盖直接拨号那一跳（见 9.4）。

### 9.4 CLI 非交互冒烟（R9）
在 macOS 上使用临时配置/凭据库/测试 sshd（不要写真实 `~/.config`）：

```bash
export TMPDIR_WTUI=$(mktemp -d)
export HOME="$TMPDIR_WTUI"
export XDG_CONFIG_HOME="$TMPDIR_WTUI/xdg"
# 启动临时 sshd（可用系统 sshd 或现有测试夹具说明），并准备 config.toml / vault.bin
```

- [ ] `wtui hosts list`：输出 `id  name  host:port  user  认证方式`，不输出任何秘密；即使 `WTUI_MASTER_PASSWORD` 设为错误值且凭据库存在也成功（不解锁 vault），退出码 0。
- [ ] `wtui exec <host> -- echo hello`：stdout 为 `hello`，退出码 0；`exec --help` 显示 `--timeout / --request-pty / --identity`。
- [ ] `wtui exec <host> -- "printf out; printf err >&2; exit 7"`：stdout=`out`，stderr=`err`，退出码 7（远端码透传）。
- [ ] `wtui exec --timeout 1 <host> -- "sleep 10"`：约 1 秒后退出码 124，stderr 以 `wtui: ` 开头提示超时。
- [ ] 密码主机无 `credential_ref`：`wtui exec <password-host> -- echo x` 退出码 125，stderr 中文提示在 wtui 中绑定凭证（不挂起、不接受 `--ask-pass`）。
- [ ] 私钥带口令但无 `key_passphrase_ref`：退出码 125 中文错误，不挂起；`--identity <path>` 覆盖私钥路径并优先 key。
- [ ] `WTUI_MASTER_PASSWORD` / `--password-stdin`（stdin 第一行）/ TTY 隐藏输入 三种主密码来源；无 TTY 且无来源时退出码 125。
- [ ] `wtui --proxy http://user:secret@127.0.0.1:8080 exec <host> -- echo x`：退出码 125，错误不回显 secret/userinfo。
- [ ] `wtui cp <local> <host>:/tmp/...` 上传、`wtui cp <host>:/tmp/... <local>` 下载：进度写 stderr；目标已存在无 `--force` 退出码 125，有 `--force` 覆盖且不残留临时文件。
- [ ] `wtui forward <host> -L 127.0.0.1:<port>:127.0.0.1:<echo>`：stderr 打印监听状态，连接回显；Ctrl+C 后退出码 0、本地端口关闭。
- [ ] `wtui forward <host> -D 127.0.0.1:<port>` 与 `-R 127.0.0.1:<port>:127.0.0.1:<echo>` 冒烟；Ctrl+C 后退出码 0（-R 调用 `cancel_tcpip_forward`）。
- [ ] `wtui import windterm <dir-or-file> [--dry-run]`：合成样本导入摘要包含新增/跳过数量与「请绑定 wtui 凭证」，不落盘任何密码/口令；dry-run 不写配置。
- [ ] 退出码契约核对：远端 0..=255 透传；本地错误 125；超时 124；远端信号 128+signal；未知/无退出状态 255；本地错误 stderr 以 `wtui: ` 开头。

### 9.5 TUI 核心连接与密钥
- [ ] 公钥认证、密码认证、`KeyOrPassword`（先密钥后密码）、跳板机单跳连接。
- [ ] 首次连接记录 TOFU 指纹；修改 known_hosts 后出现主机密钥不匹配确认框（旧/新指纹、目标/跳板角色），信任后更新并重连一次，取消保持失败。
- [ ] 保活/连接超时配置生效；自动重连（`auto_reconnect`）与手动 `R` 重连；会话栏状态显示 Pending/Authenticating/Connected/Reconnecting/Disconnected/Failed。
- [ ] 修改主密码（旧/新/确认掩码）、空闲自动锁定与解锁后继续凭据请求、WTEX1 加密导出/导入往返。

## 10. 验收记录

将每项结果填入下表（macOS 真机执行后提交/附在 issue 或 PR 中）：

| 区块 | 通过 / 失败 / 不适用 | 备注（系统版本、终端、复现步骤、日志） |
| --- | --- | --- |
| 1. Homebrew 与默认路径 |  |  |
| 2. 剪贴板 |  |  |
| 3. 右键与 Ctrl+左键 |  |  |
| 4. 拖选与鼠标 |  |  |
| 5. 窗口 resize |  |  |
| 6. 菜单/会话栏 |  |  |
| 7. 中文输入 |  |  |
| 8. 快捷键覆盖 |  |  |
| 9.1 SFTP |  |  |
| 9.2 端口转发 |  |  |
| 9.3 代理 |  |  |
| 9.4 CLI |  |  |
| 9.5 TUI 核心 |  |  |

> 注：本次 Linux 自动验收**不阻塞**于本清单；macOS 真机结果待补。

---

## 11. v0.6 真终端 Mod 键、i3 工作区与持久化手工矩阵

> 自动验收不阻塞于本节；请在 macOS 真机对 **Terminal.app / iTerm2 / kitty / WezTerm / Ghostty** 逐列记录。
> `window_mod_key = "auto"` 只在增强键盘协议实际启用成功或显式环境标记确认 Super 时使用 Super；探测/启用失败必须静默回退 Alt，**不得依赖“按键丢失后自动切换”**。

### 11.1 外层终端与 Mod 能力矩阵

| # | 环境 / 配置 | 操作 | 预期结果 | Terminal.app | iTerm2 | kitty | WezTerm | Ghostty |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 11.1.1 | `window_mod_key = "auto"`，未确认 kitty/显式能力 | 启动后看状态栏与 `?` 速查 | 显示 `Mod:Alt`/`Alt`，不声称 Super 可用 | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.1b | `window_mod_key = "auto"`，kitty/WezTerm/Ghostty/foot 等支持终端 | 启动后看状态栏/`?`，再按 `Super+h/j/k/l`、`Super+[`/`]`（foot 另验） | 支持列显示“键盘协议:已启用”“auto→Super”；增强协议 push 成功，Super 组合与容器循环可送达；不支持列为不适用 | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.1c | `WTUI_SUPER_KEYS=0` / `=1`（分别覆盖），以及 `WTUI_KEYBOARD_PROTOCOL=kitty` | 启动后看状态栏/`?` 与生效 Mod | `WTUI_SUPER_KEYS=0` 优先强制 Alt；`=1` 或显式协议标记优先显示 Super；状态/帮助注明来源 | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.2 | `window_mod_key = "alt"`，系统设置 Option as Meta | `Alt+h/j/k/l`、`Alt+1..9`、`Alt+n` | 方向焦点/工作区/Tab 选择器生效；命令模式不向远端发字符 | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.3 | 显式 `window_mod_key = "super"`，终端支持 Super 上报 | `Super+h/j/k/l`、`Super+1..9`、`Super+n` | 键位生效；提示栏/帮助显示 Super | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.4 | `window_mod_key = "ctrl+alt"` / `"ctrl+shift"` | 重复 11.1.2 | 对应组合生效，无其它单键误触 | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.5 | `Super` 模式且外层保留 Cmd+C/V | 拖选后 `Cmd+C`，再 `Cmd+V` | **复制粘贴优先**：不触发窗口 Mod；`Super+v` 让位粘贴，`Super+Shift+v` 仍分屏 | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.6 | `Super` 模式 | 按 `Super+v` 与 `Super+Shift+v` | 前者粘贴/被终端处理；后者左右分屏（`b` 同理） | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.7 | `window_mod_in_terminal = false`（默认） | 终端模式按 `Alt+b`、`Alt+f`、`Ctrl+Alt+x` | 原样发给远端（用 `cat`/readline 验证），不触发窗口动作 | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.8 | `window_mod_in_terminal = true` | 终端模式按窗口 Mod 键 | 窗口动作拦截，状态栏提示“拦截”；远端不收到该字符 | [ ] | [ ] | [ ] | [ ] | [ ] |
| 11.1.9 | 增强协议启用后正常退出、退出确认退出、触发 panic 清理，再在 shell 运行 `stty -a` / 按键测试 | 终端状态恢复 | 退出前先 `PopKeyboardEnhancementFlags` 再离开 alternate screen；raw mode/鼠标捕获已恢复，不残留 kitty 键盘栈状态 | [ ] | [ ] | [ ] | [ ] | [ ] |

### 11.2 i3 工作区、分屏与鼠标

| # | 操作 | 预期结果 | Terminal.app | iTerm2 | kitty |
| --- | --- | --- | --- | --- | --- |
| 11.2.1 | `Mod+n` / 命令模式 `n` / 侧栏 Enter | 弹主机选择器；Esc 取消不留空 Tab/Pane | [ ] | [ ] | [ ] |
| 11.2.2 | `Mod+v` / `Mod+b` 并在选择器 Esc | 取消后树保持原样，不创建 Pane/会话 | [ ] | [ ] | [ ] |
| 11.2.3 | `Mod+v` -> 选择主机 | 原 Pane 位置形成嵌套二元 Split，焦点移到新 Pane | [ ] | [ ] | [ ] |
| 11.2.4 | `Mod+h/j/k/l` 含侧栏/SFTP | 几何方向选择最近可见区域；无候选只提示，不环绕 | [ ] | [ ] | [ ] |
| 11.2.5 | `Mod+1..9` / `Mod+Shift+1..9` | 切换工作区 / 移动焦点 Pane；空工作区保留不自动回收 | [ ] | [ ] | [ ] |
| 11.2.6 | `Mod+Shift+n` | 重命名工作区，工作区栏显示 `编号:名称` | [ ] | [ ] | [ ] |
| 11.2.7 | `Mod+w` / `Mod+s` / `Mod+e` / `Mod+Shift+space` | Tabbed / Stacked / 切分割方向 / 回 Split；渲染与焦点正确 | [ ] | [ ] | [ ] |
| 11.2.8 | `Mod+r` 后 h/j/k/l，Enter/Esc | 每次 ±5%，比例限制 10%–90%，状态栏提示退出方式 | [ ] | [ ] | [ ] |
| 11.2.9 | `Mod+Shift+h/j/k/l` / `Mod+0` / `Mod+a` | 交换位置 / 平衡 1:1 / 聚焦父容器；再按 `Mod+a` 返回 active 叶子（Pane ↔ 父容器往返，不逐级祖先循环）；状态栏显示 `终端(容器)` | [ ] | [ ] | [ ] |
| 11.2.10 | `Mod+f`，再按方向窗口键；再次 `Mod+f` | 当前 Pane 占满终端区域且树不变；状态栏与标题/徽标显示 `ZOOM`；最大化下方向键先退出缩放并保留当前焦点、不移动 Pane；再次 `Mod+f` 可切换，切工作区/关闭 Pane 后清理 ZOOM | [ ] | [ ] | [ ] |
| 11.2.11 | `Mod+Shift+q` / `Mod+Shift+x`，多 Pane Tab | 二次确认显示 Pane 数，默认只关焦点 Pane；单 Pane 关闭其 Tab | [ ] | [ ] | [ ] |
| 11.2.12 | 鼠标拖分割线 / 双击分割线 | 实时调整比例/重排 window-change；双击恢复 1:1 | [ ] | [ ] | [ ] |
| 11.2.13 | 右键 Pane / Tab / 主机 | 上下文菜单含分屏、布局、移动/交换、最大化、平衡、关闭项 | [ ] | [ ] | [ ] |
| 11.2.14 | SFTP 随焦点 Pane 切换 | 每会话独立 cwd/过滤/传输；非 Live 显示禁用占位 | [ ] | [ ] | [ ] |
| 11.2.15 | 创建嵌套 Tabbed 与 Stacked（多子项），单击标题项、右键标题项、按 `Mod+[`/`Mod+]` | 单击切换 active 并聚焦可见叶子；右键先切换再打开对应 Pane 菜单；键盘循环回绕，根 Tabbed 与命令模式裸 `[`/`]` 不回归 | [ ] | [ ] | [ ] |
| 11.2.16 | 工作区 chip 右键 / Ctrl+左键 → 关闭空区、关闭非空区、取消确认，再尝试关闭最后一个工作区 | 空区直接移除并切相邻区；非空区确认显示 Pane/会话数，取消不变；至少保留一个区；编号不重排、关闭槽位可在切换时复用；空且非活动区不自动回收 | [ ] | [ ] | [ ] |
| 11.2.17 | 一个非活动工作区分别处于 Connected / Authenticating / Reconnecting 与 Pending / Disconnected / Failed | 看工作区 chip 文本与命中宽度 | 前三态显示 `● ` 前缀且宽度/点击正常；后三态不显示；活动区始终只靠高亮（未读标记未定义） | [ ] | [ ] | [ ] |
| 11.2.18 | `Mod+Shift+1..9`（Alt/CtrlAlt/Super）；kitty 与 Terminal.app/iTerm2 对比 | 按 `Mod+Shift+数字` 移动 Pane 到目标工作区 | CSI-u 的 `数字+SHIFT` 与传统的 `! @ # $ % ^ & * (`+SHIFT 均命中；无 Shift 的字面符号不触发移动 | [ ] | [ ] | [ ] |
| 11.2.19 | 构建 Split 与嵌套 Tabbed/Stacked，按 `Mod+a` 进入容器焦点，再用方向键/点击进入其它子 Pane | 可见 Split 分割线改粗线/focus 色，Tabbed/Stacked 标题 focus 色高亮，状态栏显示 `终端(容器)`；返回叶子或 `focus_pane` 后高亮/标记消失；容器不可见时不显示 | [ ] | [ ] | [ ] |

### 11.3 分组、颜色、主题、帮助与设置

| # | 操作 | 预期结果 | 结果 |
| --- | --- | --- | --- |
| 11.3.1 | 主机编辑器 `分组` -> 新建/选择/管理/不分组 | 选择器含色块与主机数；新建组选项可联动颜色选择器 | [ ] |
| 11.3.2 | 主机编辑器 `颜色`：跟随分组 / none / 调色板 / 自定义 `#RRGGBB` | 三态保存后重载正确；非法输入拒绝并保持弹窗；15 字段上下导航正确 | [ ] |
| 11.3.3 | 菜单「主机→分组管理…」：n/e/d/c/m | 新建空/重名拒绝；重命名同步主机与颜色；删除确认后主机未分组；分配主机多选可移组/移除 | [ ] |
| 11.3.4 | 默认 `sidebar_group_mode = "grouped"` | 组标题 `色块 组名 (N)`，不显示折叠箭头；组名不区分大小写排序；未分组最后；全未分组不显示标题；过滤隐藏空组 | [ ] |
| 11.3.5 | 切换 `flat` | 无组标题；主机行仍保留色块与 `[group]` 组色标签 | [ ] |
| 11.3.6 | 主机色/组色/显式 none 优先级 + 主题切换 | 主机具体色 > none > 组色 > 无；切换 6 套主题不改变用户色块；宽字符/窄侧栏截断安全 | [ ] |
| 11.3.7 | `,` 设置面板：修改 theme、sidebar_group_mode、term、color_mode、window_mod、恢复项 | 每项显示生效时机；即时项立即更新；配置原子写回 config.toml，不动 vault/forwards/hosts | [ ] |
| 11.3.8 | 设置面板 `r`/`R` 恢复默认 | 仅恢复当前项/当前分类，先二次确认；不触碰其它分类、主机、凭据、转发 | [ ] |
| 11.3.9 | `?` 速查 / `H` 或 F1 长手册 / 菜单帮助 | `?` 一屏含当前模式/焦点/工作区/分屏、鼠标操作要点与 Mod 摘要；长手册含《鼠标操作》并显示终端/Mod 只读诊断；`/` 搜索后 Enter/`n` 正向循环回绕、`N` 反向，状态显示 `匹配 k/n`，无匹配提示且不移动 | [ ] |
| 11.3.10 | 远端 `cat`/`env` 检查 TERM/COLORTERM | 默认 TERM=xterm-256color、COLORTERM=truecolor；`color_mode=256/off` 不发送 COLORTERM；`theme` 独立不影响远端 | [ ] |
| 11.3.11 | 完整手册滚动到「按键冲突诊断」；设置一个与默认窗口键冲突的覆盖后重启；缩窄窗口观察 QuickHelp | 无冲突显示「未检测到按键冲突」；冲突时列出对应摘要且不含秘密；QuickHelp 任一表被截断时末尾显示「（仅显示常用项，完整见 H 或 F1）」 | [ ] |
| 11.3.12 | 设置面板点击分类/未选中设置项/已选中 Bool 项/Choice 项/Text 行进入编辑后点击另一行；TextInput 与 MasterPassword 用 Left/Right/Home/End 及点击输入行 | 分类切换；设置行首次选择、二次点击切换/循环/进入编辑；编辑中点另一行先提交再选中（失败保留错误）；两个输入框显示 `▏` 光标且可点击定位，掩码每位 1 列 `*`，绝不显示秘密明文 | [ ] |

### 11.4 凭证、安全查看、失败恢复

| # | 操作 | 预期结果 | 结果 |
| --- | --- | --- | --- |
| 11.4.1 | 主机配对 0/1/多凭证；侧栏 p | 0 配对走全部列表；1 配对自动登录不弹选择；多配对仅在 do_connect 前弹出配对列表，Esc 不建 Pending/空会话 | [ ] |
| 11.4.2 | 跳板机配对/取消 | 弹窗标题含跳板机名；只列跳板机配对；取消清理 Pending/任务/SFTP/转发，目标凭据不变 | [ ] |
| 11.4.3 | 凭证管理 `p` 查看明文 | 即使已解锁也重新验证主密码；显示“验证中…”，Argon2 后台校验不阻塞；失败中文错误保持掩码；成功可显隐密码与口令 | [ ] |
| 11.4.4 | 明文 60 秒无输入 / 关闭 / 锁定 / 退出 | 立即掩码并强制重绘；再次查看重新验证；明文不进日志/状态/配置/剪贴板 | [ ] |
| 11.4.5 | 输错密码失败后 `p` / `R` | 自动切 Command；`p` 可重输或换凭证；旧内存秘密清空；`R` 按 0/1/多配对规则重新解析；公钥被拒无纯重输项 | [ ] |
| 11.4.6 | 重输密码来自库 | 明确询问是否同时更新凭据库（y/N，默认 N，手动密码不写库）；跳板与目标按槽位独立 | [ ] |
| 11.4.7 | 认证失败且终端为空的占位页，鼠标点击 `p` 行、`R` 行；再对比非认证失败占位页点击 | `p` 行打开与键盘 `p` 相同的恢复弹窗；`R` 行产生与键盘 `R` 相同的重连；窄 Pane 折行后命中仍对齐；非认证失败占位页点击无动作 | [ ] |

### 11.5 工作区持久化与回滚

| # | 操作 | 预期结果 | 结果 |
| --- | --- | --- | --- |
| 11.5.1 | 建多工作区/分屏/改名/SFTP 打开后正常退出，再启动 | 直接恢复树、比例、active Tab、焦点、侧栏/SFTP 状态；Pane 为 Disconnected 占位，不自动连接 | [ ] |
| 11.5.2 | 恢复占位按 Enter / R / 双击 | 走 §11.3 凭证解析并连接；成功后恢复 SFTP/cwd/转发；无新 Pane/空会话 | [ ] |
| 11.5.3 | 删除某主机后重启，占位显示「未找到主机」 | 禁止直接连接；Enter/双击打开主机选择器替换 `host_id`；Esc 不改 | [ ] |
| 11.5.4 | 设置 `persist_scrollback_lines=100` 后退出再启动 | `scrollback/<pane-id>.txt` 0600、目录 0700、纯文本无 ANSI；恢复为只读历史块；连接后清除 | [ ] |
| 11.5.5 | `restore_workspace=off` | 不读/不写 workspace.json，空白启动 | [ ] |
| 11.5.6 | 手工把 `workspace.json` 写坏后启动 | 生成 `workspace.json.bak`（0600），空白启动并中文提示，不崩溃 | [ ] |
| 11.5.7 | 第二个 GUI 或 CLI 写操作同时启动 | GUI 长期持锁；冲突中文提示且 CLI 明确非零退出码；不写坏配置 | [ ] |
| 11.5.8 | 修改结构后 0.5s 内 `kill -9` | 保留上一次成功保存的 workspace.json（原子 rename，无半截文件） | [ ] |
| 11.5.9 | 结构变化后静置 >0.5s 或 SIGINT/SIGTERM | 自动防抖保存/正常信号保存最新布局；临时文件清理 | [ ] |

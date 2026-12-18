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

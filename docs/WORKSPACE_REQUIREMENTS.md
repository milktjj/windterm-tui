# wtui 需求设计草案：色彩、状态持久化、帮助精简、标签/工作区与分屏（i3wm 风格）

> 状态：需求设计草案 v0.1（2026-12-18），**只做需求设计，未写代码**。经与主人讨论确认后再进入实现。
> 基线：master `f6daada`（v0.2.1 之后），既有功能见 `README.md` 与 `docs/ROADMAP.md`。

---

## 1. 现状评估（回答原始问题）

### 1.1 终端彩色显示：**渲染器本身已支持，缺的是环境声明与 shell 侧配置**

- 已支持：`src/term.rs` 的 `color_to_ratatui` 已覆盖 Named（16 色）、Indexed（256 色）、Spec（24-bit RGB），`alacritty_terminal` 完整解析 SGR 颜色/粗体/斜体/下划线等属性，ratatui/crossterm 输出到外层终端后由外层终端着色。
- 缺口：
  1. `src/ssh.rs` 申请 PTY 时固定 `TERM=xterm-256color`，且未通过环境变量声明 `COLORTERM=truecolor`。多数现代程序（bat/eza/lazygit/fd 等）只有在 `COLORTERM=truecolor` 时才输出 24-bit 色，所以远端通常只到 256 色。
  2. 外层终端需支持 truecolor（iTerm2、macOS Terminal.app 较新版本、Windows Terminal、大多数 Linux 终端均可；不支持时会自动降级）。
  3. 彩色提示符、`ls` 着色、git 语法高亮等属于**远端 shell/程序自身配置**（PS1、LS_COLORS、`alias ls='ls --color=auto'`、配色主题），wtui 目前没有注入远端 shell 配置（也不应篡改用户 shell 配置）。
  4. wtui 自身界面（侧栏/状态栏/菜单）配色目前固定，没有主题配置。

**结论**：彩色显示“本身已支持渲染”，只需补 `COLORTERM=truecolor` 与可配置 TERM/色彩模式；彩色输出内容取决于 shell 与程序配置；界面主题可作为可选增强。

### 1.2 退出 wtui 后再次进入：**目前不保留工作区状态**

- 现有持久化只有：`config.toml`（主机/通用设置/known_hosts/自定义键/片段/转发规则等）、`vault.bin`、`forwards.toml`、`[known_hosts]`。
- 不保存：打开的会话/标签、会话栏顺序与当前选中、侧栏显隐/宽度、SFTP 可见性/目录/过滤、滚动位置、焦点位置等。重启后回到单个空终端 + 侧栏。
- 结论：需要新增“工作区状态持久化”（见 §4）。

### 1.3 帮助文档：**偏长，需拆成“速查 + 完整手册”两层**

- 现在 `?` 把按上下文生成的键位表与手册式长说明放在同一个可滚动弹窗里，信息密度高、新用户不容易一眼找到最常用操作。
- 结论：`?` 默认改为一屏“快捷键速查”；完整说明移到独立入口（如 `H` / `F1` / 菜单“完整手册”）。

### 1.4 每个连接的 tab 切换快捷键：**已有基础能力，但尚未形成清晰“标签”概念**

- 现在有会话栏 chips（`[1] name ● ...`），命令模式 `1`–`9` 选择第 N 个会话、`[`/`]` 循环上一个/下一个、`w` 关闭当前会话，鼠标可点击 chip/✕，菜单“会话”有对应项。
- 问题：会话栏在视觉与文档上叫“会话栏”而非 tab；与即将加入的“工作区”概念需要在层级上重新定义；终端模式下数字键要发给远端，tab 快捷键仅在命令模式生效（这一点要文档写清）。

### 1.5 SFTP 窗口切换键：**线性循环不够直觉，改为 i3wm 式方向性焦点**

- 现状：`Tab`/`Shift+Tab`/`h`/`l`/`←`/`→` 在可见面板（终端、侧栏、SFTP）间循环；`s` 开关 SFTP；SFTP 焦点下 `h` 被保留为“隐藏文件开关”导致不能用 `h` 离开 SFTP。
- 问题：循环切换不关心空间方向，2→3 个面板后容易误切；SFTP 在终端下方、侧栏在右侧的几何关系没有被利用。
- 拟改为 i3wm 的**方向性焦点**（按面板几何位置向左/右/上/下找邻居），循环键保留为备用（见 §5）。

---

## 2. 设计目标与原则

1. 兼容现有单键命令模式与全部已有键位行为（不破坏现有用户习惯）；新增窗口/工作区管理键放在独立的修饰层（默认 Alt），不抢占终端输入。
2. i3wm 的核心心智：**工作区（Workspace）→ 标签/容器（Tab）→ 窗格（Pane）**，方向性焦点、平铺分割、可移动/可缩放、可恢复。
3. 所有涉及远端的键位在终端模式下仍原样发给远端；管理键只在命令模式生效（是否允许可选全局拦截作为配置项讨论）。
4. 状态文件安全：不保存任何密码/口令/主密码；权限 0600；原子写；失效/丢失主机优雅降级。
5. 分批交付：先色彩/帮助/标签快捷键等低风险项，再做工作区/分屏/持久化。

---

## 3. 需求清单总览

| 编号 | 需求 | 优先级 | 阶段 |
| --- | --- | --- | --- |
| C1 | 终端色彩：`TERM` 可配置 + 默认传 `COLORTERM=truecolor`（`color_mode` auto/truecolor/256） | P0 | 阶段 A |
| H1 | `?` 精简为一屏上下文速查；`H`/`F1`/菜单打开完整手册（保留滚动/搜索） | P0 | 阶段 A |
| T1 | 正式引入“标签（Tab）”概念：每连接一个 tab，命令模式 `1-9`、`[`/`]`、`w`、点击切换/关闭；帮助/提示栏/README 写明 | P0 | 阶段 A |
| S1 | SFTP 方向性焦点（i3 式按几何位置 `Alt+h/j/k/l`），保留 `Tab` 循环；SFTP 内 `h` 冲突消除 | P1 | 阶段 B |
| S2 | 终端分屏（Pane）：横向/纵向分割、方向性焦点切换、关闭、临时最大化（zoom）、调整比例 | P1 | 阶段 B |
| W1 | 工作区（Workspace）：编号 1–9（可命名）、工作区栏、切换/移动标签或窗格、状态指示、鼠标点击 | P1 | 阶段 B |
| P1 | 工作区状态持久化：退出/崩溃后恢复工作区、标签、分屏布局、焦点、SFTP/侧栏状态；不存秘密；恢复模式可配 | P1 | 阶段 C |
| W2 | i3 式增强：窗格交换/移动方向、标签移动至工作区、平铺/标签布局切换、平衡布局、拖动分割线、重命名工作区 | P2 | 阶段 D |
| C2 | wtui 界面主题配置（可选，基础配色方案） | P2 | 阶段 D |
| P2 | 可选回滚内容持久化（仅文本前 N 行，默认关） | P3 | 阶段 E |

---

## 4. 数据模型与行为设计

### 4.1 层级模型（推荐方案 A：Workspace → Tab → Pane）

```
Workspace 1..N（编号 + 可选名称）
  └── Tab（一个连接/会话，标题显示主机名，带状态点）
        └── Pane（一个终端窗格；Tab 默认 1 个 Pane，可分割成平铺树）
              └── SessionRecord（SSH 会话/断开占位，沿用现有模型）
```

- **Tab**：即现在“会话栏”的会话；一个 Tab 对应一个 SSH 连接（HostConfig 引用 + SessionRecord）。切换 Tab 用命令模式 `1`–`9`（当前工作区内序号）、`[`/`]`、Tab 栏点击。
- **Pane**：终端分屏窗格。一个 Tab 内可以分割为 1..n 个平铺 Pane（二叉树：`Split { orientation: Horizontal|Vertical, ratio: f32, first, second }` / `Leaf { pane_id }`）。每个 Pane 有自己的 `TerminalState`、PTY 尺寸、焦点/搜索/选区状态；同一 Tab 内多个 Pane 是不同 SSH 会话（可以连不同主机/同一主机多会话）。
- **Workspace**：工作区，保存一组 Tab 及每个 Tab 的布局、当前活动 Tab 与焦点 Pane。工作区栏显示 `1 2 3...`（活动工作区高亮，有活动连接的状态点/名称）。
- 兼容：只有一个工作区时，UI 与现在几乎一致（工作区栏可配置隐藏 `workspace_bar = false`）；默认工作区 1 自动存在。

> 备选方案 B：纯 i3 树（工作区只有一棵平铺树，tabbed 容器只是树节点）。更贴近 i3 但是对“一个连接 = 一个 tab”的用户心智较弱；本文按方案 A 细化，欢迎讨论。

### 4.2 新增配置项（草案，均带默认值，向后兼容）

```toml
[general]
# 色彩
term = "xterm-256color"        # 传给远端 PTY 的 TERM
color_mode = "auto"            # auto | truecolor | 256 | off；auto 时设置 COLORTERM=truecolor
# 帮助
quick_help = true              # ? 显示速查；false 恢复旧行为
# 工作区/标签/分屏
workspace_bar = true           # 显示工作区栏
restore_workspace = "ask"      # ask（启动时询问/提示是否恢复）| layout（仅恢复布局不连接）| off
persist_scrollback_lines = 0   # 0=关闭；>0 保存最后 N 行纯文本（可选后期）
[workspace_keys]               # 可在 [keybindings] 覆盖，见 §5
```

工作区状态文件：`<配置目录>/workspace.json`（0600，版本号字段），与 `config.toml` 分开，损坏时忽略并备份为 `workspace.json.bak`，不影响主机/凭证配置。

```json
{
  "version": 1,
  "active_workspace": "1",
  "workspaces": [
    { "id": "1", "name": null,
      "active_tab": 0,
      "tabs": [
        { "host_id": "h-123", "title": "web",
          "sftp_visible": true, "sftp_cwd": "/home/me",
          "layout": { "type": "split", "orientation": "horizontal", "ratio": 0.5,
                      "first": { "type": "leaf", "pane": 0 },
                      "second": { "type": "leaf", "pane": 1 } } }
      ]
    }
  ],
  "ui": { "sidebar_visible": true, "sidebar_width": 34, "focused_pane": 0 }
}
```
（上面仅示意结构；实际字段在实现前详细设计。Pane 只保存 pane 序号与 host 关联，不保存任何秘密。）

---

## 5. 键位设计（i3wm 风格映射）

### 5.1 i3wm 概念映射

| i3wm | wtui 对应 | 说明 |
| --- | --- | --- |
| Mod + h/j/k/l | `Alt+h/j/k/l`（命令模式） | 方向性切换焦点（窗格/停靠面板） |
| Mod + 1..9 | `Alt+1..9`（命令模式） | 切换工作区 1–9 |
| Mod + Shift + 1..9 | `Alt+Shift+1..9` | 把当前 Tab（或焦点 Pane，见讨论）移到工作区 N |
| Mod + b / v（i3 为 Mod+v 垂直分割、Mod+b 水平分割） | `Alt+b` 上下分割 / `Alt+v` 左右分割 | 分割当前 Pane，新 Pane 打开主机选择器（或复制当前主机，见讨论） |
| Mod + e | `Alt+e` | 切换分割方向（在当前窗格 h/v 间切换） |
| Mod + f | `Alt+f` | 临时最大化/还原当前 Pane（zoom） |
| Mod + w | `Alt+w` | 关闭当前 Pane（有连接时确认） |
| Mod + r（resize 模式） | `Alt+r` 进入 resize 模式，`h/j/k/l` 调整当前分割线比例（每次 5%），`Enter/Esc` 退出 | i3 的 resize 模式 |
| Mod + Shift + h/j/k/l | `Alt+Shift+h/j/k/l` | 将当前 Pane 与相邻 Pane 交换位置 |
| Mod + t / s | `Alt+t` 标签布局切换 / 可选 stacked | 一个工作区中 Tab 以标签式显示 vs 若使用平铺容器（按方案 A，Tab 本身即标签式） |
| 工作区 renaming | `Alt+Shift+r` 或命令模式 `W` 后输入名称 | 工作区命名 |

### 5.2 与现有单键的关系（不破坏兼容）

- 命令模式现有键保持不变：`1-9` 仍是当前工作区内 Tab 切换，`[`/`]` 仍是上/下一个 Tab，`w` 仍是关闭当前会话/Tab，`Tab`/`Shift+Tab` 仍是循环焦点，`s` 开关 SFTP，`b` 开关侧栏，`q` 退出，`?` 速查。
- 新增窗口管理键全部带 **Alt 修饰**（命令模式下 `handle_command_key` 目前会忽略 Ctrl/Alt/Super 组合键，需要把 Alt 层加入 `keymap.rs` 的独立绑定表，并纳入提示栏/帮助/自定义按键覆盖）。
- 终端模式下 Alt 组合键仍按 `Esc+key` 发给远端（不抢占远端 vim/emacs 等 Alt 键）；即“先 `Esc` 回命令模式，再用 Alt 快捷键管理窗口”，或通过可选配置 `window_keys_always = true`（默认 false，讨论项）在终端模式也拦截 Alt 窗口键。
- **macOS 注意**：Option(⌥) 需要外层终端设置为“Option as Meta/Esc+”才能作为 Alt 送达；iTerm2 默认 Esc+、Terminal.app 需勾选“将 Option 键用作 Meta 键”。如果不方便，所有窗口键都可在 `[keybindings]` 覆盖为其他键（例如 `ctrl+shift+h` 或单键）。README/帮助会写明。
- 方案 A 的补充单键备选（讨论）：如果不喜欢 Alt 层，可改为命令模式大写单键（如 `H/J/K/L` 方向焦点、`V`/`B` 分割、`Z` zoom、`N` 新 Tab、`M` 移动等），但会占用更多单键且不如 i3 直观；推荐 Alt 层。

### 5.3 方向性焦点算法（i3wm 式）

- 输入：当前焦点矩形（面板/Pane 的 `Rect`）与所有可见可聚焦区域（终端 Pane 树的所有叶子、可见侧栏、可见 SFTP）。
- 对每个候选区域计算相对方向（候选中心相对当前中心的 dx/dy，要求方向分量 > 0 且主方向优先），距离用边到边间距 + 对齐惩罚（重叠投影优先）；选得分最高者；没有则不动/状态栏提示“该方向没有窗格”。
- SFTP 在终端下方：在终端 Pane 按 `Alt+j` 进入 SFTP（若可见），在 SFTP 按 `Alt+k` 回到终端；侧栏在右侧：`Alt+l` 进入侧栏、`Alt+h` 返回。`Tab` 循环保留；SFTP 内 `h` 仍保留隐藏文件开关，但离开 SFTP 用 `Alt+h` 或 `Tab`/方向键，不再依赖 `h`。

---

## 6. 交互与 UI 要求

### 6.1 布局与栏位

- 自上而下：菜单条（1 行）→ 工作区栏（1 行，可隐藏）→ Tab 栏（即现有会话栏，1 行）→ 主区（左侧终端工作区 + 右侧侧栏）→ SFTP 停靠面板（底部，属于焦点 Pane 所在会话的 SFTP 运行时）→ 快捷键提示栏（1 行）→ 状态栏（1 行）。
- 终端工作区内部按当前 Tab 的布局树递归切分矩形；每个 Pane 有 1 行标题栏（显示主机名/状态/是否聚焦，▶ 标记聚焦），内容区渲染其 `TerminalState`；分割线可拖动（鼠标拖拽，阈值 1-2 列/行）并实时更新所有受影响 Pane 的 PTY 尺寸（发送 window-change）。
- 工作区栏：`[1] 2 3`，活动工作区高亮，含活动连接/未读提示点，鼠标单击切换，宽度不足省略号，resize 重算命中矩形。
- 空工作区：显示提示“空工作区：从主机侧栏 Enter/双击新建标签，或 Alt+v/b 分屏”；切到不存在编号的工作区时按需创建（i3 行为），只有空且非活动的临时工作区可自动回收（讨论）。

### 6.2 命令与操作定义

- **新建 Tab**：侧栏选中主机按 `Enter`/双击 → 在当前工作区新建 Tab（保持现有行为）；命令模式 `n`（新增意图）→ 打开主机选择列表在当前工作区新 Tab；`Alt+n` 同义（可选）。
- **分割 Pane**：`Alt+v`（左右并排，新 Pane 在右）/`Alt+b`（上下堆叠，新 Pane 在下）；新 Pane 先显示主机选择器（列表 + 取消），选择后连接；Esc 取消则不留空 Pane。也可以先分屏后连接（空占位）。
- **关闭 Pane**：`Alt+w`；只剩一个 Pane 时关闭等价于关闭 Tab（有连接时确认）；关闭 Tab 用 `w`/会话栏 ✕。
- **移动/交换**：`Alt+Shift+h/j/k/l` 与相邻 Pane 交换位置（i3 的 move left/right）；`Alt+Shift+1..9` 将当前 Tab 移动到工作区 N（若 Tab 内有多个 Pane 整体移动；单 Pane 移动窗格见讨论）。
- **缩放/最大化**：`Alt+f` 临时让当前 Pane 占满终端工作区（不改变树），再按还原；状态栏/边框提示 zoomed。
- **Resize 模式**：`Alt+r` 进入，状态栏提示“调整大小：h/j/k/l 调整当前分割线，Enter/Esc 退出”；在树中找到当前 Pane 的父分割线，按方向扩大/缩小 ratio（最小 10% / 最大 90%），实时 resize PTY；鼠标拖分割线等价。
- **SFTP 绑定**：SFTP 停靠面板始终显示**当前焦点 Pane 所属 Tab/会话**的 SFTP 运行时（每个 Tab/会话保留各自 cwd/过滤/传输）；切焦点 Pane 时 SFTP 视图切换并重列/恢复对应目录。切换 Tab 同理。`s` 开关 SFTP 只影响可见性（全局或当前 Tab 记录）。
- **标签标题**：Tab 标题 = 主机名称（重名可加序号）；Pane 标题栏显示 `主机名:端口 [状态图标]`；host 被删除后对应 Tab/Pane 恢复为“未找到主机”。

### 6.3 鼠标

- Tab 栏/工作区栏 chip 点击切换、✕ 关闭；Pane 点击切焦点（终端单击仍只更新焦点不切模式）；分割线拖动 resize；右键上下文菜单新增“分割（左右/上下）、最大化/还原、移动到工作区…、交换、关闭 Pane”；双击分割线恢复 1:1。
- 所有命中矩形按帧记录到 `Layout`（现有模式），resize 后重算。

---

## 7. 色彩显示需求（C1/C2）

- C1：PTY 申请时传 `TERM`（默认 `xterm-256color`）并通过 env 传 `COLORTERM=truecolor`（`color_mode = "auto"|"truecolor"`）；`color_mode = "256"`/`off` 时不传 COLORTERM，`TERM` 用 `xterm-256color`/`xterm`。测试断言 PTY 请求参数含 COLORTERM/TERM 配置值（mock 或 ssh.rs 单元测试）。
- 确认 24-bit RGB、256 色、16 色、反色/粗体等渲染在 ui_tests 中有色彩缓冲断言。
- 文档：说明彩色输出由远端程序配置决定，给出常见 shell 配置示例（bash/zsh 彩色提示符、`LS_COLORS`、`export COLORTERM=truecolor` 已在会话自动提供）。
- C2（可选）：`[theme]` 配置项允许覆盖 wtui 界面主色（焦点边框、状态栏、强调色、选中行）；提供 1–2 套内置主题；不改变远端终端配色。

---

## 8. 帮助文档精简需求（H1）

- **`?` 速查面板**：
  - 单屏（尽量不滚动）显示：当前上下文（工作区/Tab/Pane/焦点/模式）下最常用的 8–12 个键 + 全局 6–8 个键（`?` 帮助、`q` 退出、`i`/Esc 模式、`Alt` 窗口键等）；两列排版；底部一行提示“按 H 或 F1 查看完整手册”。
  - 保留鼠标「关闭」按钮；Esc/Enter/q 关闭。
- **完整手册**：`H`（新命令模式单键）或 `F1` 或菜单“帮助→完整手册”打开现有长帮助（可滚动、保留搜索/筛选可选）；README 保留完整手册链接/章节但顶部加“5 分钟速查表”。
- `?` 内容仍由 keymap 绑定表自动生成（单一数据源不破坏）；工作区/分屏/i3 键在速查里有专门一小节。
- 提示栏（key bar）保持精简，只显示最常用；`Alt` 层提示在切换/分屏时临时显示在状态栏或速查里。

---

## 9. 持久化需求（P1/P2）

- 保存时机：启动恢复（根据 `restore_workspace`）、布局/标签/工作区/焦点/侧栏/SFTP 状态变化后 debounce（约 500ms）保存，以及正常退出 `q`/确认退出/信号退出时保存；写入 `<config_root>/workspace.json`（0600、临时文件+rename 原子）。
- 恢复流程：
  - `ask`（推荐默认）：启动时若存在非空 workspace.json，弹一次性选择“恢复上次工作区 / 从空白开始（保留文件为 bak？）”；可在配置里改成 `layout`（直接恢复，不询问）或 `off`（不恢复）。
  - 恢复的 Tab/Pane 显示为 **Disconnected/待连接占位**（显示主机名，Enter/R 连接，或双击）；不自动发送密码，不静默使用 vault 密码；`auto_reconnect` 配置若开启可尝试密钥认证重连，密码类仍需用户显式选择/输入（沿用现有凭据安全规则）。
  - 恢复的内容：工作区、Tab 顺序与活动 Tab、分割树与比例、每个 Pane 的主机 id、焦点 Pane、侧栏显隐/宽度、SFTP 显隐/目录。
  - 不保存：密码/口令/主密码/代理认证、过滤输入内容、选区、搜索输入、通知/状态栏历史。
  - 可选 `persist_scrollback_lines > 0`：每 Pane 保存最后 N 行纯文本到独立状态目录，恢复为只读历史（需 alacritty Term 注入或纯文本回放机制，按 P2/P3 评估复杂度；默认关闭，不保存含敏感信息的终端输出需提示风险）。
- 多实例：TUI 启动时对状态目录加文件锁（flock），第二个实例提示“已有 wtui 实例正在使用同一工作区状态”或允许 `--no-instance-lock`；CLI 不参与锁/不写工作区状态。
- 主机被删除/配置损坏：恢复时跳过无效 Tab/Pane 并在状态栏/启动提示汇总；workspace.json 解析失败改名备份并从空白开始，不影响 config/vault。

---

## 10. 分阶段实施建议

- **阶段 A（低风险，快速见效）**：C1 色彩（TERM/COLORTERM 配置与测试）；H1 帮助拆分（`?` 速查 + `H`/F1 完整手册）；T1 Tab 概念文档与帮助明确（`1-9`/`[`/`]`/`w`/点击）。
- **阶段 B（核心交互）**：W1 工作区模型（Workspace/Tab/Pane 数据结构、工作区栏、Alt+1..9、移动 Tab）；S1 方向性焦点（含 SFTP/侧栏几何选择）；S2 分屏（Alt+v/b、Alt+h/j/k/l、Alt+w、Alt+f、PTY resize 同步、Pane 标题/边框、鼠标拖分割线）。
- **阶段 C（持久化）**：P1 workspace.json 保存/恢复、`restore_workspace` 模式、启动恢复占位与安全边界、单实例锁、损坏降级。
- **阶段 D（i3 增强与主题）**：W2 交换/移动、resize 模式、布局平衡、工作区命名/重命名、标签布局切换；C2 主题配置。
- **阶段 E**：P2 可选回滚持久化、macOS 清单更新、全量文档与测试报告。

每个阶段均需：`cargo test` 全过（含新增布局/焦点/持久化/快捷键/色彩/帮助测试与 PTY 冒烟）、clippy -D warnings、fmt、release build、README/TEST_REPORT/ROADMAP 更新；回归现有功能（会话栏、SFTP、转发、搜索、URL、自定义键、导出导入、WindTerm 导入、CLI）。

---

## 11. 待与主人讨论的问题

1. **层级模型**：是否采用“Workspace → Tab（连接）→ Pane（分屏）”？还是更纯 i3 的“工作区=平铺树+tabbed 容器”？
2. **快捷键层**：是否用 `Alt`（macOS Option，需外层终端启用 Option as Meta）作为 i3 Mod 层？是否同时在终端模式拦截 Alt 窗口键（默认不拦截，保持远端 Alt 可用）？如果不用 Alt，是否接受命令模式大写单键（H/J/K/L/V/B/Z 等）备选？
3. **分屏/新标签交互**：分割后新 Pane 是弹主机选择器，还是默认复制当前主机会话？侧栏 Enter/双击是否总在当前工作区新建 Tab？
4. **SFTP 面板定位**：保持底部停靠并跟随当前焦点 Pane（推荐），还是改为可分割的独立 tile？
5. **持久化默认**：`restore_workspace` 默认 `ask` 还是直接 `layout`（仅恢复布局不自动连接）？是否需要崩溃后恢复 + 退出时保存；是否需要可选的终端回滚文本保存？
6. **恢复连接**：恢复后的占位是否需要“一键全部重连”（密钥类自动、密码类弹凭据选择）？
7. **工作区命名**：固定 1–9 数字即可，还是支持命名工作区（i3 named workspace）？
8. **帮助精简程度**：`?` 一屏速查（当前上下文 10 条左右 + 全局）+ `H`/F1 完整手册是否符合预期？README 是否也压缩出速查表？
9. **颜色**：只需 `COLORTERM=truecolor` + TERM/color_mode 配置，还是也需要 wtui 界面 `[theme]` 主题？
10. **移动范围**：i3 的“移动/交换窗格、resize 模式、最大化、标签布局切换”是否都要，还是先做核心分屏+工作区+方向焦点，其余后置？

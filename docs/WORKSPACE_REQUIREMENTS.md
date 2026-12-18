# wtui 需求设计：i3 平铺树、工作区/分屏、持久化、设置与主题、帮助/色彩（v0.2 已确认）

> 状态：需求设计 v0.2（2026-12-18），**仅需求设计，未写代码**。v0.2 已吸收主人对 v0.1 讨论项的决定。
> 基线：master `f6daada`（v0.2.1 之后）。

## 0. 主人已确认的决策（v0.2）

| 讨论项 | 决定 |
| --- | --- |
| 管理模型 | 采用 **i3wm 平铺树**（推荐：工作区根容器默认是 `tabbed`，每个 Tab 内部可任意分割；兼得“每连接 Tab”与 i3 平铺树） |
| 修饰键 | 实现**自适应的 Command/Super 修饰键**，并为按键系统加入完整修饰键（Super/Ctrl/Alt/Shift）支持与回退 |
| 分屏新窗格 | 弹**主机选择器**（选择主机后连接；取消则不留空 Pane） |
| SFTP 面板 | 保持**底部停靠**，跟随当前焦点 Pane 所属会话（切换 Pane/Tab 时切换显示对应 SFTP 状态） |
| 状态恢复 | **直接恢复**（不弹询问）；恢复后 Pane 为待连接状态，**聚焦某个 Pane 后按 Enter（或 R/双击）再触发连接**（沿用现有凭据选择/密码规则）；支持**可选**保存终端回滚文本 |
| i3 增强 | **全都要**（交换/移动、tabbed/stacked、resize 模式、最大化、平衡、focus parent/child、工作区命名、鼠标拖动分割线等） |
| 设置 | 增加**设置面板**：切换主题 + 切换若干常用配置项，可即时生效并写回配置 |

---

## 1. 现状评估（保留自 v0.1）

1. **彩色**：渲染器已支持 16/256/24-bit（`color_to_ratatui`），但 PTY 固定 `TERM=xterm-256color` 且未传 `COLORTERM=truecolor`；彩色提示符/LS_COLORS 等属远端 shell 配置。
2. **持久化**：目前只保存 config/vault/known_hosts/forwards，不保存打开的 Tab、分屏、焦点、SFTP/侧栏状态。
3. **帮助**：`?` 把上下文键位和长手册放同一弹窗，偏长。
4. **Tab**：已有会话栏 + `1-9`/`[`/`]`/`w`/点击，有了基础但概念未正式化为 Tab。
5. **SFTP 切换**：目前是线性循环焦点；改为 i3 方向性焦点。
6. **主题/设置**：界面配色固定，无设置面板。

---

## 2. 核心模型：i3 平铺树

### 2.1 结论与理由

采用 **i3 容器树**，并推荐一个终端场景优化：**每个工作区（Workspace）的根容器默认是 `Tabbed` 容器**。

- **为什么不是纯 tmux/zellij 模型**：tmux 的 session→window→pane 层级固定，无法把一个 tab 或整个工作区任意重排成 i3 那样横竖嵌套；zellij 接近但仍缺少工作区/跨工作区移动等。i3 树更通用，所有布局都是同一棵树。
- **为什么根容器默认 Tabbed**：保留“每个连接一个 Tab”的直觉（Tab 栏即根 Tabbed 容器的子节点，对应现有会话栏/`1-9`/`[` `]`/`w` 行为），同时每个 Tab 可以递归分割，i3 的 `tabbed`/`stacked`/`split` 布局命令可在任意容器上使用。
- **结果**：本质上仍是 i3 树（`Split` / `Tabbed` / `Stacked` / `Leaf`），根默认 `Tabbed`；不是固定三层结构，任何层级都可以再 split/tabbed/stacked。

### 2.2 节点类型与树结构

```text
Workspace（工作区，编号 1..9，可选名称）
  root: Container（默认 Tabbed，可被 i3 布局命令改为 Splith/Splitv/Stacked）
    └── Tab 1: Container（可再分割/嵌套）
          ├── Leaf(Pane A)  ← 一个终端会话
          └── Split(H, 0.5)
                ├── Leaf(Pane B)
                └── Leaf(Pane C)
    └── Tab 2: Leaf(Pane D)
```

```rust
enum Container {
    Leaf { pane: PaneId },                         // 一个终端窗格（绑定 SessionRecord / host）
    Split { orient: Horizontal|Vertical, ratio: f32, children: Vec<Container>, active: usize },
    Tabbed  { children: Vec<Container>, active: usize },
    Stacked { children: Vec<Container>, active: usize }, // 标题列表布局（i3 stacked）
}
```
（实现取父子容器树，每个容器有 parent；Split 方向 + 比例；布局模式 `Splith|Splitv|Tabbed|Stacked` 可挂在任意容器上，支持 i3 `move container`/`focus parent`。）

### 2.3 操作语义（i3 对齐）

- **新连接/新 Tab**：侧栏 Enter/双击 或 `Mod+n`（或命令模式 `n`）→ 弹主机选择器 → 在**当前工作区根容器**（root Tabbed）新开一个 Tab；显示在 Tab 栏；成为焦点。
- **分屏（新 Pane）**：对当前焦点 Leaf 执行 `Mod+v`（左右并排）/`Mod+b`（上下堆叠）→ 弹主机选择器 → 选中后在原 Leaf 位置生成 `Split` 容器（原 Pane + 新 Pane），焦点移到新 Pane。取消选择器则恢复原样不留空 Pane。
- **焦点**：方向性焦点按矩形几何找最近容器叶子（含停靠的侧栏/SFTP，见 §5）。
- **布局模式**：`Mod+w` 把当前容器切为 `Tabbed`；`Mod+s` 切为 `Stacked`；`Mod+e` 切换分割方向；`Mod+Shift+space` 切回 Split；`Mod+0` 平衡布局。
- **移动/交换**：`Mod+Shift+h/j/k/l` 移动容器方向（按 i3 move left/right/up/down）；`Mod+Shift+1..9` 把当前容器移动到工作区 N。
- **resize**：`Mod+r` 进入 resize 模式（状态栏提示 `调整大小: h/j/k/l 调整分割线，Enter/Esc 退出`），每次 5%（10%–90% 限制）；或鼠标拖动分割线（实时调整 ratio 并重排）。
- **focus parent / child**：`Mod+a` 聚焦父容器（i3 focus parent；再按循环/回子）；child 由方向/点击完成。
- **最大化/全屏**：`Mod+f` 切换当前 Pane/容器占满终端工作区（不改树）；状态栏/标题标记 zoom/fullscreen。
- **关闭**：`Mod+c`（或 `Mod+Shift+x`）关闭当前 Pane/容器（有活动连接时确认）；单 Pane 等于关闭其 Tab。

---

## 3. 修饰键系统（自适应 Command/Super）

### 3.1 需求

- 引入抽象 `Mod`（i3 的 Modifier）：
  - **默认 `auto`**：优先尝试让外层终端发送 Super/Command 组合键；若终端不支持或事件被外层终端吞掉，则回退到 `Alt`（Option/⌥ 需终端开启 Option as Meta）。
  - 允许配置/设置显式选择：`window_mod_key = "auto" | "super" | "alt" | "ctrl+alt" | "ctrl+shift"`。
- 为按键系统加入完整修饰键支持：
  - `KeySpec`/`KeyChord` 扩展支持 `super`（Cmd/Win）、`ctrl`、`alt`、`shift` 任意组合（放开 `[keybindings]` 对窗口 intents 的修饰键覆盖；保留普通命令模式 intents 冲突校验）。
  - 命令模式入口不再无条件丢弃 Ctrl/Alt/Super 组合键：先匹配窗口管理绑定表（Mod 层），再走复制/粘贴等；终端模式下默认仍把 Alt/Ctrl 组合原样发给远端（`window_mod_in_terminal = false` 可配）。
- **平台/终端适配与探测**：
  - 外层终端若支持 kitty keyboard protocol（kitty/WezTerm/Ghostty/foot 等）可尝试通过 crossterm 启用增强协议接收 Super 组合；探测/启用失败不报错，自动降级为 Alt。
  - macOS Terminal.app/iTerm2 中 Cmd 组合大量被终端自身占用（Cmd+1..9 切终端 tab、Cmd+C/V 等），无法保证送达；`auto` 在无法确认支持时选择 `Alt`，并在帮助/状态提示当前实际 Mod 键；用户可在设置中改选 Super 或 Ctrl+Alt。
  - Linux 下 Super 常被桌面 WM 占用，同理提供显式配置。
  - 复制粘贴快捷键（Ctrl+Shift+C/V、Cmd+C/V）优先于窗口绑定。
- 提示与覆盖：速查/完整手册/提示栏显示当前 Mod 键（`Alt+...` 或 `Super+...`）；`[keybindings]` 可覆盖窗口 intent 为任意键组合（含修饰键）。

### 3.2 Mod 键位表（草案）

| 操作 | 键（Mod = 自适应 Alt/Super） | i3 对应 |
| --- | --- | --- |
| 方向焦点 | `Mod+h/j/k/l` | focus left/down/up/right |
| 切换工作区 | `Mod+1..9` | workspace switch |
| 移动容器到工作区 | `Mod+Shift+1..9` | move container to workspace |
| 左右分屏 | `Mod+v` | split v |
| 上下分屏 | `Mod+b` | split h |
| 切换分割方向 | `Mod+e` | toggle split |
| 标签布局 | `Mod+w` | layout tabbed |
| 堆叠布局 | `Mod+s` | layout stacking |
| 切回分割布局 | `Mod+Shift+space` | default/split |
| 最大化/全屏 | `Mod+f` | fullscreen |
| 调整大小模式 | `Mod+r` | resize mode |
| 移动/交换容器 | `Mod+Shift+h/j/k/l` | move left/right/up/down |
| 平衡布局 | `Mod+0` | balance |
| 聚焦父容器 | `Mod+a` | focus parent |
| 关闭当前 Pane/容器 | `Mod+c` | （close，确认后） |
| 新 Tab / 新连接 | `Mod+n`（及命令模式 `n`） | 当前工作区根容器新开 Tab |
| 重命名工作区 | `Mod+Shift+n` | rename workspace |
| 终端模式 | 默认 Alt/Ctrl 给远端 | `window_mod_in_terminal=false` 可配 |

> 最终键表在实现前再与主人确认一次（尤其 Mod+w/s/e/f/r/c 与现有单键的关系：命令模式单键不变，Mod 组合是独立层）。

---

## 4. 工作区、标准操作与 Tab 切换

- **工作区**：编号 1–9 + 可选名称（`Mod+Shift+n` 重命名；工作区栏显示 `1:名称`）；启动默认工作区 1；`Mod+1..9` 切到不存在的工作区按需创建；空且非活动工作区回收策略见 §10。
- **工作区栏**：菜单条下一行显示工作区 chips；活动高亮、有活动连接/未读标记；鼠标点击切换；宽度不足省略；可配置 `workspace_bar = true`。
- **Tab 切换（每个连接）**：命令模式 `1`–`9` 选当前工作区根 Tabbed 的第 N 个子节点（保留现有会话切换行为；根不是 Tabbed 时给状态栏提示），`[`/`]` 循环，`w` 关闭当前 Tab，Tab 栏（原会话栏）chips 点击/✕；右键菜单；`Mod+n` 新 Tab；Tab 显示主机名 + 状态图标。
- **主机选择器**：新建 Tab（`Mod+n`/命令模式 `n`/侧栏 Enter、双击）与分屏新 Pane（`Mod+v`/`Mod+b`）均弹主机选择器（复用现有列表/过滤/滚动组件，键盘/鼠标可操作；`Esc` 取消）；选择后连接；分屏取消删除占位。
- **SFTP 面板**：底部停靠，绑定当前焦点 Pane 所属会话的 SFTP 运行时；切 Pane/Tab 时切换显示对应 cwd/过滤/传输；非 Connected 显示禁用占位；`s` 开关可见性；沿用 R5 每会话 `SftpRuntime`、覆盖确认、传输队列、本地浏览器等。
- **侧栏**：右侧停靠（保持现状），参与方向性焦点。
- **焦点与模式**：保留 Command/Terminal 两模式；点终端 Pane 只切焦点不改模式；Command 模式下可选切换焦点 Pane。

---

## 5. 方向性焦点与鼠标

- 焦点区域：终端树所有可见 Leaf 矩形 + 可见侧栏 + 可见 SFTP 停靠面板。`Mod+h/j/k/l` 方向选择按 i3 几何算法（候选主方向 > 0、投影重叠/边距惩罚），无候选不动并状态栏提示。
- 保留 `Tab`/`Shift+Tab` 循环备用；SFTP 内 `h` 隐藏文件开关保持，离开用 `Mod+h`/`Tab`/方向键。
- 鼠标：点击 Pane/Tab 栏/工作区栏切换；拖动分割线 resize（实时 window-change）；双击分割线 1:1；右键菜单（分割、布局、移动、关闭）；命中矩形随帧记录、resize 重算。

---

## 6. 持久化与恢复（已确认）

- 文件：`<config_root>/workspace.json`（0600，版本号，原子写；损坏则备份 `workspace.json.bak` 后从空白开始）。
- 保存内容：工作区（id/name/顺序/固定标记）、每个工作区根容器树（所有 Container 类型、方向、ratio、active）、每个 Leaf 的主机 `host_id`、焦点 Pane/活动 Tab、侧栏显隐/宽度、SFTP 显隐与每会话 cwd。
- **恢复流程（直接恢复）**：启动时若 `workspace.json` 存在则**直接恢复布局，不弹询问**（默认 `restore_workspace = "layout"`；保留 `off` 禁用）；所有 Leaf 恢复为 **Disconnected/待连接占位**（标题显示原主机名/“未找到主机”），**不自动发起网络连接**。
- **连接触发**：聚焦某个待连接 Pane 后按 **Enter**（或 `R`、双击 Pane）→ 正常连接流程：密钥/已绑定口令按既有规则，需要密码时弹凭据选择/密码输入（**不静默发送未选择密码**）；连接成功后清占位，恢复该 Pane/Tab 对应 SFTP（若有）与转发重启；可选 `restore_auto_connect = false`（默认 false；true 时安全凭据可用则自动连，密码类仍弹窗）。
- **回滚文本持久化（可选配置）**：`persist_scrollback_lines = 0`（默认关闭）；设为 N（建议 100..=10000）时保存各 Pane 最后 N 行**纯文本**（不做 ANSI 注入；去尾部空白）到 `<config_root>/scrollback/<pane-id>.txt`（0600，目录 0700）；恢复时把文本作为只读历史显示在该 Pane 打开前的回滚区（具体注入方案实现时细化）；文档提示“回滚文本可能含敏感输出，默认不保存”；可选 `persist_scrollback_ansi` 后置。
- 单实例锁（flock）防并发覆盖；CLI 不读写 workspace；结构变化 debounce（~500ms）+ 正常退出/信号保存；崩溃后保留上次保存。

---

## 7. 设置面板与主题（已确认新增）

### 7.1 设置面板

- 入口：顶部菜单（视图/设置→设置…）与命令模式新键 `,`；打开 `SettingsModal`（键盘/鼠标，复用滚动/表单组件）。
- 配置项（即时生效并写回 `config.toml`，原子保存；提供“恢复默认”；Esc 关闭）：
  - **外观/主题**：`theme`（内置 `default`/`midnight`/`solarized-dark`/`gruvbox-dark`/`high-contrast`/`light`，色板实现时定稿）；显示快捷键提示栏；显示工作区栏/会话栏；侧栏默认显隐/宽度；SFTP 默认显隐。
  - **终端/显示**：`term`、`color_mode`、`wheel_scroll_lines`、`bell_enabled`、`persist_scrollback_lines`。
  - **工作区/连接**：`restore_workspace`、`restore_auto_connect`、`window_mod_key`、`window_mod_in_terminal`、`auto_reconnect`、保活/超时等。
  - **行为**：`host_sort`、`download_dir`（文本编辑）、`show_hidden_files`。
- 分类分页/分组，底部操作提示；`[theme.colors]` 自定义覆盖可后置。

### 7.2 主题系统

- `theme` 名写入 `config.toml`（`[general].theme = "default"`）；TUI chrome 颜色集：菜单栏、工作区/Tab 栏、状态栏、提示栏、焦点边框、选中行、强调色、成功/错误/警告、模态框背景/边框、Pane 标题栏；不影响远端 ANSI 调色板（后续可加终端 16 色映射）。
- 内置主题为代码常量表；默认主题保持现有 UI 测试外观不变。

---

## 8. 帮助精简与色彩（保留 v0.1 并确认）

- **帮助**：`?` = 一屏上下文速查（当前模式/焦点/工作区/分屏常用 8–12 键 + 全局键 + 当前 Mod 键窗口管理摘要）；底部提示“按 `H`/`F1` 查看完整手册”；`H`/`F1`/菜单“帮助→完整手册”打开现有长帮助（可滚动、可搜索）；README 加 5 分钟速查表；由 keymap 单一数据源生成。
- **色彩**：`TERM` 可配置（默认 `xterm-256color`）+ 默认 PTY env 传 `COLORTERM=truecolor`（`color_mode = auto|truecolor|256|off`）；渲染器已支持 16/256/24-bit，补测试断言；README 说明彩色提示符等由远端 shell 程序配置决定；主题见 §7。

---

## 9. 分阶段实施建议（更新）

- **阶段 A（基础体验）**：C1 色彩（`TERM/COLORTERM/color_mode`）；H1 `?` 速查 + `H`/F1 完整手册；设置面板框架 + 主题系统与基础主题；Tab 概念/帮助文档明确。
- **阶段 B（i3 核心）**：i3 容器树数据结构与布局渲染；`Mod` 自适应修饰键系统与 `[keybindings]` 修饰键扩展；工作区栏/切换/命名；新 Tab/分屏主机选择器；方向性焦点；SFTP 跟随焦点 Pane；核心快捷键与鼠标（点击/拖分割线/右键）。
- **阶段 C（持久化）**：`workspace.json` 直接恢复布局、待连接占位、Enter/R/双击连接、SFTP/cwd 恢复、可选 `persist_scrollback_lines` 文本保存/恢复、单实例锁与损坏降级。
- **阶段 D（i3 增强与设置完善）**：全部 i3 增强（move/swap、tabbed/stacked、focus parent、平衡布局、resize 模式细节、最大化/全屏、工作区改名/移动、拖拽、菜单项）；设置面板补齐全部配置项与主题实时预览/保存；自定义键覆盖窗口 intents。
- **阶段 E（收尾）**：全量测试/冒烟/clippy/fmt/release；README/TEST_REPORT/ROADMAP/需求文档同步；macOS 清单与终端（Terminal.app/iTerm2/kitty）Mod 键验证。

每阶段验收：`cargo test`、clippy -D warnings、fmt、release、pty_smoke 全 PASS；回归现有功能（SFTP/转发/搜索/自定义键/导出导入/WindTerm/CLI/会话栏）。

---

## 10. 实现前待定稿的小点

1. `Mod+w/s/e/f/r/c` 键位与现有单键的提示栏展示方式（Mod 层提示何时显示）。
2. 空工作区回收策略（离开后自动回收空且未命名工作区？）。
3. 回滚文本恢复的显示形式（只读历史块 vs 注入 scrollback；重连后是否保留）与默认上限。
4. 主题内置清单与色板（实现时给出 4–6 套）。
5. `Mod` 键在 Terminal.app/iTerm2/kitty 的实际可达性（实现时按终端能力自动降级并在 macOS 清单验证）。

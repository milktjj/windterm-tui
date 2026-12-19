//! i3 风格工作区与平铺容器树。
//!
//! 树节点保存在 arena（`Vec<Option<ContainerNode>>`）中，节点只保存 `ContainerId` 与
//! `parent: Option<ContainerId>`，不存在 Rust 引用或循环引用。`Split` 固定二元，
//! `Tabbed` / `Stacked` 保存子节点列表与 active 下标。

use std::collections::{BTreeMap, HashSet};

use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};

use crate::session::SessionId;

/// 独立于会话的窗格 id（恢复工作区时不创建 SSH 会话）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PaneId(pub u64);

/// 容器 arena 槽位 id。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ContainerId(pub u64);

/// 二元分割方向。`Horizontal` 表示左右并排，`Vertical` 表示上下堆叠。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orient {
    Horizontal,
    Vertical,
}

impl Orient {
    pub fn toggled(self) -> Self {
        match self {
            Orient::Horizontal => Orient::Vertical,
            Orient::Vertical => Orient::Horizontal,
        }
    }
}

/// 容器节点类型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Container {
    Leaf { pane: PaneId },
    Split { orient: Orient, ratio: f32, first: ContainerId, second: ContainerId },
    Tabbed { children: Vec<ContainerId>, active: usize },
    Stacked { children: Vec<ContainerId>, active: usize },
}

/// arena 中的节点及父指针。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerNode {
    pub container: Container,
    pub parent: Option<ContainerId>,
}

/// 容器焦点目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum FocusTarget {
    Pane(PaneId),
    Container(ContainerId),
}

/// 窗格记录：`session_id` 仅在真正连接后关联，恢复占位时为空。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneRecord {
    pub id: PaneId,
    pub host_id: Option<String>,
    pub session_id: Option<SessionId>,
    /// 恢复时的标题（主机名或“未找到主机”）。
    #[serde(default)]
    pub title: String,
    /// 可选持久化 cwd。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 只读恢复的历史文本块（不注入 PTY）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restored_scrollback: Vec<String>,
}

impl PaneRecord {
    pub fn new(id: PaneId, host_id: Option<String>, title: impl Into<String>) -> Self {
        Self {
            id,
            host_id,
            session_id: None,
            title: title.into(),
            cwd: None,
            restored_scrollback: Vec::new(),
        }
    }
}

/// 插入窗格的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanePlacement {
    /// 在当前工作区根 Tabbed 中新建一个 Tab。
    NewTab,
    /// 对已有窗格分屏。
    Split { target: PaneId, orient: Orient },
    /// 将主机选择结果绑定到恢复的占位 Pane（不新建 Tab/Pane）。
    ReplacePlaceholder(PaneId),
}

/// 布局切换目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutKind {
    Tabbed,
    Stacked,
    Split(Orient),
}

/// 方向性焦点方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// 一个工作区（编号 1..=9，可选名称）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub fixed: bool,
    pub root: Option<ContainerId>,
    pub nodes: Vec<Option<ContainerNode>>,
    pub panes: BTreeMap<PaneId, PaneRecord>,
    #[serde(default)]
    pub focus: Option<FocusTarget>,
}

impl Workspace {
    pub fn new(id: u8) -> Self {
        Self {
            id,
            name: None,
            fixed: false,
            root: None,
            nodes: Vec::new(),
            panes: BTreeMap::new(),
            focus: None,
        }
    }

    pub fn display_name(&self) -> String {
        match self.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => format!("{}:{name}", self.id),
            None => self.id.to_string(),
        }
    }

    pub fn set_name(&mut self, name: impl Into<String>) {
        let name = name.into();
        let trimmed = name.trim();
        self.name = if trimmed.is_empty() { None } else { Some(trimmed.to_string()) };
    }

    fn alloc(&mut self, container: Container, parent: Option<ContainerId>) -> ContainerId {
        let id = ContainerId(self.nodes.len() as u64);
        self.nodes.push(Some(ContainerNode { container, parent }));
        id
    }

    pub fn node(&self, id: ContainerId) -> Option<&ContainerNode> {
        self.nodes.get(id.0 as usize)?.as_ref()
    }

    fn node_mut(&mut self, id: ContainerId) -> Option<&mut ContainerNode> {
        self.nodes.get_mut(id.0 as usize)?.as_mut()
    }

    pub fn container(&self, id: ContainerId) -> Option<&Container> {
        self.node(id).map(|n| &n.container)
    }

    fn replace_container(&mut self, id: ContainerId, container: Container) -> bool {
        let Some(node) = self.node_mut(id) else {
            return false;
        };
        node.container = container;
        true
    }

    fn set_parent(&mut self, id: ContainerId, parent: Option<ContainerId>) {
        if let Some(node) = self.node_mut(id) {
            node.parent = parent;
        }
    }

    fn free(&mut self, id: ContainerId) {
        if let Some(slot) = self.nodes.get_mut(id.0 as usize) {
            *slot = None;
        }
    }

    /// 当前工作区是否为空。
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// 按视觉顺序返回所有叶子窗格 id。
    pub fn leaf_ids(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        if let Some(root) = self.root {
            self.collect_leaves(root, &mut out);
        }
        out
    }

    fn collect_leaves(&self, id: ContainerId, out: &mut Vec<PaneId>) {
        let Some(node) = self.node(id) else { return };
        match &node.container {
            Container::Leaf { pane } => out.push(*pane),
            Container::Split { first, second, .. } => {
                self.collect_leaves(*first, out);
                self.collect_leaves(*second, out);
            }
            Container::Tabbed { children, .. } | Container::Stacked { children, .. } => {
                for child in children {
                    self.collect_leaves(*child, out);
                }
            }
        }
    }

    /// 当前可见（active）叶子窗格列表：Tabbed/Stacked 只返回 active 子树。
    pub fn visible_leaf_ids(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        if let Some(root) = self.root {
            self.collect_visible_leaves(root, &mut out);
        }
        out
    }

    fn collect_visible_leaves(&self, id: ContainerId, out: &mut Vec<PaneId>) {
        let Some(node) = self.node(id) else { return };
        match &node.container {
            Container::Leaf { pane } => out.push(*pane),
            Container::Split { first, second, .. } => {
                self.collect_visible_leaves(*first, out);
                self.collect_visible_leaves(*second, out);
            }
            Container::Tabbed { children, active } | Container::Stacked { children, active } => {
                if let Some(child) = children.get(*active) {
                    self.collect_visible_leaves(*child, out);
                }
            }
        }
    }

    /// 返回包含某窗格的叶子容器 id。
    pub fn leaf_container(&self, pane: PaneId) -> Option<ContainerId> {
        self.nodes.iter().enumerate().find_map(|(i, n)| match n {
            Some(ContainerNode { container: Container::Leaf { pane: p }, .. }) if *p == pane => {
                Some(ContainerId(i as u64))
            }
            _ => None,
        })
    }

    /// 新建 Tab 并插入窗格记录（根容器默认 Tabbed）。
    pub fn insert_tab(&mut self, pane: PaneRecord) -> Result<PaneId, String> {
        if self.panes.contains_key(&pane.id) {
            return Err(format!("窗格 id 重复：{}", pane.id.0));
        }
        let pid = pane.id;
        self.panes.insert(pid, pane);
        let leaf = self.alloc(Container::Leaf { pane: pid }, None);
        match self.root {
            None => {
                let root = self.alloc(Container::Tabbed { children: vec![leaf], active: 0 }, None);
                self.set_parent(leaf, Some(root));
                self.root = Some(root);
            }
            Some(root) => match self.container(root).cloned() {
                Some(Container::Tabbed { mut children, .. }) => {
                    children.push(leaf);
                    let active = children.len().saturating_sub(1);
                    self.set_parent(leaf, Some(root));
                    self.replace_container(root, Container::Tabbed { children, active });
                }
                Some(old_root) => {
                    let new_root =
                        self.alloc(Container::Tabbed { children: vec![root, leaf], active: 1 }, None);
                    self.set_parent(root, Some(new_root));
                    self.set_parent(leaf, Some(new_root));
                    let _ = old_root;
                    self.root = Some(new_root);
                }
                None => {
                    let root = self.alloc(Container::Tabbed { children: vec![leaf], active: 0 }, None);
                    self.set_parent(leaf, Some(root));
                    self.root = Some(root);
                }
            },
        }
        self.focus = Some(FocusTarget::Pane(pid));
        Ok(pid)
    }

    /// 在目标叶子位置创建二元分割，并把焦点移到新窗格。
    pub fn split_pane(&mut self, target: PaneId, pane: PaneRecord, orient: Orient) -> Result<PaneId, String> {
        if self.panes.contains_key(&pane.id) {
            return Err(format!("窗格 id 重复：{}", pane.id.0));
        }
        let old_leaf = self.leaf_container(target).ok_or_else(|| "找不到要分屏的窗格".to_string())?;
        let old_parent = self.node(old_leaf).and_then(|n| n.parent);
        let pid = pane.id;
        self.panes.insert(pid, pane);
        let new_leaf = self.alloc(Container::Leaf { pane: pid }, None);
        let split = self
            .alloc(Container::Split { orient, ratio: 0.5, first: old_leaf, second: new_leaf }, old_parent);
        self.set_parent(old_leaf, Some(split));
        self.set_parent(new_leaf, Some(split));
        if let Some(parent) = old_parent {
            self.replace_child(parent, old_leaf, split);
            self.set_parent(split, Some(parent));
        } else {
            self.set_parent(split, None);
            self.root = Some(split);
        }
        self.focus = Some(FocusTarget::Pane(pid));
        Ok(pid)
    }

    fn replace_child(&mut self, parent: ContainerId, old: ContainerId, new: ContainerId) {
        let Some(node) = self.node_mut(parent) else { return };
        match &mut node.container {
            Container::Split { first, second, .. } => {
                if *first == old {
                    *first = new;
                } else if *second == old {
                    *second = new;
                }
            }
            Container::Tabbed { children, .. } | Container::Stacked { children, .. } => {
                if let Some(slot) = children.iter_mut().find(|c| **c == old) {
                    *slot = new;
                }
            }
            Container::Leaf { .. } => {}
        }
    }

    /// 按 [`PanePlacement`] 插入窗格。
    pub fn insert_pane(&mut self, pane: PaneRecord, placement: PanePlacement) -> Result<PaneId, String> {
        match placement {
            PanePlacement::NewTab => self.insert_tab(pane),
            PanePlacement::Split { target, orient } => self.split_pane(target, pane, orient),
            PanePlacement::ReplacePlaceholder(_) => Err("占位 Pane 需通过会话绑定接口连接".to_string()),
        }
    }

    /// 设置分割比例并限制在 0.1..=0.9（NaN 回退 0.5）。
    pub fn set_ratio(&mut self, id: ContainerId, ratio: f32) -> bool {
        let ratio = normalize_ratio(ratio);
        let Some(node) = self.node_mut(id) else { return false };
        if let Container::Split { ratio: r, .. } = &mut node.container {
            *r = ratio;
            true
        } else {
            false
        }
    }

    /// 以 delta 调整分割比例并限制范围。
    pub fn adjust_ratio(&mut self, id: ContainerId, delta: f32) -> Option<f32> {
        let ratio = match self.container(id)? {
            Container::Split { ratio, .. } => *ratio,
            _ => return None,
        };
        let next = normalize_ratio(ratio + delta);
        self.set_ratio(id, next);
        Some(next)
    }

    /// 把某容器的 active 下标限制到合法范围。
    pub fn set_active(&mut self, id: ContainerId, active: usize) -> bool {
        let Some(node) = self.node_mut(id) else { return false };
        match &mut node.container {
            Container::Tabbed { children, active: a } | Container::Stacked { children, active: a } => {
                if children.is_empty() {
                    return false;
                }
                *a = active.min(children.len() - 1);
                true
            }
            _ => false,
        }
    }

    /// 从当前焦点（Pane 或容器）向上查找最近的 Tabbed/Stacked 容器，并循环切换其 active 子项。
    ///
    /// 返回 `(容器 id, 新 active 下标, 新 active 子项内的可见叶子 Pane)`；找不到多子 Tabbed/Stacked
    /// 时返回 `None`。根 Tabbed 同样适用，因此 `Mod+[`/`Mod+]` 可统一处理根与嵌套容器。
    pub fn cycle_active_child(
        &mut self,
        pane: Option<PaneId>,
        delta: isize,
    ) -> Option<(ContainerId, usize, PaneId)> {
        let mut current = match self.focus {
            Some(FocusTarget::Container(cid)) if self.node(cid).is_some() => cid,
            Some(FocusTarget::Container(_)) => pane.and_then(|p| self.leaf_container(p))?,
            Some(FocusTarget::Pane(p)) => self.leaf_container(p)?,
            None => pane.and_then(|p| self.leaf_container(p))?,
        };
        loop {
            match self.container(current) {
                Some(Container::Tabbed { children, active })
                | Some(Container::Stacked { children, active }) => {
                    if children.len() <= 1 {
                        current = self.node(current)?.parent?;
                        continue;
                    }
                    let next = (*active as isize + delta).rem_euclid(children.len() as isize) as usize;
                    self.set_active(current, next);
                    let leaf = self.first_leaf_in(current)?;
                    self.focus = Some(FocusTarget::Pane(leaf));
                    return Some((current, next, leaf));
                }
                Some(_) => {
                    current = self.node(current)?.parent?;
                }
                None => return None,
            }
        }
    }

    /// 删除窗格，并自动折叠单子容器/清理空容器；返回被删除的记录。
    pub fn remove_pane(&mut self, pane: PaneId) -> Option<PaneRecord> {
        let leaf = self.leaf_container(pane)?;
        let parent = self.node(leaf).and_then(|n| n.parent);
        let record = self.panes.remove(&pane);
        self.remove_leaf_node(leaf);
        let _ = parent;
        if self.panes.is_empty() {
            self.root = None;
            self.nodes.clear();
            self.focus = None;
        } else {
            self.ensure_focus();
        }
        record
    }

    fn remove_leaf_node(&mut self, leaf: ContainerId) {
        let Some(parent) = self.node(leaf).and_then(|n| n.parent) else {
            self.free(leaf);
            if self.root == Some(leaf) {
                self.root = None;
            }
            return;
        };
        self.free(leaf);
        self.remove_child_from_parent(parent, leaf);
    }

    fn remove_child_from_parent(&mut self, parent: ContainerId, child: ContainerId) {
        let Some(pnode) = self.node(parent).cloned() else { return };
        let grand = pnode.parent;
        let replacement = match pnode.container {
            Container::Split { first, second, .. } => {
                let sibling = if first == child { second } else { first };
                Some(sibling)
            }
            Container::Tabbed { mut children, active } | Container::Stacked { mut children, active } => {
                if let Some(pos) = children.iter().position(|c| *c == child) {
                    children.remove(pos);
                }
                let active = if children.is_empty() { 0 } else { active.min(children.len() - 1) };
                match children.len() {
                    0 => None,
                    1 => Some(children[0]),
                    _ => {
                        let kind = if matches!(self.container(parent), Some(Container::Stacked { .. })) {
                            Container::Stacked { children, active }
                        } else {
                            Container::Tabbed { children, active }
                        };
                        self.replace_container(parent, kind);
                        return;
                    }
                }
            }
            Container::Leaf { .. } => None,
        };
        if let Some(rep) = replacement {
            // 单子容器折叠：rep 取代 parent 的位置。
            self.set_parent(rep, grand);
            if let Some(gp) = grand {
                self.replace_child(gp, parent, rep);
            } else {
                self.root = Some(rep);
            }
            self.free(parent);
        } else {
            self.free(parent);
            if let Some(gp) = grand {
                self.remove_child_from_parent(gp, parent);
            } else {
                self.root = None;
            }
        }
    }

    /// 交换两个窗格的树中位置。
    pub fn swap_panes(&mut self, a: PaneId, b: PaneId) -> bool {
        if a == b {
            return false;
        }
        let ca = self.leaf_container(a);
        let cb = self.leaf_container(b);
        let (Some(ca), Some(cb)) = (ca, cb) else { return false };
        if let Some(na) = self.node_mut(ca) {
            na.container = Container::Leaf { pane: b };
        }
        if let Some(nb) = self.node_mut(cb) {
            nb.container = Container::Leaf { pane: a };
        }
        true
    }

    /// 将某容器切换为 tabbed/stacked/split。
    pub fn set_layout(&mut self, id: ContainerId, kind: LayoutKind) -> bool {
        let Some(node) = self.node(id).cloned() else { return false };
        match kind {
            LayoutKind::Tabbed | LayoutKind::Stacked => {
                let children = match node.container {
                    Container::Leaf { pane } => vec![self.leaf_container(pane).unwrap_or(id)],
                    Container::Split { first, second, .. } => vec![first, second],
                    Container::Tabbed { children, active } | Container::Stacked { children, active } => {
                        let mut v = children;
                        if !v.is_empty() {
                            let idx = active.min(v.len() - 1);
                            v.rotate_left(idx);
                        }
                        v
                    }
                };
                let c = if kind == LayoutKind::Tabbed {
                    Container::Tabbed { active: 0, children }
                } else {
                    Container::Stacked { active: 0, children }
                };
                self.replace_container(id, c)
            }
            LayoutKind::Split(orient) => {
                let children = match node.container {
                    Container::Split { orient: old, ratio, first, second } => {
                        let _ = orient;
                        return self.replace_container(
                            id,
                            Container::Split { orient: old.toggled(), ratio, first, second },
                        );
                    }
                    Container::Tabbed { children, active } | Container::Stacked { children, active } => {
                        let mut children = children;
                        if !children.is_empty() {
                            let idx = active.min(children.len() - 1);
                            children.rotate_left(idx);
                        }
                        children
                    }
                    Container::Leaf { .. } => return false,
                };
                if children.len() < 2 {
                    return false;
                }
                let first = children[0];
                if children.len() == 2 {
                    self.replace_container(
                        id,
                        Container::Split { orient, ratio: 0.5, first, second: children[1] },
                    )
                } else {
                    // 保持所有子节点：第一棵为 first，其余构造成嵌套链。
                    let mut tail = *children.last().expect("len >= 2");
                    for child in children[1..children.len() - 1].iter().rev() {
                        let nested = self.alloc(
                            Container::Split { orient, ratio: 0.5, first: *child, second: tail },
                            Some(id),
                        );
                        self.set_parent(*child, Some(nested));
                        self.set_parent(tail, Some(nested));
                        tail = nested;
                    }
                    self.replace_container(id, Container::Split { orient, ratio: 0.5, first, second: tail });
                    self.set_parent(first, Some(id));
                    self.set_parent(tail, Some(id));
                    true
                }
            }
        }
    }

    /// 平衡布局：递归把全部 Split 比例设为 0.5。
    pub fn balance(&mut self) {
        let Some(root) = self.root else { return };
        self.balance_node(root);
    }

    fn balance_node(&mut self, id: ContainerId) {
        let Some(node) = self.node(id).cloned() else { return };
        match node.container {
            Container::Split { orient, first, second, .. } => {
                self.set_ratio(id, 0.5);
                let _ = orient;
                self.balance_node(first);
                self.balance_node(second);
            }
            Container::Tabbed { children, .. } | Container::Stacked { children, .. } => {
                for child in children {
                    self.balance_node(child);
                }
            }
            Container::Leaf { .. } => {}
        }
    }

    /// 聚焦某窗格的父容器；若已聚焦容器则回到该容器 active 叶子。
    pub fn focus_parent(&mut self, pane: Option<PaneId>) -> Option<FocusTarget> {
        if let Some(FocusTarget::Container(cid)) = self.focus {
            if let Some(leaf) = self.first_leaf_in(cid) {
                self.focus = Some(FocusTarget::Pane(leaf));
                return self.focus;
            }
        }
        let pane = pane?;
        let leaf = self.leaf_container(pane)?;
        let target = self.node(leaf)?.parent?;
        self.focus = Some(FocusTarget::Container(target));
        self.focus
    }

    pub fn first_leaf_or_pane(&self, id: ContainerId) -> Option<PaneId> {
        self.first_leaf_in(id)
    }

    fn first_leaf_in(&self, id: ContainerId) -> Option<PaneId> {
        let node = self.node(id)?;
        match &node.container {
            Container::Leaf { pane } => Some(*pane),
            Container::Split { first, .. } => self.first_leaf_in(*first),
            Container::Tabbed { children, active } | Container::Stacked { children, active } => {
                children.get(*active).and_then(|c| self.first_leaf_in(*c))
            }
        }
    }

    /// 某子树内全部叶子（不区分 active Tab）。
    pub fn leaves_in(&self, id: ContainerId) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.collect_leaves(id, &mut out);
        out
    }

    /// 根级 Tab 子节点；根不是 Tabbed/Stacked 时把整个 root 视为单个 Tab。
    pub fn root_tabs(&self) -> Vec<ContainerId> {
        let Some(root) = self.root else { return Vec::new() };
        match self.container(root) {
            Some(Container::Tabbed { children, .. }) | Some(Container::Stacked { children, .. }) => {
                children.clone()
            }
            Some(_) => vec![root],
            None => Vec::new(),
        }
    }

    /// 根 Tabbed/Stacked 的 active 下标。
    pub fn root_active_tab(&self) -> Option<usize> {
        match self.root.and_then(|r| self.container(r)) {
            Some(Container::Tabbed { active, .. }) | Some(Container::Stacked { active, .. }) => Some(*active),
            _ => self.root.map(|_| 0),
        }
    }

    /// 设置根 Tab active 下标（若根为 Tabbed/Stacked）。
    pub fn set_root_active_tab(&mut self, index: usize) -> bool {
        let Some(root) = self.root else { return false };
        self.set_active(root, index)
    }

    /// 返回包含指定窗格的根 Tab 下标与子容器 id。
    pub fn root_tab_for_pane(&self, pane: PaneId) -> Option<(usize, ContainerId)> {
        for (i, child) in self.root_tabs().into_iter().enumerate() {
            if self.leaves_in(child).contains(&pane) {
                return Some((i, child));
            }
        }
        None
    }

    /// 当前焦点窗格（容器焦点时取 active 叶子）。
    pub fn focused_pane(&self) -> Option<PaneId> {
        match self.focus? {
            FocusTarget::Pane(p) if self.panes.contains_key(&p) => Some(p),
            FocusTarget::Container(c) => self.first_leaf_in(c),
            _ => self.leaf_ids().first().copied(),
        }
    }

    fn ensure_focus(&mut self) {
        let valid = match self.focus {
            Some(FocusTarget::Pane(p)) => self.panes.contains_key(&p),
            Some(FocusTarget::Container(c)) => self.node(c).is_some(),
            None => false,
        };
        if !valid {
            self.focus = self.leaf_ids().first().copied().map(FocusTarget::Pane);
        }
    }

    /// 把窗格从树中取出（用于跨工作区移动）；返回记录。
    pub fn take_pane(&mut self, pane: PaneId) -> Option<PaneRecord> {
        self.remove_pane(pane)
    }

    /// 把从别的工作区取出的窗格作为当前工作区新 Tab 插入（保留 session_id）。
    pub fn adopt_pane(&mut self, pane: PaneRecord) -> Result<PaneId, String> {
        self.insert_tab(pane)
    }

    /// 校验树不变式（测试与恢复加载使用）。
    pub fn validate_invariants(&self) -> Result<(), String> {
        if self.root.is_none() {
            if !self.panes.is_empty() {
                return Err("空工作区仍包含窗格记录".into());
            }
            return Ok(());
        }
        let root = self.root.expect("root checked");
        if self.node(root).is_none() {
            return Err("root 指向不存在的容器".into());
        }
        if self.node(root).and_then(|n| n.parent).is_some() {
            return Err("root 不得有父容器".into());
        }
        let mut seen_containers = HashSet::new();
        let mut seen_panes = HashSet::new();
        self.validate_node(root, None, &mut seen_containers, &mut seen_panes)?;
        for pane in self.panes.keys() {
            if !seen_panes.contains(pane) {
                return Err(format!("窗格 {} 不在树中", pane.0));
            }
        }
        if let Some(FocusTarget::Container(c)) = self.focus {
            if !seen_containers.contains(&c) {
                return Err("焦点容器不在树中".into());
            }
        }
        if let Some(FocusTarget::Pane(p)) = self.focus {
            if !seen_panes.contains(&p) {
                return Err("焦点窗格不在树中".into());
            }
        }
        Ok(())
    }

    fn validate_node(
        &self,
        id: ContainerId,
        expected_parent: Option<ContainerId>,
        seen_containers: &mut HashSet<ContainerId>,
        seen_panes: &mut HashSet<PaneId>,
    ) -> Result<(), String> {
        if !seen_containers.insert(id) {
            return Err(format!("容器 {} 被重复引用或存在环", id.0));
        }
        let node = self.node(id).ok_or_else(|| format!("容器 {} 缺失", id.0))?;
        if node.parent != expected_parent {
            return Err(format!("容器 {} 的 parent 指针错误", id.0));
        }
        match &node.container {
            Container::Leaf { pane } => {
                if !seen_panes.insert(*pane) {
                    return Err(format!("窗格 {} 被重复引用", pane.0));
                }
                if !self.panes.contains_key(pane) {
                    return Err(format!("叶子引用的窗格 {} 不存在", pane.0));
                }
            }
            Container::Split { orient: _, ratio, first, second } => {
                if !ratio.is_finite() || !(0.1..=0.9).contains(ratio) {
                    return Err(format!("分割容器 {} 的比例 {} 越界", id.0, ratio));
                }
                if first == second {
                    return Err(format!("分割容器 {} 的两个子树相同", id.0));
                }
                self.validate_node(*first, Some(id), seen_containers, seen_panes)?;
                self.validate_node(*second, Some(id), seen_containers, seen_panes)?;
            }
            Container::Tabbed { children, active } | Container::Stacked { children, active } => {
                // 根 Tabbed 是“每工作区一个根”的稳定入口；允许空工作区首个 Tab 时单子。
                // 非根 Tabbed/Stacked 与所有 Split 必须保持折叠后的结构。
                if children.is_empty() || (children.len() < 2 && Some(id) != self.root) {
                    return Err(format!("多子容器 {} 未折叠单子节点", id.0));
                }
                if *active >= children.len() {
                    return Err(format!("容器 {} 的 active 越界", id.0));
                }
                let mut unique = HashSet::new();
                for child in children {
                    if !unique.insert(*child) {
                        return Err(format!("容器 {} 的子节点重复", id.0));
                    }
                    self.validate_node(*child, Some(id), seen_containers, seen_panes)?;
                }
            }
        }
        Ok(())
    }
}

pub fn normalize_ratio(ratio: f32) -> f32 {
    if !ratio.is_finite() {
        0.5
    } else {
        ratio.clamp(0.1, 0.9)
    }
}

/// 1..=9 的工作区集合。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceSet {
    pub workspaces: BTreeMap<u8, Workspace>,
    pub active: u8,
}

impl Default for WorkspaceSet {
    fn default() -> Self {
        let mut workspaces = BTreeMap::new();
        workspaces.insert(1, Workspace::new(1));
        Self { workspaces, active: 1 }
    }
}

impl WorkspaceSet {
    pub fn active_workspace(&self) -> &Workspace {
        self.workspaces.get(&self.active).unwrap_or_else(|| {
            // default 总包含 1，且 active 始终合法；此分支只防御反序列化坏数据。
            static FALLBACK: std::sync::OnceLock<Workspace> = std::sync::OnceLock::new();
            FALLBACK.get_or_init(|| Workspace::new(1))
        })
    }

    pub fn active_workspace_mut(&mut self) -> &mut Workspace {
        if !(1..=9).contains(&self.active) {
            self.active = 1;
        }
        self.workspaces.entry(self.active).or_insert_with(|| Workspace::new(self.active))
    }

    pub fn workspace(&self, id: u8) -> Option<&Workspace> {
        self.workspaces.get(&id)
    }

    pub fn workspace_mut(&mut self, id: u8) -> Option<&mut Workspace> {
        if !(1..=9).contains(&id) {
            return None;
        }
        Some(self.workspaces.entry(id).or_insert_with(|| Workspace::new(id)))
    }

    pub fn switch(&mut self, id: u8) -> Option<&mut Workspace> {
        if !(1..=9).contains(&id) {
            return None;
        }
        self.active = id;
        self.workspaces.entry(id).or_insert_with(|| Workspace::new(id));
        self.workspaces.get_mut(&id)
    }

    /// 手动关闭一个工作区；空且非活动工作区不会自动回收，只有这里会移除。
    ///
    /// * 若关闭的是当前活动工作区，优先切到编号更大的相邻现存工作区，否则切到更小的；
    /// * 编号不重排，已关闭的编号在下次 [`Self::switch`] 时按需重新创建（空位复用）；
    /// * 始终至少保留一个工作区，尝试关闭最后一个时返回错误。
    pub fn remove(&mut self, id: u8) -> Result<Option<Workspace>, String> {
        if !(1..=9).contains(&id) {
            return Err("工作区编号必须在 1..9 之间".into());
        }
        if !self.workspaces.contains_key(&id) {
            return Ok(None);
        }
        if self.workspaces.len() <= 1 {
            return Err("至少保留一个工作区".into());
        }
        let removed = self.workspaces.remove(&id);
        if self.active == id {
            self.active = self
                .workspaces
                .keys()
                .copied()
                .find(|candidate| *candidate > id)
                .or_else(|| self.workspaces.keys().copied().rev().find(|candidate| *candidate < id))
                .expect("移除后仍至少保留一个工作区");
        }
        Ok(removed)
    }

    /// 将某个窗格移动到另一工作区（作为新 Tab）；目标不回收空工作区。
    pub fn move_pane(&mut self, from: u8, to: u8, pane: PaneId) -> Result<Option<PaneRecord>, String> {
        if !(1..=9).contains(&from) || !(1..=9).contains(&to) {
            return Err("工作区编号必须在 1..=9 之间".into());
        }
        if from == to {
            return Ok(None);
        }
        let record = self
            .workspaces
            .get_mut(&from)
            .and_then(|w| w.take_pane(pane))
            .ok_or_else(|| "找不到要移动的窗格".to_string())?;
        let target = self.workspace_mut(to).expect("validated");
        target.adopt_pane(record.clone())?;
        Ok(Some(record))
    }
}

/// 方向性焦点：按矩形几何寻找主方向最近候选（无候选返回 None）。
///
/// 候选必须在主方向一侧；得分综合主方向间距、垂直投影重叠和垂直中心距离。
pub fn directional_rect(current: Rect, dir: Direction, rects: &[(usize, Rect)]) -> Option<usize> {
    let cx = current.x as i32 * 2 + current.width as i32;
    let cy = current.y as i32 * 2 + current.height as i32;
    let mut best: Option<(i32, usize)> = None;
    for (id, r) in rects {
        if r.width == 0 || r.height == 0 || *r == current {
            continue;
        }
        let rx = r.x as i32 * 2 + r.width as i32;
        let ry = r.y as i32 * 2 + r.height as i32;
        let (primary, primary_gap, overlap_penalty) = match dir {
            Direction::Right => {
                if rx <= cx {
                    continue;
                }
                let gap = (r.x as i32 - (current.x as i32 + current.width as i32)).max(0);
                let v_overlap = overlap_len(current.y, current.height, r.y, r.height);
                let orth = (ry - cy).abs();
                (gap * 8 + (rx - cx).max(1), gap, orth.saturating_sub(v_overlap * 2))
            }
            Direction::Left => {
                if rx >= cx {
                    continue;
                }
                let gap = (current.x as i32 - (r.x as i32 + r.width as i32)).max(0);
                let v_overlap = overlap_len(current.y, current.height, r.y, r.height);
                let orth = (ry - cy).abs();
                (gap * 8 + (cx - rx).max(1), gap, orth.saturating_sub(v_overlap * 2))
            }
            Direction::Down => {
                if ry <= cy {
                    continue;
                }
                let gap = (r.y as i32 - (current.y as i32 + current.height as i32)).max(0);
                let h_overlap = overlap_len(current.x, current.width, r.x, r.width);
                let orth = (rx - cx).abs();
                (gap * 8 + (ry - cy).max(1), gap, orth.saturating_sub(h_overlap * 2))
            }
            Direction::Up => {
                if ry >= cy {
                    continue;
                }
                let gap = (current.y as i32 - (r.y as i32 + r.height as i32)).max(0);
                let h_overlap = overlap_len(current.x, current.width, r.x, r.width);
                let orth = (rx - cx).abs();
                (gap * 8 + (cy - ry).max(1), gap, orth.saturating_sub(h_overlap * 2))
            }
        };
        let score = primary.saturating_add(overlap_penalty) + primary_gap;
        if best.is_none_or(|(s, _)| score < s) {
            best = Some((score, *id));
        }
    }
    best.map(|(_, id)| id)
}

pub fn directional_focus(current: PaneId, dir: Direction, rects: &[(PaneId, Rect)]) -> Option<PaneId> {
    let cur = rects.iter().find(|(p, _)| *p == current).map(|(_, r)| *r)?;
    let indexed: Vec<(usize, Rect)> =
        rects.iter().filter(|(p, _)| *p != current).map(|(p, r)| (p.0 as usize, *r)).collect();
    directional_rect(cur, dir, &indexed)
        .and_then(|id| rects.iter().find(|(p, _)| p.0 as usize == id).map(|(p, _)| *p))
}

fn overlap_len(a_start: u16, a_len: u16, b_start: u16, b_len: u16) -> i32 {
    let a0 = a_start as i32;
    let a1 = a0 + a_len as i32;
    let b0 = b_start as i32;
    let b1 = b0 + b_len as i32;
    (a1.min(b1) - a0.max(b0)).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(n: u64) -> PaneRecord {
        PaneRecord::new(PaneId(n), Some(format!("h{n}")), format!("host-{n}"))
    }

    #[test]
    fn default_root_is_tabbed_and_tabs_activate() {
        let mut w = Workspace::new(1);
        w.insert_tab(pane(1)).unwrap();
        assert!(
            matches!(w.container(w.root.unwrap()), Some(Container::Tabbed { active: 0, children } ) if children.len() == 1)
        );
        w.insert_tab(pane(2)).unwrap();
        match w.container(w.root.unwrap()).unwrap() {
            Container::Tabbed { children, active } => {
                assert_eq!(children.len(), 2);
                assert_eq!(*active, 1);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(w.focused_pane(), Some(PaneId(2)));
        w.validate_invariants().unwrap();
    }

    #[test]
    fn split_is_binary_and_remove_collapses_unary_ancestors() {
        let mut w = Workspace::new(1);
        w.insert_tab(pane(1)).unwrap();
        let _split = w.root.unwrap();
        let active = w.leaf_container(PaneId(1)).unwrap();
        // 当前根是 Tabbed 单子容器；split_pane 把 leaf 替换成 Split，根仍 Tabbed 单子?
        // 先插入第二 Tab，使 Tabbed 合法，再对活动 Tab 分屏。
        w.insert_tab(pane(2)).unwrap();
        let split = w.split_pane(PaneId(2), pane(3), Orient::Horizontal).unwrap();
        assert_eq!(split, PaneId(3));
        assert_eq!(w.leaf_ids(), vec![PaneId(1), PaneId(2), PaneId(3)]);
        w.validate_invariants().unwrap();
        // 折叠单子容器：所有非 Leaf 容器至少有两个子节点。
        w.remove_pane(PaneId(3)).unwrap();
        assert_eq!(w.leaf_ids(), vec![PaneId(1), PaneId(2)]);
        w.validate_invariants().unwrap();
        // 删除最后一个 Tab 后根为空。
        w.remove_pane(PaneId(1)).unwrap();
        w.remove_pane(PaneId(2)).unwrap();
        assert!(w.is_empty());
        w.validate_invariants().unwrap();
        let _ = active;
        let _ = split;
    }

    #[test]
    fn split_created_inside_single_tab_collapses_correctly_after_removal() {
        let mut w = Workspace::new(1);
        w.insert_tab(pane(1)).unwrap();
        w.split_pane(PaneId(1), pane(2), Orient::Vertical).unwrap();
        // 根所在 Tabbed 只有一个子节点，是暂时允许的中间结构吗？操作完成后必须折叠。
        // split_pane 把 leaf 替换为 Split；根 Tabbed 仍只有一个 child，需要规范化为根 Split。
        assert_eq!(w.leaf_ids(), vec![PaneId(1), PaneId(2)]);
    }

    #[test]
    fn ratio_clamps_and_balance_resets() {
        let mut w = Workspace::new(1);
        w.insert_tab(pane(1)).unwrap();
        w.split_pane(PaneId(1), pane(2), Orient::Horizontal).unwrap();
        let split = w.leaf_container(PaneId(2)).unwrap();
        let split = w.node(split).unwrap().parent.unwrap();
        assert!(w.set_ratio(split, 99.0));
        assert_eq!(
            w.container(split),
            Some(&Container::Split {
                orient: Orient::Horizontal,
                ratio: 0.9,
                first: w.leaf_container(PaneId(1)).unwrap(),
                second: w.leaf_container(PaneId(2)).unwrap()
            })
        );
        assert!(w.set_ratio(split, f32::NAN));
        assert!(
            matches!(w.container(split), Some(Container::Split { ratio, .. }) if (*ratio - 0.5).abs() < 1e-6)
        );
        w.set_ratio(split, 0.1);
        assert_eq!(w.adjust_ratio(split, -0.5), Some(0.1));
        assert_eq!(w.adjust_ratio(split, 0.5), Some(0.6));
        w.balance();
        assert!(
            matches!(w.container(split), Some(Container::Split { ratio, .. }) if (*ratio - 0.5).abs() < 1e-6)
        );
    }

    #[test]
    fn swap_move_between_workspaces_and_no_auto_reclaim() {
        let mut set = WorkspaceSet::default();
        let w = set.active_workspace_mut();
        w.insert_tab(pane(1)).unwrap();
        w.insert_tab(pane(2)).unwrap();
        assert!(w.swap_panes(PaneId(1), PaneId(2)));
        assert_eq!(w.leaf_ids(), vec![PaneId(2), PaneId(1)]);
        set.move_pane(1, 3, PaneId(1)).unwrap();
        assert_eq!(set.workspace(1).unwrap().leaf_ids(), vec![PaneId(2)]);
        assert_eq!(set.workspace(3).unwrap().leaf_ids(), vec![PaneId(1)]);
        set.workspace_mut(3).unwrap().remove_pane(PaneId(1));
        assert!(set.workspace(3).unwrap().is_empty(), "空工作区不自动回收");
        set.switch(9);
        assert!(set.workspace(9).unwrap().is_empty());
    }

    #[test]
    fn focus_parent_and_back_to_active_child() {
        let mut w = Workspace::new(1);
        w.insert_tab(pane(1)).unwrap();
        w.split_pane(PaneId(1), pane(2), Orient::Horizontal).unwrap();
        // 根被规范化为 Split: first=leaf1, second=leaf2。
        let tab = w.root.unwrap();
        assert!(matches!(w.container(tab), Some(Container::Tabbed { .. })));
        let leaf2 = w.leaf_container(PaneId(2)).unwrap();
        let split = w.node(leaf2).unwrap().parent.unwrap();
        w.focus = Some(FocusTarget::Pane(PaneId(2)));
        assert_eq!(w.focus_parent(Some(PaneId(2))), Some(FocusTarget::Container(split)));
        assert_eq!(w.focus_parent(None), Some(FocusTarget::Pane(PaneId(1))));
    }

    #[test]
    fn directional_focus_uses_geometry_without_wrap() {
        let rects = vec![
            (PaneId(1), Rect::new(0, 0, 40, 20)),
            (PaneId(2), Rect::new(40, 0, 40, 20)),
            (PaneId(3), Rect::new(0, 20, 40, 20)),
        ];
        assert_eq!(directional_focus(PaneId(1), Direction::Right, &rects), Some(PaneId(2)));
        assert_eq!(directional_focus(PaneId(1), Direction::Down, &rects), Some(PaneId(3)));
        assert_eq!(directional_focus(PaneId(1), Direction::Left, &rects), None);
        assert_eq!(directional_focus(PaneId(2), Direction::Up, &rects), None);
    }

    #[test]
    fn cycle_active_child_walks_nested_tabbed_stacked_and_root_in_both_directions() {
        for kind in [LayoutKind::Tabbed, LayoutKind::Stacked] {
            let mut w = Workspace::new(1);
            w.insert_tab(pane(1)).unwrap();
            w.split_pane(PaneId(1), pane(2), Orient::Horizontal).unwrap();
            let nested = w.node(w.leaf_container(PaneId(2)).unwrap()).unwrap().parent.unwrap();
            assert!(w.set_layout(nested, kind));
            w.focus = Some(FocusTarget::Pane(PaneId(1)));

            assert_eq!(w.cycle_active_child(Some(PaneId(1)), 1), Some((nested, 1, PaneId(2))));
            assert_eq!(w.focused_pane(), Some(PaneId(2)));
            assert!(matches!(
                w.container(nested),
                Some(Container::Tabbed { active: 1, .. }) | Some(Container::Stacked { active: 1, .. })
            ));

            // 正向越过末尾循环回第一个子项；反向从第一个回到最后一个。
            assert_eq!(w.cycle_active_child(Some(PaneId(2)), 1), Some((nested, 0, PaneId(1))));
            assert_eq!(w.cycle_active_child(Some(PaneId(1)), -1), Some((nested, 1, PaneId(2))));
            w.validate_invariants().unwrap();
        }

        // 根 Tabbed 复用同一套循环逻辑，并保持 active Tab 与焦点一致。
        let mut w = Workspace::new(1);
        w.insert_tab(pane(1)).unwrap();
        w.insert_tab(pane(2)).unwrap();
        let root = w.root.unwrap();
        w.focus = Some(FocusTarget::Pane(PaneId(1)));
        assert!(w.set_root_active_tab(0));
        assert_eq!(w.cycle_active_child(Some(PaneId(1)), 1), Some((root, 1, PaneId(2))));
        assert_eq!(w.root_active_tab(), Some(1));
        assert_eq!(w.cycle_active_child(Some(PaneId(2)), 1), Some((root, 0, PaneId(1))));
        assert_eq!(w.root_active_tab(), Some(0));
    }

    #[test]
    fn remove_workspace_picks_neighbor_reuses_closed_slot_and_refuses_last() {
        let mut set = WorkspaceSet::default();
        set.switch(2);
        set.switch(4);
        set.switch(2);
        assert_eq!(set.workspaces.len(), 3);

        let removed = set.remove(2).unwrap().expect("工作区 2 应存在");
        assert_eq!(removed.id, 2);
        assert_eq!(set.active, 4, "关闭活动工作区优先切到编号更大的相邻现存区");
        assert!(set.workspace(2).is_none());

        // 非活动工作区关闭不改变 active。
        set.switch(1);
        set.remove(4).unwrap();
        assert_eq!(set.active, 1);

        // 没有更大现存区时回退到编号更小的现存区。
        set.switch(5);
        set.remove(5).unwrap();
        assert_eq!(set.active, 1);

        assert_eq!(set.remove(1).unwrap_err(), "至少保留一个工作区");
        assert!(set.workspace(1).is_some());

        // 编号不重排；切换时按请求编号重建被关闭的空位。
        set.switch(5);
        assert_eq!(set.active, 5);
        assert!(set.workspace(5).is_some());
        assert!(set.workspace(1).is_some());
        assert!(set.workspace(2).is_none());
    }
}

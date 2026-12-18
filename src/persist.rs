//! 工作区布局与可选回滚文本持久化。
//!
//! * `<config_root>/workspace.json` 使用版本号与 0600 原子写；
//! * 损坏内容先备份为 `workspace.json.bak`（0600），随后从空白工作区开始；
//! * 回滚文本默认关闭；启用时仅保存纯文本到 `scrollback/<pane-id>.txt`（0600，目录 0700）；
//! * 恢复时所有 Pane 均为 Disconnected 占位，不创建 `SessionRecord`/SSH 会话。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::config::AppConfig;
use crate::fsutil::{atomic_write_private, ensure_private_dir, with_config_write_lock};
use crate::workspace::{PaneId, WorkspaceSet};

pub const WORKSPACE_FILE_NAME: &str = "workspace.json";
pub const WORKSPACE_BACKUP_NAME: &str = "workspace.json.bak";
pub const SCROLLBACK_DIR_NAME: &str = "scrollback";
pub const WORKSPACE_VERSION: u32 = 1;
pub const WORKSPACE_DEBOUNCE_MS: u64 = 500;

/// `workspace.json` 内容（版本 1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceFile {
    pub version: u32,
    pub workspaces: WorkspaceSet,
    #[serde(default)]
    pub focused_pane: Option<PaneId>,
    #[serde(default)]
    pub zoomed_pane: Option<PaneId>,
    #[serde(default = "default_true")]
    pub sidebar_visible: bool,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: u16,
    #[serde(default)]
    pub sftp_visible: bool,
}

fn default_true() -> bool {
    true
}

fn default_sidebar_width() -> u16 {
    34
}

impl Default for WorkspaceFile {
    fn default() -> Self {
        Self {
            version: WORKSPACE_VERSION,
            workspaces: WorkspaceSet::default(),
            focused_pane: None,
            zoomed_pane: None,
            sidebar_visible: true,
            sidebar_width: default_sidebar_width(),
            sftp_visible: false,
        }
    }
}

/// `workspace.json` 读取结果。
#[derive(Debug, Clone, PartialEq)]
pub enum WorkspaceLoad {
    /// 文件不存在：空白启动。
    Missing,
    /// 有效工作区快照。
    Loaded(WorkspaceFile),
    /// 文件损坏/版本不支持：已备份为 `workspace.json.bak`，从空白开始。
    Invalid { backup: PathBuf, reason: String },
}

/// 从运行时 App 生成可序列化快照（清除会话绑定与内联历史，保留 host_id/cwd/树/焦点）。
pub fn snapshot_from_app(app: &App) -> WorkspaceFile {
    let mut workspaces = app.workspaces.clone();
    for (ws_id, ws) in &mut workspaces.workspaces {
        for (pane_id, pane) in &mut ws.panes {
            let runtime = app.workspaces.workspace(*ws_id).and_then(|w| w.panes.get(pane_id));
            let session_id = runtime.and_then(|p| p.session_id);
            if let Some(sid) = session_id {
                if let Some(rt) = app.sftp_runtimes.get(&sid) {
                    if !rt.cwd.is_empty() {
                        pane.cwd = Some(rt.cwd.clone());
                    }
                } else if let Some(cwd) = app.sftp_resume_cwd.get(&sid) {
                    if !cwd.is_empty() {
                        pane.cwd = Some(cwd.clone());
                    }
                }
            }
            pane.session_id = None;
            pane.restored_scrollback.clear();
            pane.title = match pane.host_id.as_deref().and_then(|id| app.hosts.iter().find(|h| h.id == id)) {
                Some(host) => host.display_name(),
                None => "未找到主机".to_string(),
            };
        }
    }
    let active_ws = workspaces.active_workspace();
    let focused = app
        .focused_pane
        .filter(|p| active_ws.panes.contains_key(p))
        .or_else(|| active_ws.focused_pane())
        .or_else(|| active_ws.leaf_ids().first().copied());
    WorkspaceFile {
        version: WORKSPACE_VERSION,
        workspaces,
        focused_pane: focused,
        zoomed_pane: app.zoomed_pane,
        sidebar_visible: app.sidebar_visible,
        sidebar_width: app.config.general.sidebar_width,
        sftp_visible: app.sftp_visible,
    }
}

fn workspace_path(root: &Path) -> PathBuf {
    root.join(WORKSPACE_FILE_NAME)
}

fn backup_path(root: &Path) -> PathBuf {
    root.join(WORKSPACE_BACKUP_NAME)
}

fn scrollback_path(root: &Path, pane: PaneId) -> PathBuf {
    root.join(SCROLLBACK_DIR_NAME).join(format!("{}.txt", pane.0))
}

fn valid_workspace_file(file: &WorkspaceFile) -> std::result::Result<(), String> {
    if file.version != WORKSPACE_VERSION {
        return Err(format!("不支持的工作区版本：{}", file.version));
    }
    if file.workspaces.workspaces.is_empty() {
        return Err("工作区集合为空".to_string());
    }
    if !(1..=9).contains(&file.workspaces.active) {
        return Err("活动工作区编号越界".to_string());
    }
    if !file.workspaces.workspaces.contains_key(&file.workspaces.active) {
        return Err("活动工作区不存在".to_string());
    }
    for (id, ws) in &file.workspaces.workspaces {
        if !(1..=9).contains(id) || ws.id != *id {
            return Err(format!("工作区 id 非法：{id}"));
        }
        ws.validate_invariants()?;
    }
    if file.sidebar_width == 0 {
        return Err("侧栏宽度为 0".to_string());
    }
    Ok(())
}

fn backup_invalid(root: &Path, bytes: &[u8], reason: impl Into<String>) -> Result<WorkspaceLoad> {
    let backup = backup_path(root);
    atomic_write_private(&backup, bytes)
        .with_context(|| format!("备份损坏的工作区文件失败: {}", backup.display()))?;
    let _ = std::fs::remove_file(workspace_path(root));
    Ok(WorkspaceLoad::Invalid { backup, reason: reason.into() })
}

/// 读取 `<root>/workspace.json`。损坏文件会备份为 `.bak` 后返回 [`WorkspaceLoad::Invalid`]。
pub fn load_workspace_file(root: &Path) -> Result<WorkspaceLoad> {
    let path = workspace_path(root);
    if !path.exists() {
        return Ok(WorkspaceLoad::Missing);
    }
    let bytes = std::fs::read(&path).with_context(|| format!("读取工作区文件失败: {}", path.display()))?;
    let parsed = match serde_json::from_slice::<WorkspaceFile>(&bytes) {
        Ok(file) => file,
        Err(e) => {
            return backup_invalid(root, &bytes, format!("工作区 JSON 解析失败：{e}"));
        }
    };
    if let Err(reason) = valid_workspace_file(&parsed) {
        return backup_invalid(root, &bytes, format!("工作区文件校验失败：{reason}"));
    }
    Ok(WorkspaceLoad::Loaded(parsed))
}

fn collect_scrollback_texts(app: &App, max_lines: usize) -> BTreeMap<PaneId, Vec<String>> {
    let mut out = BTreeMap::new();
    if max_lines == 0 {
        return out;
    }
    for ws in app.workspaces.workspaces.values() {
        for (pane_id, pane) in &ws.panes {
            if let Some(sid) = pane.session_id {
                if let Some(rec) = app.sessions.iter().find(|r| r.id == sid) {
                    let lines = rec.term.plain_text_tail(max_lines);
                    if !lines.is_empty() {
                        out.insert(*pane_id, lines);
                    }
                    continue;
                }
            }
            if !pane.restored_scrollback.is_empty() {
                let mut lines = pane.restored_scrollback.clone();
                if lines.len() > max_lines {
                    lines.drain(0..lines.len() - max_lines);
                }
                out.insert(*pane_id, lines);
            }
        }
    }
    out
}

fn cleanup_scrollback_dir(dir: &Path, keep: &BTreeSet<u64>, remove_all: bool) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).with_context(|| format!("读取回滚目录失败: {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".txt")) else {
            continue;
        };
        let Ok(id) = stem.parse::<u64>() else {
            continue;
        };
        if remove_all || !keep.contains(&id) {
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(())
}

/// 保存工作区快照与可选纯文本回滚。所有写入通过配置根目录写锁并原子替换。
pub fn save_workspace_state(app: &App, root: &Path) -> Result<()> {
    let snapshot = snapshot_from_app(app);
    let max_lines = app.config.general.persist_scrollback_lines;
    let texts = collect_scrollback_texts(app, max_lines);
    let bytes = serde_json::to_vec_pretty(&snapshot).context("序列化工作区失败")?;
    let root = root.to_path_buf();
    with_config_write_lock(&root, || {
        let sb_dir = root.join(SCROLLBACK_DIR_NAME);
        let keep: BTreeSet<u64> = texts.keys().map(|p| p.0).collect();
        if max_lines > 0 {
            ensure_private_dir(&sb_dir)?;
            for (pane, lines) in &texts {
                let mut body = lines.join("\n");
                body.push('\n');
                atomic_write_private(&scrollback_path(&root, *pane), body.as_bytes())?;
            }
            cleanup_scrollback_dir(&sb_dir, &keep, false)?;
        } else {
            cleanup_scrollback_dir(&sb_dir, &keep, true)?;
        }
        atomic_write_private(&workspace_path(&root), &bytes)
    })
}

fn read_scrollback_for_pane(root: &Path, pane: PaneId, max_lines: usize) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(scrollback_path(root, pane)) else {
        return Vec::new();
    };
    let mut lines: Vec<String> =
        text.lines().map(|line| line.trim_end_matches('\r').trim_end().to_string()).collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if lines.len() > max_lines {
        lines.drain(0..lines.len() - max_lines);
    }
    lines
}

/// 把快照恢复到 App：所有 Pane 均为待连接占位，不创建 SessionRecord。
///
/// 返回恢复的 Pane 数量。
pub fn restore_workspace_snapshot(app: &mut App, file: &WorkspaceFile, root: &Path) -> Result<usize, String> {
    valid_workspace_file(file)?;
    let mut workspaces = file.workspaces.clone();
    let max_lines = app.config.general.persist_scrollback_lines;
    let mut pane_count = 0usize;
    for ws in workspaces.workspaces.values_mut() {
        for (pane_id, pane) in &mut ws.panes {
            pane_count += 1;
            pane.session_id = None;
            pane.restored_scrollback = read_scrollback_for_pane(root, *pane_id, max_lines);
            pane.title = match pane.host_id.as_deref().and_then(|id| app.hosts.iter().find(|h| h.id == id)) {
                Some(host) => host.display_name(),
                None => "未找到主机".to_string(),
            };
        }
        ws.validate_invariants()?;
    }
    let active_ws = workspaces.active_workspace();
    let focused = file
        .focused_pane
        .filter(|pane| active_ws.panes.contains_key(pane))
        .or_else(|| active_ws.focused_pane())
        .or_else(|| active_ws.leaf_ids().first().copied());
    let next_pane_id = workspaces
        .workspaces
        .values()
        .flat_map(|w| w.panes.keys())
        .map(|p| p.0)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    app.workspaces = workspaces;
    app.sessions.clear();
    app.active = None;
    app.sftp_runtimes.clear();
    app.sftp_resume_cwd.clear();
    app.next_pane_id = next_pane_id.max(1);
    app.focused_pane = focused;
    if let Some(pane) = focused {
        if let Some(ws) = app.workspaces.workspaces.get_mut(&app.workspaces.active) {
            if let Some((tab_idx, _)) = ws.root_tab_for_pane(pane) {
                ws.set_root_active_tab(tab_idx);
            }
            ws.focus = Some(crate::workspace::FocusTarget::Pane(pane));
        }
    }
    app.zoomed_pane =
        file.zoomed_pane.filter(|pane| app.workspaces.active_workspace().panes.contains_key(pane));
    app.sidebar_visible = file.sidebar_visible;
    app.config.general.sidebar_width = file.sidebar_width.clamp(1, 200);
    app.sftp_visible = file.sftp_visible;
    app.mode = crate::app::Mode::Command;
    app.focus = crate::app::Focus::Terminal;
    app.force_redraw = true;
    Ok(pane_count)
}

/// 恢复后判断某台主机是否适合 `restore_auto_connect=true` 的“安全凭据”自动连接。
///
/// 密码认证不自动连接（需要用户确认）；仅无显式口令引用的公钥认证视为安全候选。
pub fn safe_for_restore_auto_connect(config: &AppConfig, host: &crate::config::HostConfig) -> bool {
    if host.auth != crate::config::AuthKind::Key {
        return false;
    }
    if host.private_key_path.as_deref().is_none_or(|p| p.trim().is_empty()) {
        return false;
    }
    if host.key_passphrase_ref.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        return false;
    }
    let _ = config;
    host.normalized_credential_refs().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Focus};
    use crate::config::{AppConfig, HostConfig};
    use crate::session::SessionState;
    use crate::workspace::PanePlacement;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn app_with_two_panes() -> App {
        let mut cfg = AppConfig::default();
        cfg.hosts.push(HostConfig::new("h1", "alpha", "10.0.0.1"));
        cfg.hosts.push(HostConfig::new("h2", "beta", "10.0.0.2"));
        let mut app = App::new(cfg, None);
        let id1 = app.create_session_record(app.hosts[0].clone());
        let p1 = app.pane_for_session(id1).unwrap();
        let id2 = app.create_session_record_with_placement(
            app.hosts[1].clone(),
            Some(PanePlacement::Split { target: p1, orient: crate::workspace::Orient::Horizontal }),
        );
        app.record_by_id_mut(id1).unwrap().state = SessionState::Disconnected;
        app.record_by_id_mut(id2).unwrap().state = SessionState::Connected;
        app.sftp_visible = true;
        app.sftp_runtimes.insert(id2, crate::app::SftpRuntime::for_test(id2, "/srv/app", Vec::new()));
        app
    }

    #[test]
    fn roundtrip_restores_placeholders_tree_focus_cwd_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_with_two_panes();
        save_workspace_state(&app, dir.path()).unwrap();
        let path = dir.path().join(WORKSPACE_FILE_NAME);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let loaded = load_workspace_file(dir.path()).unwrap();
        let WorkspaceLoad::Loaded(file) = loaded else { panic!("应加载有效工作区") };
        assert_eq!(file.version, WORKSPACE_VERSION);
        assert_eq!(file.focused_pane, app.focused_pane);
        assert_eq!(file.workspaces.active_workspace().leaf_ids().len(), 2);
        for pane in file.workspaces.active_workspace().panes.values() {
            assert_eq!(pane.session_id, None, "快照不得持久化会话绑定");
        }
        // 第二个 Pane 的 cwd 从运行时 SFTP 捕获。
        let cwd_pane = file
            .workspaces
            .active_workspace()
            .panes
            .values()
            .find(|p| p.cwd.as_deref() == Some("/srv/app"))
            .expect("应保存每 Pane cwd");
        assert_eq!(cwd_pane.host_id.as_deref(), Some("h2"));

        let restored_cfg = AppConfig { hosts: app.hosts.clone(), ..Default::default() };
        let mut restored = App::new(restored_cfg, None);
        let n = restore_workspace_snapshot(&mut restored, &file, dir.path()).unwrap();
        assert_eq!(n, 2);
        assert!(restored.sessions.is_empty(), "恢复不得创建 SSH 会话");
        assert_eq!(restored.focus, Focus::Terminal);
        assert_eq!(restored.focused_pane, app.focused_pane);
        assert!(restored.sftp_visible);
        assert_eq!(restored.active_workspace().panes.len(), 2);
        for pane in restored.active_workspace().panes.values() {
            assert_eq!(pane.session_id, None);
            assert!(pane.title == "alpha" || pane.title == "beta");
        }
        assert_eq!(restored.config.general.sidebar_width, app.config.general.sidebar_width);
        restored.active_workspace().validate_invariants().unwrap();
    }

    #[test]
    fn missing_host_restores_as_not_found_and_never_connects() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_with_two_panes();
        save_workspace_state(&app, dir.path()).unwrap();
        let WorkspaceLoad::Loaded(file) = load_workspace_file(dir.path()).unwrap() else { panic!() };
        let mut restored = App::new(AppConfig::default(), None);
        restore_workspace_snapshot(&mut restored, &file, dir.path()).unwrap();
        assert!(restored.sessions.is_empty());
        assert!(restored.active_workspace().panes.values().all(|p| p.title == "未找到主机"));
    }

    #[test]
    fn corrupt_file_is_backed_up_0600_and_starts_blank() {
        let dir = tempfile::tempdir().unwrap();
        let bad = b"{not-json";
        std::fs::write(dir.path().join(WORKSPACE_FILE_NAME), bad).unwrap();
        let loaded = load_workspace_file(dir.path()).unwrap();
        match loaded {
            WorkspaceLoad::Invalid { backup, reason } => {
                assert!(reason.contains("解析失败"), "{reason}");
                assert_eq!(backup, dir.path().join(WORKSPACE_BACKUP_NAME));
                assert_eq!(std::fs::read(&backup).unwrap(), bad);
                assert_eq!(std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);
                assert!(!dir.path().join(WORKSPACE_FILE_NAME).exists());
            }
            other => panic!("应判定损坏：{other:?}"),
        }
    }

    #[test]
    fn unsupported_version_is_backed_up() {
        let dir = tempfile::tempdir().unwrap();
        let raw = br#"{"version":99,"workspaces":{"workspaces":{},"active":1}}"#;
        std::fs::write(dir.path().join(WORKSPACE_FILE_NAME), raw).unwrap();
        let loaded = load_workspace_file(dir.path()).unwrap();
        assert!(matches!(loaded, WorkspaceLoad::Invalid { .. }));
    }

    #[test]
    fn scrollback_roundtrip_is_plain_text_0600_and_cleared_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();
        cfg.general.persist_scrollback_lines = 3;
        cfg.hosts.push(HostConfig::new("h1", "alpha", "10.0.0.1"));
        let mut app = App::new(cfg, None);
        let id = app.create_session_record(app.hosts[0].clone());
        let rec = app.record_by_id_mut(id).unwrap();
        rec.term.feed(b"one\r\ntwo\r\n\x1b[31mthree\x1b[0m\r\nfour\r\n");
        let pane = app.pane_for_session(id).unwrap();
        save_workspace_state(&app, dir.path()).unwrap();
        let file = dir.path().join(SCROLLBACK_DIR_NAME).join(format!("{}.txt", pane.0));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("two\nthree\nfour") || text.contains("three\nfour"), "{text:?}");
        assert!(!text.contains("\u{1b}"), "回滚文本不得包含 ANSI 转义：{text:?}");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(file.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);

        let WorkspaceLoad::Loaded(snapshot) = load_workspace_file(dir.path()).unwrap() else {
            panic!("snapshot")
        };
        let mut restored = App::new(
            AppConfig {
                general: crate::config::GeneralConfig { persist_scrollback_lines: 3, ..Default::default() },
                hosts: app.hosts.clone(),
                ..Default::default()
            },
            None,
        );
        restore_workspace_snapshot(&mut restored, &snapshot, dir.path()).unwrap();
        let restored_pane = restored.active_workspace().panes.get(&pane).unwrap();
        assert!(!restored_pane.restored_scrollback.is_empty());
        assert!(!restored_pane.restored_scrollback.iter().any(|l| l.contains('\u{1b}')));
        assert_eq!(restored.sessions.len(), 0);

        // persist_scrollback_lines=0 时清除旧回滚文件。
        restored.config.general.persist_scrollback_lines = 0;
        save_workspace_state(&restored, dir.path()).unwrap();
        assert!(!file.exists(), "关闭回滚保存后不应保留旧明文文件");
    }

    #[test]
    fn safe_auto_connect_only_allows_unencrypted_key_without_bound_passphrase_ref() {
        let mut cfg = AppConfig::default();
        let mut key = HostConfig::new("k", "key", "10.0.0.1");
        key.auth = crate::config::AuthKind::Key;
        key.private_key_path = Some("/tmp/key".into());
        assert!(safe_for_restore_auto_connect(&cfg, &key));
        key.key_passphrase_ref = Some("cred".into());
        assert!(!safe_for_restore_auto_connect(&cfg, &key));
        key.key_passphrase_ref = None;
        key.auth = crate::config::AuthKind::Password;
        assert!(!safe_for_restore_auto_connect(&cfg, &key));
        cfg.hosts.push(key);
    }
    #[test]
    fn missing_host_placeholder_replaces_host_via_picker_and_connects_same_pane() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::default();
        let mut h = HostConfig::new("h1", "alpha", "10.0.0.1");
        h.username = "root".into();
        cfg.hosts.push(h);
        let mut orig = App::new(cfg, None);
        orig.create_session_record(orig.hosts[0].clone());
        save_workspace_state(&orig, dir.path()).unwrap();
        let WorkspaceLoad::Loaded(snapshot) = load_workspace_file(dir.path()).unwrap() else { panic!() };

        let mut restored_cfg = AppConfig::default();
        let mut replacement = HostConfig::new("new-host", "new", "10.0.0.2");
        replacement.username = "root".into();
        restored_cfg.hosts.push(replacement);
        let mut app = App::new(restored_cfg, None);
        restore_workspace_snapshot(&mut app, &snapshot, dir.path()).unwrap();
        let pane = app.focused_pane.unwrap();
        assert_eq!(app.active_workspace().panes[&pane].host_id.as_deref(), Some("h1"));
        assert_eq!(app.active_workspace().panes[&pane].title, "未找到主机");
        assert!(
            app.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('R'),
                crossterm::event::KeyModifiers::NONE
            ))
            .is_empty(),
            "缺失主机按 R 应打开选择器而非直接连接"
        );
        let Some(crate::app::Modal::HostPicker(picker)) = app.modal.take() else { panic!() };
        assert_eq!(picker.placement, PanePlacement::ReplacePlaceholder(pane));
        let actions = app.confirm_host_picker(picker, 0);
        assert!(
            matches!(actions.as_slice(), [crate::app::Action::Connect { host_id, .. }] if host_id == "new-host")
        );
        let placement = app.pending_connect_placement.take();
        let sid = app.create_session_record_with_placement(app.hosts[0].clone(), placement);
        assert_eq!(app.active_workspace().panes.len(), 1, "替换占位不得新增 Pane");
        assert_eq!(app.active_workspace().panes[&pane].host_id.as_deref(), Some("new-host"));
        assert_eq!(app.active_workspace().panes[&pane].session_id, Some(sid));
    }
}

//! The Linux front end: the same GPUI interface stack as the Windows app, over the
//! cross-platform half of `rf-win` (`listing`, `drives`, trash / xdg-open / terminal,
//! `rf-archive`) and `rf-core`.
//!
//! The Windows-only parts of the application (the shell/dock host, the Open/Save dialog
//! DLL, Velopack updates, UAC helpers and the `gpui_windows` extras) stay behind
//! `#[cfg(windows)]`; this window is what `rf-app` opens everywhere else.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{ActiveTheme, Icon, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, IntoElement, InteractiveElement,
    KeyDownEvent, ParentElement, Render, Styled, Window, WindowBounds, WindowOptions,
    div, hsla, point, px, size,
};
use rf_archive::ArchiveEntry;
use rf_core::sort::SortSpec;
use rf_core::{Entry, EntryKind, attrs};
use rf_win::drives::Drive;

/// What the window shows: one folder, the places beside it and the way it was reached.
struct Panel {
    dir: PathBuf,
    entries: Vec<Entry>,
    selected: Option<usize>,
    history: Vec<PathBuf>,
    history_at: usize,
    filter: String,
    archive: Option<ArchiveView>,
    loading: bool,
    status: Option<String>,
    load_seq: u64,
}

/// An archive opened in a panel: its members, and the virtual folder being looked at.
struct ArchiveView {
    path: PathBuf,
    entries: Vec<ArchiveEntry>,
    prefix: String,
}

impl Panel {
    fn new(dir: PathBuf) -> Self {
        Self {
            history: vec![dir.clone()],
            history_at: 0,
            dir,
            entries: Vec::new(),
            selected: None,
            filter: String::new(),
            archive: None,
            loading: false,
            status: None,
            load_seq: 0,
        }
    }

    fn visible(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| needle.is_empty() || e.shown().to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect()
    }

    fn selected_entry(&self) -> Option<&Entry> {
        self.selected.and_then(|i| self.entries.get(i))
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        if self.archive.is_some() {
            return Vec::new();
        }
        self.selected_entry()
            .map(|e| vec![self.dir.join(&*e.name)])
            .unwrap_or_default()
    }

    fn sort_entries(&mut self) {
        let spec = SortSpec::default();
        self.entries.sort_by(|a, b| spec.compare(a, b));
    }

    fn enter_archive(&mut self, path: PathBuf, entries: Vec<ArchiveEntry>) {
        self.archive = Some(ArchiveView { path, entries, prefix: String::new() });
        self.rebuild_archive_entries();
    }

    fn rebuild_archive_entries(&mut self) {
        let Some(archive) = &self.archive else { return };
        let prefix = archive.prefix.clone();
        let mut entries: Vec<Entry> = Vec::new();
        for item in &archive.entries {
            let path = item.path.trim_start_matches("./");
            let rest = if prefix.is_empty() {
                path
            } else {
                let Some(rest) = path.strip_prefix(&prefix) else { continue };
                rest
            };
            let rest = rest.trim_start_matches('/');
            if rest.is_empty() {
                continue;
            }
            // A zip made without explicit directory entries still has folders: the first
            // segment of `a/b/c.txt` is one, and the rest of the path gives its children.
            let mut parts = rest.split('/');
            let name = parts.next().unwrap_or(rest);
            if name.is_empty() {
                continue;
            }
            let nested = parts.next().is_some();
            let is_dir = item.is_dir || nested || rest.ends_with('/');
            if entries.iter().any(|e| e.name.as_ref() == name) {
                continue;
            }
            let kind = if is_dir { EntryKind::Dir } else { EntryKind::File };
            let size = if is_dir { 0 } else { item.size };
            let mut entry = Entry::new(
                name,
                kind,
                size,
                item.modified_ms,
                0,
                if is_dir { attrs::DIRECTORY } else { 0 },
            );
            entry.link = false;
            entries.push(entry);
        }
        self.entries = entries;
        self.sort_entries();
        self.selected = None;
    }

    fn archive_parent(&mut self) -> bool {
        let Some(archive) = &mut self.archive else { return false };
        let trimmed = archive.prefix.trim_end_matches('/');
        let Some(pos) = trimmed.rfind('/') else {
            archive.prefix.clear();
            self.rebuild_archive_entries();
            return true;
        };
        archive.prefix = format!("{}/", &trimmed[..pos]);
        self.rebuild_archive_entries();
        true
    }
}

struct Tab {
    panels: [Panel; 2],
    active: usize,
}

impl Tab {
    fn new(first: PathBuf, second: PathBuf) -> Self {
        Self { panels: [Panel::new(first), Panel::new(second)], active: 0 }
    }
}

#[derive(Clone)]
struct Clipboard {
    cut: bool,
    paths: Vec<PathBuf>,
}

enum Overlay {
    Rename { input: Entity<InputState>, target: PathBuf },
    NewFolder { input: Entity<InputState> },
    ConfirmDelete { paths: Vec<PathBuf> },
}

#[derive(Clone)]
struct Job {
    label: String,
    done: u64,
    total: u64,
}

enum TransferUpdate {
    Tick { done: u64, total: u64, current: String },
    Done(Result<(), String>),
}

/// What the window shows: the tabs, the (optional) second panel, the clipboard and the
/// dialog that is open over it.
pub struct Browser {
    tabs: Vec<Tab>,
    active_tab: usize,
    dual: bool,
    clipboard: Option<Clipboard>,
    places: Vec<(String, PathBuf)>,
    drives: Vec<Drive>,
    overlay: Option<Overlay>,
    status: Option<String>,
    job: Option<Job>,
    focus: FocusHandle,
}

impl Browser {
    fn new(start: PathBuf, cx: &mut Context<Self>) -> Self {
        let start = if start.is_dir() {
            start
        } else {
            start.parent().map(Path::to_path_buf).unwrap_or_else(home)
        };
        let places = rf_win::known::known_folders()
            .into_iter()
            .map(|(kind, path)| (kind.title().to_string(), path))
            .collect();
        let drives = rf_win::platform::get_drives_and_mounts();
        let focus = cx.focus_handle();
        let mut me = Self {
            tabs: vec![Tab::new(start, home())],
            active_tab: 0,
            dual: false,
            clipboard: None,
            places,
            drives,
            overlay: None,
            status: None,
            job: None,
            focus,
        };
        me.load_panel(0, 0, cx);
        me
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    fn active_panel(&self) -> &Panel {
        &self.tab().panels[self.tab().active]
    }

    fn active_panel_mut(&mut self) -> &mut Panel {
        let active = self.tabs[self.active_tab].active;
        &mut self.tabs[self.active_tab].panels[active]
    }

    fn other_panel(&self) -> &Panel {
        &self.tab().panels[1 - self.tab().active]
    }

    fn activate_panel(&mut self, tab: usize, panel: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get_mut(tab) {
            t.active = panel;
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Reads the folder off the interface thread, then swaps the list in one step: a
    /// slow or unreachable mount never holds the window.
    fn load_panel(&mut self, tab: usize, panel: usize, cx: &mut Context<Self>) {
        let Some(t) = self.tabs.get_mut(tab) else { return };
        let Some(p) = t.panels.get_mut(panel) else { return };
        p.load_seq = p.load_seq.wrapping_add(1);
        let seq = p.load_seq;
        let dir = p.dir.clone();
        p.loading = true;
        p.selected = None;
        p.archive = None;
        p.status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (entries, error) = cx
                .background_executor()
                .spawn(async move {
                    let mut entries = Vec::new();
                    let result = rf_win::listing::list_dir(&dir, 4096, &|| false, &mut |mut batch| {
                        entries.append(&mut batch);
                    });
                    (entries, result.err().map(|e| e.to_string()))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(t) = this.tabs.get_mut(tab) else { return };
                let Some(p) = t.panels.get_mut(panel) else { return };
                if p.load_seq != seq {
                    return;
                }
                if let Some(error) = error {
                    p.status = Some(error);
                    p.entries.clear();
                } else {
                    p.entries = entries;
                    p.sort_entries();
                }
                p.loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn go(&mut self, tab: usize, panel: usize, path: PathBuf, cx: &mut Context<Self>) {
        if !path.is_dir() {
            self.open_path(path);
            return;
        }
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        while p.history.len() > p.history_at + 1 {
            p.history.pop();
        }
        if p.history.last() != Some(&path) {
            p.history.push(path.clone());
            p.history_at = p.history.len() - 1;
        }
        p.dir = path;
        p.filter.clear();
        self.load_panel(tab, panel, cx);
    }

    fn back(&mut self, tab: usize, panel: usize, cx: &mut Context<Self>) {
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        if p.archive.is_some() {
            if p.archive.as_ref().is_some_and(|a| !a.prefix.is_empty()) {
                p.archive_parent();
                cx.notify();
            } else {
                p.archive = None;
                let dir = p.dir.clone();
                p.dir = dir;
                self.load_panel(tab, panel, cx);
            }
            return;
        }
        if p.history_at > 0 {
            p.history_at -= 1;
            p.dir = p.history[p.history_at].clone();
            p.filter.clear();
            self.load_panel(tab, panel, cx);
        }
    }

    fn forward(&mut self, tab: usize, panel: usize, cx: &mut Context<Self>) {
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        if p.archive.is_some() {
            return;
        }
        if p.history_at + 1 < p.history.len() {
            p.history_at += 1;
            p.dir = p.history[p.history_at].clone();
            p.filter.clear();
            self.load_panel(tab, panel, cx);
        }
    }

    fn up(&mut self, tab: usize, panel: usize, cx: &mut Context<Self>) {
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        if p.archive.is_some() {
            if p.archive.as_ref().is_some_and(|a| !a.prefix.is_empty()) {
                p.archive_parent();
                cx.notify();
            } else {
                p.archive = None;
                self.load_panel(tab, panel, cx);
            }
            return;
        }
        if let Some(parent) = p.dir.parent() {
            let parent = parent.to_path_buf();
            self.go(tab, panel, parent, cx);
        }
    }

    fn open_index(&mut self, tab: usize, panel: usize, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        let Some(entry) = p.entries.get(index).cloned() else { return };
        if p.archive.is_some() {
            if entry.is_dir() {
                let Some(archive) = &mut p.archive else { return };
                let base = archive.prefix.clone();
                archive.prefix = format!("{}{}/", base, entry.name);
                p.rebuild_archive_entries();
                cx.notify();
            }
            return;
        }
        let path = p.dir.join(&*entry.name);
        if entry.is_dir() {
            self.go(tab, panel, path, cx);
        } else if rf_archive::is_supported(&path) {
            self.open_archive(tab, panel, path, cx);
        } else {
            self.open_path(path);
        }
        let _ = window;
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tab, panel) = (self.active_tab, self.tab().active);
        if let Some(index) = self.active_panel().selected {
            self.open_index(tab, panel, index, window, cx);
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        if let Err(e) = rf_win::platform::open_file_default(&path) {
            self.status = Some(e.to_string());
        }
    }

    fn open_archive(&mut self, tab: usize, panel: usize, path: PathBuf, cx: &mut Context<Self>) {
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        p.load_seq = p.load_seq.wrapping_add(1);
        let seq = p.load_seq;
        p.loading = true;
        p.status = Some("Reading archive…".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let archive_path = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { rf_archive::list(&archive_path).map_err(|e| format!("{e:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(p) = this.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
                if p.load_seq != seq {
                    return;
                }
                p.loading = false;
                match result {
                    Ok(entries) => {
                        p.status = None;
                        p.enter_archive(path, entries);
                    }
                    Err(error) => p.status = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn extract_archive(&mut self, cx: &mut Context<Self>) {
        let (tab, panel) = (self.active_tab, self.tab().active);
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        let Some(archive) = &p.archive else {
            self.status = Some("No archive is open".to_string());
            cx.notify();
            return;
        };
        let source = archive.path.clone();
        let dest = p.dir.clone();
        p.status = Some("Extracting…".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    rf_archive::extract(&source, &dest, &mut |_| {}, &|| false)
                        .map(|s| s.files)
                        .map_err(|e| format!("{e:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(files) => this.status = Some(format!("Extracted {files} file(s)")),
                    Err(error) => this.status = Some(error),
                }
                this.load_panel(tab, panel, cx);
            });
        })
        .detach();
    }

    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        let panel = self.active_panel();
        let visible = panel.visible();
        if visible.is_empty() {
            return;
        }
        let pos = panel.selected.and_then(|sel| visible.iter().position(|&i| i == sel));
        let next = match pos {
            Some(p) => (p as isize + step).clamp(0, visible.len() as isize - 1) as usize,
            None if step < 0 => visible.len() - 1,
            None => 0,
        };
        let index = visible[next];
        self.active_panel_mut().selected = Some(index);
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.drives = rf_win::platform::get_drives_and_mounts();
        let (tab, panel) = (self.active_tab, self.tab().active);
        self.load_panel(tab, panel, cx);
    }

    fn new_tab(&mut self, cx: &mut Context<Self>) {
        let dir = self.active_panel().dir.clone();
        self.tabs.push(Tab::new(dir, home()));
        self.active_tab = self.tabs.len() - 1;
        let tab = self.active_tab;
        self.load_panel(tab, 0, cx);
        cx.notify();
    }

    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        self.tabs.remove(index);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        cx.notify();
    }

    fn next_tab(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 {
            return;
        }
        if backwards {
            self.active_tab = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
        } else {
            self.active_tab = (self.active_tab + 1) % self.tabs.len();
        }
        cx.notify();
    }

    fn toggle_dual(&mut self, cx: &mut Context<Self>) {
        self.dual = !self.dual;
        if !self.dual {
            self.tab_mut().active = 0;
        } else {
            let second_empty = self.tab().panels[1].entries.is_empty();
            if second_empty {
                let tab = self.active_tab;
                self.load_panel(tab, 1, cx);
            }
        }
        cx.notify();
    }

    fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        if self.active_panel().archive.is_some() {
            self.status = Some("Copying out of an archive is not supported yet".to_string());
            cx.notify();
            return;
        }
        let paths = self.active_panel().selected_paths();
        if paths.is_empty() {
            return;
        }
        self.clipboard = Some(Clipboard { cut, paths });
        self.status = Some(if cut { "Cut".to_string() } else { "Copied".to_string() });
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(clipboard) = self.clipboard.clone() else { return };
        if self.active_panel().archive.is_some() {
            self.status = Some("Cannot paste into an archive".to_string());
            cx.notify();
            return;
        }
        let dest = self.active_panel().dir.clone();
        self.transfer(clipboard.cut, clipboard.paths, dest, cx);
        if clipboard.cut {
            self.clipboard = None;
        }
    }

    fn transfer_to_other(&mut self, cut: bool, cx: &mut Context<Self>) {
        if !self.dual {
            self.toggle_dual(cx);
        }
        let sources = self.active_panel().selected_paths();
        if sources.is_empty() {
            return;
        }
        let dest = self.other_panel().dir.clone();
        let from_archive = self.active_panel().archive.is_some();
        if from_archive {
            self.status = Some("Copying out of an archive is not supported yet".to_string());
            cx.notify();
            return;
        }
        self.transfer(cut, sources, dest, cx);
    }

    fn transfer(&mut self, cut: bool, sources: Vec<PathBuf>, dest: PathBuf, cx: &mut Context<Self>) {
        self.job = Some(Job {
            label: if cut { "Moving".to_string() } else { "Copying".to_string() },
            done: 0,
            total: 0,
        });
        cx.notify();
        let (tx, rx) = unbounded::<TransferUpdate>();
        let (tab, source_panel, dest_panel) = if self.dual {
            (self.active_tab, self.tab().active, 1 - self.tab().active)
        } else {
            (self.active_tab, self.tab().active, self.tab().active)
        };
        cx.spawn(async move |this, cx| {
            let work = cx.background_executor().spawn(async move {
                transfer_worker(cut, sources, dest, tx);
            });
            let mut rx: UnboundedReceiver<TransferUpdate> = rx;
            use futures::StreamExt;
            while let Some(update) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    match update {
                        TransferUpdate::Tick { done, total, current } => {
                            let verb = if cut { "Moving" } else { "Copying" };
                            let label = if current.is_empty() {
                                verb.to_string()
                            } else {
                                format!("{verb} {current}")
                            };
                            this.job = Some(Job { label, done, total });
                        }
                        TransferUpdate::Done(Ok(())) => {
                            this.job = None;
                            this.status = Some(if cut { "Move finished".to_string() } else { "Copy finished".to_string() });
                        }
                        TransferUpdate::Done(Err(error)) => {
                            this.job = None;
                            this.status = Some(error);
                        }
                    }
                    cx.notify();
                });
            }
            let _ = work.await;
            let _ = this.update(cx, |this, cx| {
                this.load_panel(tab, source_panel, cx);
                if dest_panel != source_panel {
                    this.load_panel(tab, dest_panel, cx);
                }
            });
        })
        .detach();
    }

    fn trash_selected(&mut self, cx: &mut Context<Self>) {
        let paths = self.active_panel().selected_paths();
        if paths.is_empty() {
            return;
        }
        let (tab, panel) = (self.active_tab, self.tab().active);
        self.status = Some("Moving to Trash…".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { rf_win::platform::trash_files(&paths).map_err(|e| format!("{e:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = Some(match result {
                    Ok(()) => "Moved to Trash".to_string(),
                    Err(error) => error,
                });
                this.load_panel(tab, panel, cx);
            });
        })
        .detach();
    }

    fn ask_permanent_delete(&mut self, cx: &mut Context<Self>) {
        let paths = self.active_panel().selected_paths();
        if paths.is_empty() {
            return;
        }
        self.overlay = Some(Overlay::ConfirmDelete { paths });
        cx.notify();
    }

    fn open_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_panel().archive.is_some() {
            return;
        }
        let Some(entry) = self.active_panel().selected_entry() else { return };
        let name = entry.shown().to_string();
        let target = self.active_panel().dir.join(&*entry.name);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.confirm_overlay(window, cx);
            }
        });
        sub.detach();
        self.overlay = Some(Overlay::Rename { input, target });
        cx.notify();
    }

    fn open_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_panel().archive.is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value("New Folder"));
        input.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.confirm_overlay(window, cx);
            }
        });
        sub.detach();
        self.overlay = Some(Overlay::NewFolder { input });
        cx.notify();
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn confirm_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overlay) = self.overlay.take() else { return };
        let (tab, panel) = (self.active_tab, self.tab().active);
        match overlay {
            Overlay::Rename { input, target } => {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() || name.contains('/') || name.contains('\\') {
                    self.status = Some("A name cannot be empty or contain slashes".to_string());
                } else {
                    self.status = Some("Renaming…".to_string());
                    cx.spawn(async move |this, cx| {
                        let new = target.with_file_name(&name);
                        let result = cx
                            .background_executor()
                            .spawn(async move {
                                if new != target && new.exists() {
                                    return Err(format!("{name} already exists"));
                                }
                                fs::rename(&target, &new)
                                    .map_err(|e| format!("Rename failed: {e}"))
                            })
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            match result {
                                Ok(()) => {
                                    this.status = None;
                                    this.load_panel(tab, panel, cx);
                                }
                                Err(error) => {
                                    this.status = Some(error);
                                    cx.notify();
                                }
                            }
                        });
                    })
                    .detach();
                }
            }
            Overlay::NewFolder { input } => {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() || name.contains('/') || name.contains('\\') {
                    self.status = Some("A folder name cannot be empty or contain slashes".to_string());
                } else {
                    let dir = self.active_panel().dir.clone();
                    self.status = Some("Creating folder…".to_string());
                    cx.spawn(async move |this, cx| {
                        let result = cx
                            .background_executor()
                            .spawn(async move {
                                let target = unique_target(&dir, &name);
                                fs::create_dir(&target)
                                    .map_err(|e| format!("New folder failed: {e}"))
                            })
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            match result {
                                Ok(()) => {
                                    this.status = None;
                                    this.load_panel(tab, panel, cx);
                                }
                                Err(error) => {
                                    this.status = Some(error);
                                    cx.notify();
                                }
                            }
                        });
                    })
                    .detach();
                }
            }
            Overlay::ConfirmDelete { paths } => {
                self.status = Some("Deleting…".to_string());
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            for path in &paths {
                                remove_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
                            }
                            Ok::<(), String>(())
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.status = Some(match result {
                            Ok(()) => "Deleted".to_string(),
                            Err(error) => error,
                        });
                        this.load_panel(tab, panel, cx);
                    });
                })
                .detach();
            }
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let dir = self.active_panel().dir.clone();
        self.status = Some("Opening terminal…".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { rf_win::platform::reveal_in_terminal(&dir).map_err(|e| format!("{e:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(()) => None,
                    Err(error) => Some(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn append_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        let panel = self.active_panel_mut();
        panel.filter.push_str(text);
        panel.selected = None;
        cx.notify();
    }

    fn pop_filter(&mut self, cx: &mut Context<Self>) -> bool {
        let panel = self.active_panel_mut();
        if panel.filter.pop().is_some() {
            panel.selected = None;
            cx.notify();
            true
        } else {
            false
        }
    }

    fn clear_filter(&mut self, cx: &mut Context<Self>) {
        let panel = self.active_panel_mut();
        panel.filter.clear();
        panel.selected = None;
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;

        if self.overlay.is_some() {
            match key {
                "escape" => self.close_overlay(window, cx),
                "enter" => self.confirm_overlay(window, cx),
                _ => {}
            }
            return;
        }

        if mods.control {
            match key {
                "n" if mods.shift => self.open_new_folder(window, cx),
                "t" if mods.shift => self.open_terminal(cx),
                "t" => self.new_tab(cx),
                "w" => self.close_tab(self.active_tab, cx),
                "tab" => self.next_tab(mods.shift, cx),
                "c" => self.copy_selection(false, cx),
                "x" => self.copy_selection(true, cx),
                "v" => self.paste(cx),
                "f" => {
                    self.status = Some("Type to filter the list; Escape clears it".to_string());
                    cx.notify();
                }
                "r" => self.refresh(cx),
                _ => {}
            }
            return;
        }
        if mods.alt || mods.platform {
            return;
        }

        let (tab, panel) = (self.active_tab, self.tab().active);
        match key {
            "delete" => {
                if mods.shift {
                    self.ask_permanent_delete(cx);
                } else {
                    self.trash_selected(cx);
                }
            }
            "f2" => self.open_rename(window, cx),
            "f3" => self.toggle_dual(cx),
            "f4" => self.open_terminal(cx),
            "f5" => self.transfer_to_other(false, cx),
            "f6" => self.transfer_to_other(true, cx),
            "f7" => self.extract_archive(cx),
            "down" => self.move_selection(1, cx),
            "up" => self.move_selection(-1, cx),
            "enter" => self.open_selected(window, cx),
            "backspace" => {
                if !self.pop_filter(cx) {
                    self.up(tab, panel, cx);
                }
            }
            "left" => self.back(tab, panel, cx),
            "right" => self.forward(tab, panel, cx),
            "home" => self.go(tab, panel, home(), cx),
            "/" | "slash" => {
                self.clear_filter(cx);
                self.status = Some("Type to filter the list; Escape clears it".to_string());
            }
            "escape" => {
                let panel_state = self.active_panel_mut();
                if !panel_state.filter.is_empty() {
                    self.clear_filter(cx);
                } else if panel_state.archive.is_some() {
                    self.back(tab, panel, cx);
                } else {
                    self.status = None;
                    cx.notify();
                }
            }
            "space" => self.append_filter(" ", cx),
            _ if key.chars().count() == 1 => self.append_filter(key, cx),
            _ => {}
        }
    }

    /// The places and mounted devices beside the panels, the way the Windows window has
    /// them. A click goes there in the panel that has the focus.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (fg, muted, border, accent, hover, selection, subtle) = {
            let theme = cx.theme();
            (
                theme.foreground,
                theme.muted_foreground,
                theme.border,
                theme.accent,
                theme.button_hover,
                theme.selection,
                theme.button,
            )
        };
        let tab = self.active_tab;
        let panel = self.tab().active;
        let current = &self.active_panel().dir;

        let mut children: Vec<AnyElement> = Vec::new();
        children.push(
            div()
                .px_3()
                .pt_3()
                .pb_1()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(muted)
                .child("Places")
                .into_any_element(),
        );
        for (index, (name, path)) in self.places.iter().enumerate() {
            let here = path == current;
            let target = path.clone();
            children.push(
                h_flex()
                    .id(("place", index))
                    .mx_1()
                    .h(px(29.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_sm()
                    .text_color(if here { fg } else { muted })
                    .when(here, |d| d.bg(selection))
                    .hover(move |s| s.bg(hover))
                    .child(Icon::new(IconName::Folder).size(px(14.)).text_color(accent))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(name.clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.go(tab, panel, target.clone(), cx)))
                    .into_any_element(),
            );
        }
        children.push(
            div()
                .px_3()
                .pt_3()
                .pb_1()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(muted)
                .child("Devices")
                .into_any_element(),
        );
        for (index, drive) in self.drives.iter().enumerate() {
            let here = drive.root == *current;
            let target = drive.root.clone();
            let icon = match drive.kind {
                rf_win::drives::DriveKind::Network => IconName::Server,
                rf_win::drives::DriveKind::Removable => IconName::Usb,
                rf_win::drives::DriveKind::Optical => IconName::Disc,
                _ => IconName::HardDrive,
            };
            children.push(
                h_flex()
                    .id(("drive", index))
                    .mx_1()
                    .h(px(29.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_sm()
                    .text_color(if here { fg } else { muted })
                    .when(here, |d| d.bg(selection))
                    .hover(move |s| s.bg(hover))
                    .child(Icon::new(icon).size(px(14.)))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(drive.display_name()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.go(tab, panel, target.clone(), cx)))
                    .into_any_element(),
            );
        }
        let hint = self
            .clipboard
            .as_ref()
            .map(|c| if c.cut { "Cut" } else { "Copied" })
            .unwrap_or("");
        children.push(
            v_flex()
                .mt_auto()
                .p_3()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .child(div().child("Type to filter"))
                .child(div().child("Ctrl+Shift+N · new folder"))
                .child(div().child("Ctrl+Shift+T · terminal"))
                .when(!hint.is_empty(), |d| {
                    d.child(div().text_color(accent).child(format!("{hint} in clipboard")))
                })
                .into_any_element(),
        );

        v_flex()
            .id("sidebar")
            .w(px(200.))
            .h_full()
            .flex_shrink_0()
            .bg(subtle)
            .border_r_1()
            .border_color(border)
            .overflow_y_scrollbar()
            .children(children)
            .into_any_element()
    }

    fn render_panel(&self, tab_index: usize, panel_index: usize, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.tabs[tab_index].panels[panel_index];
        let active = self.tabs[tab_index].active == panel_index;
        let (bg, fg, muted, border, accent, hover, selection, danger, hidden) = {
            let theme = cx.theme();
            (
                theme.background,
                theme.foreground,
                theme.muted_foreground,
                theme.border,
                theme.accent,
                theme.button_hover,
                theme.selection,
                theme.danger,
                theme.button,
            )
        };
        let path_label = match &panel.archive {
            Some(archive) => {
                let mut label = archive.path.display().to_string();
                if !archive.prefix.is_empty() {
                    label.push_str("  ·  /");
                    label.push_str(archive.prefix.trim_end_matches('/'));
                }
                label
            }
            None => panel.dir.display().to_string(),
        };
        let filter = panel.filter.clone();
        let archive_open = panel.archive.is_some();
        let loading = panel.loading;

        let header = v_flex()
            .flex_shrink_0()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .when(active, |d| d.bg(selection))
                    .child(
                        Icon::new(if archive_open { IconName::FileArchive } else { IconName::FolderOpen })
                            .size(px(14.))
                            .text_color(accent),
                    )
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().text_sm().child(path_label))
                    .when(!filter.is_empty(), |d| {
                        d.child(
                            h_flex()
                                .px_2()
                                .h(px(20.))
                                .rounded(px(4.))
                                .bg(hidden)
                                .text_xs()
                                .text_color(muted)
                                .child(format!("Filter: {filter}")),
                        )
                    }),
            )
            .child(
                h_flex()
                    .h(px(24.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(muted)
                    .child(div().w(px(22.)))
                    .child(div().flex_1().child("Name"))
                    .child(div().w(px(90.)).text_right().child("Size"))
                    .child(div().w(px(140.)).text_right().child("Modified")),
            )
            .child(
                h_flex()
                    .h(px(24.))
                    .flex_shrink_0()
                    .px_2()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted)
                    .child(Icon::new(IconName::Search).size(px(12.)))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(if filter.is_empty() {
                                "Quick filter: type, or press /".to_string()
                            } else {
                                filter.clone()
                            }),
                    )
                    .when(!filter.is_empty(), |d| {
                        d.child(
                            div()
                                .id(("filter-clear", tab_index * 2 + panel_index))
                                .size(px(18.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(3.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .child(Icon::new(IconName::X).size(px(12.)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.activate_panel(tab_index, panel_index, window, cx);
                                    this.clear_filter(cx);
                                })),
                        )
                    }),
            );

        let visible = panel.visible();
        let mut rows: Vec<AnyElement> = Vec::new();
        for index in visible {
            let entry = &panel.entries[index];
            let selected = panel.selected == Some(index);
            let is_dir = entry.is_dir();
            let name = entry.shown().to_string();
            let archive_file = !is_dir && !archive_open && rf_archive::is_supported(&panel.dir.join(&*entry.name));
            let icon = if is_dir {
                IconName::Folder
            } else if archive_file {
                IconName::FileArchive
            } else {
                IconName::File
            };
            let size = if is_dir { String::new() } else { rf_core::format::size(entry.size) };
            let modified = if entry.modified_ms > 0 {
                rf_core::format::datetime(entry.modified_ms)
            } else {
                String::new()
            };
            rows.push(
                h_flex()
                    .id(("entry", tab_index * 100_000 + panel_index * 10_000 + index))
                    .h(px(27.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .text_color(fg)
                    .when(selected, |d| d.bg(selection))
                    .hover(move |s| s.bg(hover))
                    .child(Icon::new(icon).size(px(15.)).text_color(if is_dir { accent } else { muted }))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name))
                    .child(div().w(px(90.)).text_right().text_color(muted).child(size))
                    .child(div().w(px(140.)).text_right().text_color(muted).child(modified))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        this.activate_panel(tab_index, panel_index, window, cx);
                        this.tabs[tab_index].panels[panel_index].selected = Some(index);
                        if ev.click_count() >= 2 {
                            this.open_index(tab_index, panel_index, index, window, cx);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }

        if rows.is_empty() {
            let message = if loading {
                "Reading…"
            } else if !filter.is_empty() {
                "No matches"
            } else if archive_open {
                "This archive is empty"
            } else {
                "This folder is empty"
            };
            rows.push(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(muted)
                    .child(Icon::new(IconName::FolderOpen).size(px(38.)))
                    .child(div().child(message))
                    .into_any_element(),
            );
        }

        let list = v_flex()
            .id(("entries", tab_index * 2 + panel_index))
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .children(rows);

        let status = panel.status.clone().map(|message| {
            div()
                .flex_shrink_0()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(danger)
                .child(message)
                .into_any_element()
        });

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(bg)
            .text_color(fg)
            .border_l_1()
            .border_color(border)
            .when(active, |d| d.border_t_2().border_color(accent))
            .child(header)
            .child(list)
            .children(status)
            .into_any_element()
    }
}

impl Render for Browser {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            bg,
            fg,
            muted,
            border,
            accent,
            hover,
            selection,
            button_bg,
            danger,
            accent_foreground,
            font_family,
            font_size,
        ) = {
            let theme = cx.theme();
            (
                theme.background,
                theme.foreground,
                theme.muted_foreground,
                theme.border,
                theme.accent,
                theme.button_hover,
                theme.selection,
                theme.button,
                theme.danger,
                theme.accent_foreground,
                theme.font_family.clone(),
                theme.font_size,
            )
        };

        let tabs: Vec<(usize, String, bool)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let panel = &tab.panels[tab.active];
                let label = panel
                    .archive
                    .as_ref()
                    .and_then(|a| a.path.file_name())
                    .or_else(|| panel.dir.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| panel.dir.display().to_string());
                (i, label, i == self.active_tab)
            })
            .collect();

        let mut tab_bar_children: Vec<AnyElement> = Vec::new();
        for (index, label, active) in tabs {
            tab_bar_children.push(
                h_flex()
                    .id(("tab", index))
                    .h(px(28.))
                    .px_3()
                    .gap_1()
                    .items_center()
                    .rounded_t(px(6.))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(if active { fg } else { muted })
                    .when(active, |d| d.bg(bg))
                    .hover(move |s| s.bg(hover))
                    .child(div().max_w(px(180.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
                    .child(
                        div()
                            .id(("tab-close", index))
                            .size(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.))
                            .hover(move |s| s.bg(selection))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_tab(index, cx);
                            })),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_tab = index;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        tab_bar_children.push(
            div()
                .id("tab-new")
                .size(px(24.))
                .ml_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(muted)
                .hover(move |s| s.bg(hover))
                .child(Icon::new(IconName::Plus).size(px(14.)))
                .on_click(cx.listener(|this, _, _, cx| this.new_tab(cx)))
                .into_any_element(),
        );
        let tab_bar = h_flex()
            .h(px(34.))
            .flex_shrink_0()
            .items_end()
            .gap_1()
            .px_2()
            .bg(button_bg)
            .border_b_1()
            .border_color(border)
            .children(tab_bar_children);

        let active = self.active_panel();
        let path = active.dir.display().to_string();
        let can_back = active.archive.is_some() || active.history_at > 0;
        let can_forward = active.archive.is_none() && active.history_at + 1 < active.history.len();
        let can_up = active.archive.is_some() || active.dir.parent().is_some();
        let in_archive = active.archive.is_some();
        let has_selection = active.selected.is_some();
        let has_clipboard = self.clipboard.is_some();

        let toolbar = h_flex()
            .h(px(44.))
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_3()
            .border_b_1()
            .border_color(border)
            .child(tool_button("back", IconName::ArrowLeft, can_back, cx, |this, cx| {
                let (tab, panel) = (this.active_tab, this.tab().active);
                this.back(tab, panel, cx)
            }))
            .child(tool_button("forward", IconName::ArrowRight, can_forward, cx, |this, cx| {
                let (tab, panel) = (this.active_tab, this.tab().active);
                this.forward(tab, panel, cx)
            }))
            .child(tool_button("up", IconName::ArrowUp, can_up, cx, |this, cx| {
                let (tab, panel) = (this.active_tab, this.tab().active);
                this.up(tab, panel, cx)
            }))
            .child(tool_button("refresh", IconName::RefreshCw, true, cx, |this, cx| this.refresh(cx)))
            .child(
                h_flex()
                    .flex_1()
                    .mx_2()
                    .h(px(28.))
                    .px_3()
                    .rounded(px(6.))
                    .bg(button_bg)
                    .border_1()
                    .border_color(border)
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .text_color(fg)
                    .child(Icon::new(if in_archive { IconName::FileArchive } else { IconName::FolderOpen }).size(px(14.)).text_color(accent))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().child(path)),
            )
            .child(action_button("new-folder", IconName::FolderPlus, "New folder", !in_archive, cx, |this, window, cx| {
                this.open_new_folder(window, cx)
            }))
            .child(action_button("rename", IconName::Pencil, "Rename", !in_archive && has_selection, cx, |this, window, cx| {
                this.open_rename(window, cx)
            }))
            .child(action_button("delete", IconName::Trash, "Delete", !in_archive && has_selection, cx, |this, _window, cx| {
                this.trash_selected(cx)
            }))
            .child(action_button("copy", IconName::Copy, "Copy", !in_archive && has_selection, cx, |this, _window, cx| {
                this.copy_selection(false, cx)
            }))
            .child(action_button("cut", IconName::Scissors, "Cut", !in_archive && has_selection, cx, |this, _window, cx| {
                this.copy_selection(true, cx)
            }))
            .child(action_button("paste", IconName::ClipboardPaste, "Paste", !in_archive && has_clipboard, cx, |this, _window, cx| {
                this.paste(cx)
            }))
            .child(action_button("terminal", IconName::Terminal, "Terminal", true, cx, |this, _window, cx| {
                this.open_terminal(cx)
            }))
            .child(action_button("dual", IconName::Columns2, "Dual", true, cx, |this, _window, cx| {
                this.toggle_dual(cx)
            }))
            .when(in_archive, |d| {
                d.child(action_button("extract", IconName::Archive, "Extract", true, cx, |this, _window, cx| {
                    this.extract_archive(cx)
                }))
            });

        let mut panels: Vec<AnyElement> = Vec::new();
        if self.dual {
            panels.push(self.render_panel(self.active_tab, 0, cx));
            panels.push(
                div()
                    .w(px(4.))
                    .h_full()
                    .bg(border)
                    .into_any_element(),
            );
            panels.push(self.render_panel(self.active_tab, 1, cx));
        } else {
            panels.push(self.render_panel(self.active_tab, self.tab().active, cx));
        }
        let content = h_flex()
            .flex_1()
            .min_h_0()
            .child(self.render_sidebar(cx))
            .children(panels);

        let active_count = active.entries.len();
        let clipboard_text = self.clipboard.as_ref().map(|c| {
            let verb = if c.cut { "cut" } else { "copied" };
            format!("{} {verb}", c.paths.len())
        });
        let job = self.job.clone();
        let status = h_flex()
            .h(px(26.))
            .flex_shrink_0()
            .px_3()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .child(format!("{active_count} item(s)"))
            .when_some(clipboard_text, |d, text| d.child(text))
            .when_some(job, |d, job| {
                let pct = if job.total == 0 { 0 } else { (job.done * 100 / job.total).min(100) };
                d.child(format!("{} · {pct}%", job.label)).child(
                    div()
                        .w(px(120.))
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(selection)
                        .child(div().w(px(1.2 * pct as f32)).h_full().rounded(px(2.)).bg(accent)),
                )
            })
            .when_some(self.status.clone(), |d, message| d.child(div().text_color(danger).child(message)));

        let overlay: Option<AnyElement> = self.overlay.as_ref().map(|overlay| {
            let (title, message, input): (&str, &str, Option<&Entity<InputState>>) = match overlay {
                Overlay::Rename { input, .. } => ("Rename", "The new name:", Some(input)),
                Overlay::NewFolder { input } => ("New folder", "The folder name:", Some(input)),
                Overlay::ConfirmDelete { paths: _ } => {
                    ("Delete for good?", "These items will not go to the Trash:", None)
                }
            };
            let count = match overlay {
                Overlay::ConfirmDelete { paths } => paths.len(),
                _ => 0,
            };
            let confirm = if matches!(overlay, Overlay::ConfirmDelete { .. }) { "Delete" } else { "Apply" };
            v_flex()
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .bg(hsla(0., 0., 0., 0.35))
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        this.close_overlay(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    v_flex()
                        .w(px(440.))
                        .gap_3()
                        .p_5()
                        .rounded(px(10.))
                        .bg(button_bg)
                        .border_1()
                        .border_color(border)
                        .text_color(fg)
                        .child(div().text_lg().font_weight(gpui_kit::FontWeight::SEMIBOLD).child(title))
                        .child(div().text_sm().text_color(muted).child(message))
                        .when(count > 0, |d| d.child(div().text_sm().child(format!("{count} selected"))))
                        .when_some(input, |d, input| d.child(Input::new(input)))
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    div()
                                        .id("overlay-cancel")
                                        .px_4()
                                        .h(px(30.))
                                        .flex()
                                        .items_center()
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .bg(hover)
                                        .child("Cancel")
                                        .on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))),
                                )
                                .child(
                                    div()
                                        .id("overlay-ok")
                                        .px_4()
                                        .h(px(30.))
                                        .flex()
                                        .items_center()
                                        .rounded(px(6.))
                                        .cursor_pointer()
                                        .bg(if matches!(overlay, Overlay::ConfirmDelete { .. }) { danger } else { accent })
                                        .text_color(accent_foreground)
                                        .child(confirm)
                                        .on_click(cx.listener(|this, _, window, cx| this.confirm_overlay(window, cx))),
                                ),
                        ),
                )
                .into_any_element()
        });

        v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .font_family(font_family)
            .text_size(font_size)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .child(tab_bar)
            .child(toolbar)
            .child(content)
            .child(status)
            .children(overlay)
    }
}

fn tool_button(
    id: &'static str,
    icon: IconName,
    enabled: bool,
    cx: &mut Context<Browser>,
    run: impl Fn(&mut Browser, &mut Context<Browser>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let (fg, hover, disabled) = (theme.foreground, theme.button_hover, theme.muted_foreground);
    let mut button = div()
        .id(id)
        .size(px(30.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)));
    if enabled {
        button = button
            .text_color(fg)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| run(this, cx)));
    } else {
        button = button.text_color(disabled);
    }
    button.child(Icon::new(icon).size(px(17.))).into_any_element()
}

fn action_button(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    enabled: bool,
    cx: &mut Context<Browser>,
    run: impl Fn(&mut Browser, &mut Window, &mut Context<Browser>) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    let (fg, hover, disabled) = (theme.foreground, theme.button_hover, theme.muted_foreground);
    let mut button = h_flex()
        .id(id)
        .h(px(30.))
        .px_2()
        .gap_1p5()
        .items_center()
        .rounded(px(6.))
        .text_xs()
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)));
    if enabled {
        button = button
            .text_color(fg)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| run(this, window, cx)));
    } else {
        button = button.text_color(disabled);
    }
    button.child(Icon::new(icon).size(px(14.))).child(label).into_any_element()
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn unique_target(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let path = Path::new(name);
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_string());
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    for i in 2..10_000 {
        let candidate = match &ext {
            Some(ext) => dir.join(format!("{stem} ({i}).{ext}")),
            None => dir.join(format!("{stem} ({i})")),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(name)
}

fn tree_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if meta.file_type().is_symlink() {
        return meta.len();
    }
    if meta.is_dir() {
        return fs::read_dir(path)
            .map(|rd| rd.flatten().map(|e| tree_size(&e.path())).sum())
            .unwrap_or(0);
    }
    meta.len()
}

fn remove_path(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn copy_tree(
    src: &Path,
    dst: &Path,
    done: &mut u64,
    total: u64,
    tx: &UnboundedSender<TransferUpdate>,
) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        {
            let target = fs::read_link(src)?;
            std::os::unix::fs::symlink(target, dst)?;
        }
        #[cfg(not(unix))]
        {
            fs::copy(src, dst)?;
        }
        *done = done.saturating_add(meta.len());
        let _ = tx.unbounded_send(TransferUpdate::Tick {
            done: *done,
            total,
            current: src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        });
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()), done, total, tx)?;
        }
    } else {
        fs::copy(src, dst)?;
        *done = done.saturating_add(meta.len());
        let _ = tx.unbounded_send(TransferUpdate::Tick {
            done: *done,
            total,
            current: src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        });
    }
    Ok(())
}

fn transfer_worker(cut: bool, sources: Vec<PathBuf>, dest: PathBuf, tx: UnboundedSender<TransferUpdate>) {
    for source in &sources {
        if source.is_dir() && (dest == *source || dest.starts_with(source)) {
            let _ = tx.unbounded_send(TransferUpdate::Done(Err(
                "A folder cannot be copied into itself".to_string(),
            )));
            return;
        }
    }
    let total = sources.iter().map(|p| tree_size(p)).sum();
    let _ = tx.unbounded_send(TransferUpdate::Tick { done: 0, total, current: String::new() });
    let mut done = 0u64;
    let mut result = Ok(());
    for src in &sources {
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if cut && src.parent() == Some(dest.as_path()) {
            continue;
        }
        let target = unique_target(&dest, &name);
        let size = tree_size(src);
        let outcome = if cut {
            match fs::rename(src, &target) {
                Ok(()) => {
                    done = done.saturating_add(size);
                    let _ = tx.unbounded_send(TransferUpdate::Tick { done, total, current: name });
                    Ok(())
                }
                Err(_) => copy_tree(src, &target, &mut done, total, &tx).and_then(|()| remove_path(src)),
            }
        } else {
            copy_tree(src, &target, &mut done, total, &tx)
        };
        if let Err(e) = outcome {
            result = Err(format!("{}: {e}", src.display()));
            break;
        }
    }
    let _ = tx.unbounded_send(TransferUpdate::Done(result));
}

/// Opens the Linux window on the folder (or file's folder) given on the command line,
/// or on the user's home folder.
pub fn main() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .format_timestamp_millis()
        .try_init();

    let start = std::env::args()
        .skip(1)
        .find(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .unwrap_or_else(home);
    let start = if start.is_file() {
        start.parent().map(Path::to_path_buf).unwrap_or_else(home)
    } else {
        start
    };

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                    origin: point(px(80.), px(60.)),
                    size: size(px(1100.), px(720.)),
                })),
                window_min_size: Some(size(px(520.), px(340.))),
                ..Default::default()
            };
            let result = gpui_kit::open_window(options, cx, move |window, cx| {
                let browser = cx.new(|cx| Browser::new(start, cx));
                let focus = browser.read(cx).focus.clone();
                window.focus(&focus, cx);
                browser
            });
            if let Err(e) = result {
                log::error!("open window: {e:#}");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive_entry(path: &str, is_dir: bool) -> ArchiveEntry {
        ArchiveEntry {
            path: path.to_string(),
            size: if is_dir { 0 } else { 10 },
            packed: 0,
            is_dir,
            modified_ms: 0,
            encrypted: false,
        }
    }

    #[test]
    fn archive_without_directory_entries_still_shows_folders() {
        let mut panel = Panel::new(PathBuf::from("/tmp"));
        panel.enter_archive(
            PathBuf::from("book.zip"),
            vec![
                archive_entry("a/b.txt", false),
                archive_entry("a/c/d.txt", false),
                archive_entry("e.txt", false),
            ],
        );
        let root: Vec<(String, bool)> = panel
            .entries
            .iter()
            .map(|entry| (entry.name.to_string(), entry.is_dir()))
            .collect();
        assert_eq!(root, vec![("a".to_string(), true), ("e.txt".to_string(), false)]);

        let archive = panel.archive.as_mut().expect("archive stays open");
        archive.prefix = "a/".to_string();
        panel.rebuild_archive_entries();
        let inside: Vec<(String, bool)> = panel
            .entries
            .iter()
            .map(|entry| (entry.name.to_string(), entry.is_dir()))
            .collect();
        assert_eq!(
            inside,
            vec![("c".to_string(), true), ("b.txt".to_string(), false)]
        );
    }
}

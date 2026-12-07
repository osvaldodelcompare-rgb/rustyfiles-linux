//! The Linux front end: the same GPUI interface stack as the Windows app, over the
//! cross-platform half of `rf-win` (listing, drives, thumbnails, trash, xdg-open).
//!
//! The Windows-only parts of the application (the shell/dock host, the Open/Save dialog
//! DLL, Velopack updates, UAC helpers and the `gpui_windows` extras) stay behind
//! `#[cfg(windows)]`; this window is what `rf-app` opens everywhere else.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, FocusHandle, IntoElement, InteractiveElement, KeyDownEvent,
    MouseButton, ParentElement, Render, Styled, Window, WindowBounds, WindowOptions, div, point, px,
    size,
};
use rf_core::Entry;
use rf_core::sort::SortSpec;
use rf_win::drives::Drive;

/// What the window shows: one folder, the places beside it and the way it was reached.
pub struct Browser {
    dir: PathBuf,
    entries: Vec<Entry>,
    selected: Option<usize>,
    history: Vec<PathBuf>,
    history_at: usize,
    places: Vec<(String, PathBuf)>,
    drives: Vec<Drive>,
    status: Option<String>,
    loading: bool,
    focus: FocusHandle,
}

impl Browser {
    fn new(start: PathBuf, cx: &mut Context<Self>) -> Self {
        let start = if start.is_dir() {
            start
        } else {
            start.parent().map(Path::to_path_buf).unwrap_or_else(|| home())
        };
        let places = rf_win::known::known_folders()
            .into_iter()
            .map(|(kind, path)| (kind.title().to_string(), path))
            .collect();
        let drives = rf_win::platform::get_drives_and_mounts();
        let focus = cx.focus_handle();
        let mut me = Self {
            history: vec![start.clone()],
            history_at: 0,
            dir: start,
            entries: Vec::new(),
            selected: None,
            places,
            drives,
            status: None,
            loading: false,
            focus,
        };
        me.load(cx);
        me
    }

    /// Reads the folder off the interface thread, then swaps the list in one step: a
    /// slow or unreachable mount never holds the window.
    fn load(&mut self, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        self.loading = true;
        self.selected = None;
        self.status = None;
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
                if let Some(error) = error {
                    this.status = Some(error);
                    this.entries.clear();
                } else {
                    let spec = SortSpec::default();
                    this.entries = entries;
                    this.entries.sort_by(|a, b| spec.compare(a, b));
                }
                this.loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn go(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !path.is_dir() {
            self.open_path(path);
            return;
        }
        while self.history.len() > self.history_at + 1 {
            self.history.pop();
        }
        if self.history.last() != Some(&path) {
            self.history.push(path.clone());
            self.history_at = self.history.len() - 1;
        }
        self.dir = path;
        self.load(cx);
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.history_at > 0 {
            self.history_at -= 1;
            self.dir = self.history[self.history_at].clone();
            self.load(cx);
        }
    }

    fn forward(&mut self, cx: &mut Context<Self>) {
        if self.history_at + 1 < self.history.len() {
            self.history_at += 1;
            self.dir = self.history[self.history_at].clone();
            self.load(cx);
        }
    }

    fn up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.dir.parent() {
            let parent = parent.to_path_buf();
            self.go(parent, cx);
        }
    }

    fn open_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(index) else { return };
        let path = self.dir.join(&*entry.name);
        if entry.is_dir() {
            self.go(path, cx);
        } else {
            self.open_path(path);
        }
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.selected {
            self.open_index(index, cx);
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        if let Err(e) = rf_win::platform::open_file_default(&path) {
            self.status = Some(e.to_string());
        }
    }

    fn select(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let index = index.map(|i| i.min(self.entries.len().saturating_sub(1)));
        self.selected = index;
        cx.notify();
    }

    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let last = self.entries.len() as isize - 1;
        let next = match self.selected {
            Some(i) => (i as isize + step).clamp(0, last) as usize,
            None if step < 0 => last as usize,
            None => 0,
        };
        self.select(Some(next), cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.drives = rf_win::platform::get_drives_and_mounts();
        self.load(cx);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "down" => self.move_selection(1, cx),
            "up" => self.move_selection(-1, cx),
            "enter" => self.open_selected(cx),
            "backspace" => self.up(cx),
            "left" | "browser-back" => self.back(cx),
            "right" | "browser-forward" => self.forward(cx),
            "f5" => self.refresh(cx),
            "home" => self.go(home(), cx),
            _ => {}
        }
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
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

impl Render for Browser {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (bg, fg, muted, border, accent, hover, selection, button_bg, danger, font_family, font_size) = {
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
                theme.font_family.clone(),
                theme.font_size,
            )
        };

        let path = self.dir.display().to_string();
        let can_back = self.history_at > 0;
        let can_forward = self.history_at + 1 < self.history.len();
        let can_up = self.dir.parent().is_some();

        let toolbar = h_flex()
            .h(px(46.))
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_3()
            .border_b_1()
            .border_color(border)
            .child(tool_button("back", IconName::ArrowLeft, can_back, cx, |this, cx| this.back(cx)))
            .child(tool_button("forward", IconName::ArrowRight, can_forward, cx, |this, cx| {
                this.forward(cx)
            }))
            .child(tool_button("up", IconName::ArrowUp, can_up, cx, |this, cx| this.up(cx)))
            .child(tool_button("refresh", IconName::RefreshCw, true, cx, |this, cx| this.refresh(cx)))
            .child(
                h_flex()
                    .flex_1()
                    .ml_2()
                    .h(px(30.))
                    .px_3()
                    .rounded(px(6.))
                    .bg(button_bg)
                    .border_1()
                    .border_color(border)
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .text_color(fg)
                    .child(Icon::new(IconName::FolderOpen).size(px(15.)).text_color(accent))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().child(path)),
            );

        let mut sidebar_children: Vec<AnyElement> = Vec::new();
        let section = |label: &'static str, children: Vec<AnyElement>| -> Vec<AnyElement> {
            let mut out = vec![
                div()
                    .px_3()
                    .pt_3()
                    .pb_1()
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(label)
                    .into_any_element(),
            ];
            out.extend(children);
            out
        };
        let mut places: Vec<AnyElement> = Vec::new();
        for (i, (name, path)) in self.places.clone().into_iter().enumerate() {
            let here = path == self.dir;
            let target = path.clone();
            places.push(
                h_flex()
                    .id(("place", i))
                    .mx_1()
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_sm()
                    .text_color(if here { fg } else { muted })
                    .when(here, |d| d.bg(selection))
                    .hover(move |s| s.bg(hover))
                    .child(Icon::new(IconName::Folder).size(px(14.)))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.go(target.clone(), cx)))
                    .into_any_element(),
            );
        }
        sidebar_children.extend(section("Places", places));

        let mut mounts: Vec<AnyElement> = Vec::new();
        for (i, drive) in self.drives.clone().into_iter().enumerate() {
            let here = drive.root == self.dir;
            let target = drive.root.clone();
            let icon = match drive.kind {
                rf_win::drives::DriveKind::Network => IconName::Server,
                rf_win::drives::DriveKind::Removable => IconName::Usb,
                rf_win::drives::DriveKind::Optical => IconName::Disc,
                _ => IconName::HardDrive,
            };
            mounts.push(
                h_flex()
                    .id(("drive", i))
                    .mx_1()
                    .h(px(30.))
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
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.go(target.clone(), cx)))
                    .into_any_element(),
            );
        }
        sidebar_children.extend(section("Devices", mounts));

        let sidebar = v_flex()
            .w(px(220.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(border)
            .overflow_y_scrollbar()
            .children(sidebar_children);

        let header = h_flex()
            .h(px(28.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .child(div().w(px(22.)))
            .child(div().flex_1().child("Name"))
            .child(div().w(px(100.)).text_right().child("Size"))
            .child(div().w(px(150.)).text_right().child("Modified"));

        let mut rows: Vec<AnyElement> = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let selected = self.selected == Some(index);
            let is_dir = entry.is_dir();
            let name = entry.shown().to_string();
            let size = if is_dir { String::new() } else { rf_core::format::size(entry.size) };
            let modified = if entry.modified_ms > 0 {
                rf_core::format::datetime(entry.modified_ms)
            } else {
                String::new()
            };
            rows.push(
                h_flex()
                    .id(("entry", index))
                    .h(px(28.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .text_color(fg)
                    .when(selected, |d| d.bg(selection))
                    .hover(move |s| s.bg(hover))
                    .child(
                        Icon::new(if is_dir { IconName::Folder } else { IconName::File })
                            .size(px(15.))
                            .text_color(if is_dir { accent } else { muted }),
                    )
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name))
                    .child(div().w(px(100.)).text_right().text_color(muted).child(size))
                    .child(div().w(px(150.)).text_right().text_color(muted).child(modified))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.selected = Some(index);
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        this.selected = Some(index);
                        if ev.click_count() >= 2 {
                            this.open_index(index, cx);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }

        if rows.is_empty() {
            rows.push(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(muted)
                    .child(Icon::new(IconName::FolderOpen).size(px(42.)))
                    .child(
                        div()
                            .child(if self.loading { "Reading the folder…" } else { "This folder is empty" }),
                    )
                    .into_any_element(),
            );
        }

        let list = v_flex()
            .id("entries")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .children(rows);

        let selected_name = self
            .selected
            .and_then(|i| self.entries.get(i))
            .map(|e| e.shown().to_string())
            .unwrap_or_default();
        let count = if self.entries.len() == 1 {
            "1 item".to_string()
        } else {
            format!("{} items", self.entries.len())
        };
        let status = h_flex()
            .h(px(24.))
            .flex_shrink_0()
            .px_3()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .child(count)
            .when(!selected_name.is_empty(), |d| d.child(selected_name))
            .when(self.loading, |d| d.child("loading…"))
            .when_some(self.status.clone(), |d, message| d.child(div().text_color(danger).child(message)));

        v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .font_family(font_family)
            .text_size(font_size)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .child(toolbar)
            .child(h_flex().flex_1().min_h_0().child(sidebar).child(v_flex().flex_1().min_h_0().child(header).child(list)))
            .child(status)
    }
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
                    size: size(px(1000.), px(700.)),
                })),
                window_min_size: Some(size(px(480.), px(320.))),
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

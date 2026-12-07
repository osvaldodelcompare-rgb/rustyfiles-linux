//! The Linux front end: the same GPUI interface stack as the Windows app, over the
//! cross-platform half of `rf-win` (`listing`, `drives`, trash / xdg-open / terminal,
//! thumbnails, `rf-archive`) and `rf-core`.
//!
//! The Windows-only parts of the application (the shell/dock host, the Open/Save dialog
//! DLL, Velopack updates, UAC helpers and the `gpui_windows` extras) stay behind
//! `#[cfg(windows)]`; this window is what `rf-app` opens everywhere else.
//!
//! The interface follows the Windows window's shape in `workspace.rs`: the tab strip, the
//! address row with breadcrumbs, the command bar, the places/devices sidebar, the file list
//! with Explorer's columns or a grid of pictures, the preview pane and the status bar. Its
//! texts are Spanish, the language this front end is written for.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use chrono::{Datelike, Local, TimeZone, Timelike};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{ActiveTheme, Icon, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, IntoElement, InteractiveElement, KeyDownEvent,
    ObjectFit, ParentElement, Render, RenderImage, Styled, Window, WindowBounds, WindowOptions, div, hsla, img,
    point, px, size,
};
use rf_archive::ArchiveEntry;
use rf_core::sort::{SortKey, SortSpec};
use rf_core::{Entry, EntryKind, attrs};
use rf_win::drives::{Drive, DriveKind};
use rf_win::known::KnownFolder;
use rf_win::thumbs::{Bgra, Kind as ThumbKind};

/// One row of the details list.
const ROW_H: f32 = 28.;
/// Thumbnail sizes asked for: beside a name, in a grid tile, in the preview pane.
const THUMB_ROW: u32 = 24;
const THUMB_GRID: u32 = 96;
const THUMB_PREVIEW: u32 = 256;
/// How many entries of a folder ask for a thumbnail at once. The rest come as the window is
/// drawn again (a folder of thousands of pictures is not read whole on one frame).
const THUMBS_PER_LOAD: usize = 200;
/// Thumbnails being made at once, and the most kept before the cache starts over.
const THUMBS_IN_FLIGHT: usize = 48;
const THUMBS_KEPT: usize = 1500;

// ---------------------------------------------------------------------------------------------
// File kinds: one word, one picture and one colour per type, as Explorer has them.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Folder,
    Image,
    Video,
    Audio,
    Archive,
    Document,
    Spreadsheet,
    Pdf,
    Code,
    Script,
    Executable,
    Text,
    Other,
}

fn kind_of(entry: &Entry) -> FileKind {
    if entry.is_dir() {
        return FileKind::Folder;
    }
    match &*entry.ext {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "heic" | "heif" | "avif" | "svg" | "psd"
        | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "jfif" | "exr" | "jxl" | "jxr" | "wdp" | "xcf" | "kra" => FileKind::Image,
        "mp4" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "flv" | "mxf" | "braw" | "r3d" | "m2ts"
        | "mts" | "3gp" | "ogv" => FileKind::Video,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" | "aif" | "mid" | "midi" | "oga" => FileKind::Audio,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "iso" | "img" | "vhd" | "vhdx"
        | "cbz" | "cbr" | "jar" | "deb" | "rpm" | "apk" => FileKind::Archive,
        "pdf" => FileKind::Pdf,
        "xls" | "xlsx" | "csv" | "ods" | "numbers" => FileKind::Spreadsheet,
        "doc" | "docx" | "odt" | "rtf" | "pages" | "ppt" | "pptx" | "key" | "odp" => FileKind::Document,
        "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "js" | "jsx" | "tsx" | "ts" | "py" | "go" | "java" | "kt" | "swift"
        | "rb" | "php" | "html" | "htm" | "css" | "scss" | "json" | "toml" | "yaml" | "yml" | "xml" | "lua" | "sql"
        | "vue" | "svelte" | "dart" | "zig" | "mjs" | "cjs" | "ini" | "cfg" | "lock" | "tex" => FileKind::Code,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" | "pl" => FileKind::Script,
        "exe" | "msi" | "appx" | "msix" | "dll" | "sys" | "lnk" | "url" | "com" | "scr" | "so" | "appimage" | "run" => {
            FileKind::Executable
        }
        "txt" | "md" | "log" | "nfo" | "srt" | "vtt" => FileKind::Text,
        _ => FileKind::Other,
    }
}

fn kind_icon(kind: FileKind) -> IconName {
    match kind {
        FileKind::Folder => IconName::Folder,
        FileKind::Image => IconName::FileImage,
        FileKind::Video => IconName::FileVideoCamera,
        FileKind::Audio => IconName::FileMusic,
        FileKind::Archive => IconName::FileArchive,
        FileKind::Document => IconName::FileText,
        FileKind::Spreadsheet => IconName::FileSpreadsheet,
        FileKind::Pdf => IconName::FileText,
        FileKind::Code => IconName::FileCode,
        FileKind::Script => IconName::SquareTerminal,
        FileKind::Executable => IconName::AppWindow,
        FileKind::Text => IconName::FileText,
        FileKind::Other => IconName::File,
    }
}

fn kind_label(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Folder => "Carpeta",
        FileKind::Image => "Imagen",
        FileKind::Video => "Vídeo",
        FileKind::Audio => "Audio",
        FileKind::Archive => "Archivo comprimido",
        FileKind::Document => "Documento",
        FileKind::Spreadsheet => "Hoja de cálculo",
        FileKind::Pdf => "Documento PDF",
        FileKind::Code => "Código",
        FileKind::Script => "Script",
        FileKind::Executable => "Aplicación",
        FileKind::Text => "Texto",
        FileKind::Other => "Archivo",
    }
}

/// The colour of a type's picture, Explorer's way: the files of one kind share a tone and
/// folders keep the accent.
fn kind_color(kind: FileKind, accent: gpui_kit::Hsla, muted: gpui_kit::Hsla) -> gpui_kit::Hsla {
    match kind {
        FileKind::Folder => accent,
        FileKind::Image => gpui_kit::rgb(0x2E9E5B).into(),
        FileKind::Video => gpui_kit::rgb(0x8B5CF6).into(),
        FileKind::Audio => gpui_kit::rgb(0xD9468F).into(),
        FileKind::Archive => gpui_kit::rgb(0xD97706).into(),
        FileKind::Document => gpui_kit::rgb(0x2563EB).into(),
        FileKind::Spreadsheet => gpui_kit::rgb(0x15803D).into(),
        FileKind::Pdf => gpui_kit::rgb(0xDC2626).into(),
        FileKind::Code => gpui_kit::rgb(0x0891B2).into(),
        FileKind::Script => gpui_kit::rgb(0x7C3AED).into(),
        FileKind::Executable => gpui_kit::rgb(0xEA580C).into(),
        FileKind::Text => muted,
        FileKind::Other => muted,
    }
}

/// "Imagen (PNG)": the kind and, when it has one, the extension as it is written.
fn type_line(entry: &Entry) -> String {
    let kind = kind_label(kind_of(entry));
    if entry.is_dir() || entry.ext.is_empty() {
        kind.to_string()
    } else {
        format!("{kind} ({})", entry.ext.to_uppercase())
    }
}

// ---------------------------------------------------------------------------------------------
// Texts in Spanish: sizes and dates are written the Spanish way, not through the Turkish
// defaults of `rf_core::format` (whose unset date style is "5 dakika önce").

fn items_es(n: usize) -> String {
    if n == 1 { "1 elemento".to_string() } else { format!("{n} elementos") }
}

fn selected_es(n: usize) -> String {
    if n == 1 { "1 elemento seleccionado".to_string() } else { format!("{n} elementos seleccionados") }
}

/// A size in B / KB / MB / …, with the decimal comma Spanish writes.
fn format_size_es(bytes: u64) -> String {
    if bytes < 1024 {
        return if bytes == 1 { "1 byte".to_string() } else { format!("{bytes} bytes") };
    }
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let number = if value >= 100.0 {
        format!("{value:.0}")
    } else if value >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    };
    format!("{} {}", number.replace('.', ","), UNITS[unit])
}

const MONTHS_SHORT_ES: [&str; 12] = ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic"];
const MONTHS_LONG_ES: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];

fn local_time(ms: i64) -> Option<chrono::DateTime<Local>> {
    if ms <= 0 {
        return None;
    }
    Local.timestamp_millis_opt(ms).single()
}

/// "7 dic 2026, 14:35": short enough for the columns.
fn format_date_es(ms: i64) -> String {
    let Some(dt) = local_time(ms) else { return String::new() };
    format!(
        "{} {} {}, {:02}:{:02}",
        dt.day(),
        MONTHS_SHORT_ES[(dt.month() - 1) as usize],
        dt.year(),
        dt.hour(),
        dt.minute()
    )
}

/// "7 de diciembre de 2026, 14:35": the preview pane has the room.
fn format_date_long_es(ms: i64) -> String {
    let Some(dt) = local_time(ms) else { return "Desconocido".to_string() };
    format!(
        "{} de {} de {}, {:02}:{:02}",
        dt.day(),
        MONTHS_LONG_ES[(dt.month() - 1) as usize],
        dt.year(),
        dt.hour(),
        dt.minute()
    )
}

/// `rf-win`'s listing errors are written in Turkish (the Windows app's language): the
/// Linux window says them in Spanish.
fn list_error_es(error: &rf_win::listing::ListError) -> String {
    use rf_win::listing::ListError::*;
    match error {
        NotFound => "No se encontró la carpeta".to_string(),
        AccessDenied => "Acceso denegado".to_string(),
        InvalidName => "Nombre de carpeta no válido".to_string(),
        NotReady => "La unidad no está lista".to_string(),
        NetworkPath => "No se encontró la ruta de red".to_string(),
        ServerSilent => "El servidor no responde".to_string(),
        Os(code) => format!("Error al listar (código {code})"),
        Cancelled => "Cancelado".to_string(),
    }
}

fn is_hidden(entry: &Entry) -> bool {
    entry.is_hidden() || entry.name.starts_with('.')
}

fn is_text_ext(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "log" | "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "js" | "jsx" | "ts" | "tsx" | "py" | "go"
            | "java" | "kt" | "swift" | "rb" | "php" | "html" | "htm" | "css" | "scss" | "json" | "toml" | "yaml" | "yml"
            | "xml" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" | "lua" | "sql" | "vue" | "svelte" | "dart"
            | "zig" | "ini" | "cfg" | "lock" | "nfo" | "srt" | "vtt" | "csv"
    )
}

// ---------------------------------------------------------------------------------------------
// Pictures: the thumbnail service of `rf-win` (FreeDesktop cache, image decode) off the
// interface thread.

/// BGRA (what `rf-win` hands over) to the RGBA GPUI draws.
fn bgra_to_image(bgra: Bgra) -> Option<Arc<RenderImage>> {
    if bgra.width == 0 || bgra.height == 0 || bgra.data.len() != bgra.width as usize * bgra.height as usize * 4 {
        return None;
    }
    let mut data = bgra.data;
    for pixel in data.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(bgra.width, bgra.height, data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// A file's picture at `size`: the shell thumbnail first, then the decoders of `rf-win` the
/// thumbnail service does not know (JPEG XL, JPEG XR, EXR, RAW previews…). Blocking: workers only.
fn load_thumbnail(path: &Path, size: u32) -> Option<Bgra> {
    if let Ok(picture) = rf_win::platform::get_file_icon_and_thumbnail(path, size, ThumbKind::ThumbnailOnly) {
        return Some(picture);
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let decodable = matches!(
        ext.as_str(),
        "jxl" | "jxr" | "wdp" | "exr" | "hdr" | "tga" | "qoi" | "pnm" | "dds" | "arw" | "cr2" | "cr3" | "dng" | "nef" | "orf"
            | "raf" | "rw2" | "sr2" | "srw" | "pef" | "xcf"
    );
    if !decodable {
        return None;
    }
    rf_win::look::decode::decode_picture(path, size)
        .ok()
        .and_then(|decoded| decoded.frames.into_iter().next().map(|(frame, _)| frame))
}

/// Whether a picture is worth asking for: pictures, videos, sound covers, PDFs and the archive
/// covers the cache may hold. A text file is never asked.
fn may_have_picture(entry: &Entry) -> bool {
    if entry.is_dir() {
        return false;
    }
    matches!(kind_of(entry), FileKind::Image | FileKind::Video | FileKind::Audio | FileKind::Pdf | FileKind::Archive)
        || rf_win::thumbs::has_provider(&entry.ext)
}

// ---------------------------------------------------------------------------------------------
// The panels and their state.

/// One folder shown: its entries, the way it was reached and, when an archive is open, its
/// virtual view.
struct Panel {
    dir: PathBuf,
    entries: Vec<Entry>,
    selected: Option<usize>,
    history: Vec<PathBuf>,
    history_at: usize,
    filter: String,
    sort: SortSpec,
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
            sort: SortSpec::default(),
            archive: None,
            loading: false,
            status: None,
            load_seq: 0,
        }
    }

    fn visible(&self, show_hidden: bool) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                (show_hidden || !is_hidden(e)) && (needle.is_empty() || e.shown().to_lowercase().contains(&needle))
            })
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
        self.selected_entry().map(|e| vec![self.dir.join(&*e.name)]).unwrap_or_default()
    }

    fn sort_entries(&mut self) {
        let spec = self.sort;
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
            let file_size = if is_dir { 0 } else { item.size };
            let mut entry = Entry::new(
                name,
                kind,
                file_size,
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

    /// Goes one folder up inside the archive; false at its root.
    fn archive_parent(&mut self) -> bool {
        let Some(archive) = &mut self.archive else { return false };
        let trimmed = archive.prefix.trim_end_matches('/');
        let Some(pos) = trimmed.rfind('/') else {
            if trimmed.is_empty() {
                return false;
            }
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
    Shortcuts,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Details,
    Grid,
}

// ---------------------------------------------------------------------------------------------
// The window.

/// What the window shows: the tabs, the (optional) second panel, the clipboard, the picture
/// cache and the dialog that is open over it.
pub struct Browser {
    tabs: Vec<Tab>,
    active_tab: usize,
    dual: bool,
    view: ViewMode,
    show_preview: bool,
    show_hidden: bool,
    dark: bool,
    clipboard: Option<Clipboard>,
    places: Vec<(String, PathBuf, IconName)>,
    drives: Vec<Drive>,
    overlay: Option<Overlay>,
    status: Option<String>,
    job: Option<Job>,
    /// Decoded pictures by file and size; `None` is "asked, there is none" (never asked twice).
    thumbs: HashMap<(PathBuf, u32), Option<Arc<RenderImage>>>,
    /// Pictures being made, so one file is not asked for twice.
    thumb_requests: HashSet<(PathBuf, u32)>,
    /// The first lines of the selected text file, and the file being read.
    preview_text: Option<(PathBuf, String)>,
    preview_dims: Option<(PathBuf, (u32, u32))>,
    preview_request: Option<PathBuf>,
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
            .map(|(kind, path)| (place_label(kind), path, place_icon(kind)))
            .collect();
        let drives = rf_win::platform::get_drives_and_mounts();
        let focus = cx.focus_handle();
        let mut me = Self {
            tabs: vec![Tab::new(start, home())],
            active_tab: 0,
            dual: false,
            view: ViewMode::Details,
            show_preview: true,
            show_hidden: false,
            dark: true,
            clipboard: None,
            places,
            drives,
            overlay: None,
            status: None,
            job: None,
            thumbs: HashMap::new(),
            thumb_requests: HashSet::new(),
            preview_text: None,
            preview_dims: None,
            preview_request: None,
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

    // -----------------------------------------------------------------------------------------
    // Reading folders.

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
                    (entries, result.err().map(|e| list_error_es(&e)))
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
            if !p.archive_parent() {
                p.archive = None;
                self.load_panel(tab, panel, cx);
            } else {
                cx.notify();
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
            if !p.archive_parent() {
                p.archive = None;
                self.load_panel(tab, panel, cx);
            } else {
                cx.notify();
            }
            return;
        }
        if let Some(parent) = p.dir.parent() {
            let parent = parent.to_path_buf();
            self.go(tab, panel, parent, cx);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Opening entries.

    fn open_index(&mut self, tab: usize, panel: usize, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        let Some(entry) = p.entries.get(index).cloned() else { return };
        if p.archive.is_some() {
            if entry.is_dir() {
                let Some(archive) = &mut p.archive else { return };
                let base = archive.prefix.clone();
                archive.prefix = format!("{base}{}/", entry.name);
                p.rebuild_archive_entries();
                cx.notify();
            } else {
                p.status = Some("Pulse F7 o «Extraer» para abrir los archivos del comprimido".to_string());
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
            self.status = Some(format!("No se pudo abrir: {e}"));
        }
    }

    fn open_archive(&mut self, tab: usize, panel: usize, path: PathBuf, cx: &mut Context<Self>) {
        let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) else { return };
        p.load_seq = p.load_seq.wrapping_add(1);
        let seq = p.load_seq;
        p.loading = true;
        p.status = Some("Leyendo el archivo comprimido…".to_string());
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
            self.status = Some("No hay ningún archivo comprimido abierto".to_string());
            cx.notify();
            return;
        };
        let source = archive.path.clone();
        let dest = p.dir.clone();
        p.status = Some("Extrayendo…".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    rf_archive::extract(&source, &dest, &mut |_| {}, &|| false)
                        .map(|summary| summary.files)
                        .map_err(|e| format!("{e:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(files) => this.status = Some(format!("Se extrajeron {files} archivo(s)")),
                    Err(error) => this.status = Some(error),
                }
                this.load_panel(tab, panel, cx);
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------------------------
    // Selection, sorting and views.

    fn move_selection(&mut self, step: isize, cx: &mut Context<Self>) {
        let show_hidden = self.show_hidden;
        let panel = self.active_panel();
        let visible = panel.visible(show_hidden);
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

    fn toggle_sort(&mut self, tab: usize, panel: usize, key: SortKey, cx: &mut Context<Self>) {
        if let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.panels.get_mut(panel)) {
            p.sort = p.sort.toggled(key);
            p.sort_entries();
            p.selected = None;
        }
        cx.notify();
    }

    fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        self.active_panel_mut().selected = None;
        cx.notify();
    }

    fn set_view(&mut self, view: ViewMode, cx: &mut Context<Self>) {
        self.view = view;
        cx.notify();
    }

    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        self.show_preview = !self.show_preview;
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.dark = !self.dark;
        apply_theme(self.dark, cx);
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.drives = rf_win::platform::get_drives_and_mounts();
        let (tab, panel) = (self.active_tab, self.tab().active);
        self.load_panel(tab, panel, cx);
    }

    // -----------------------------------------------------------------------------------------
    // Tabs and the two panels.

    fn new_tab(&mut self, cx: &mut Context<Self>) {
        let dir = self.active_panel().dir.clone();
        self.tabs.push(Tab::new(dir, home()));
        self.active_tab = self.tabs.len() - 1;
        let tab = self.active_tab;
        self.load_panel(tab, 0, cx);
        cx.notify();
    }

    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return;
        }
        let was_active = index == self.active_tab;
        self.tabs.remove(index);
        if was_active {
            self.active_tab = index.min(self.tabs.len() - 1);
        } else if index < self.active_tab {
            self.active_tab -= 1;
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
        } else if self.tab().panels[1].entries.is_empty() && self.tab().panels[1].archive.is_none() {
            let tab = self.active_tab;
            self.load_panel(tab, 1, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------------------------
    // Clipboard, transfers and deletion.

    fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        if self.active_panel().archive.is_some() {
            self.status = Some("Todavía no se puede copiar desde un archivo comprimido".to_string());
            cx.notify();
            return;
        }
        let paths = self.active_panel().selected_paths();
        if paths.is_empty() {
            return;
        }
        self.clipboard = Some(Clipboard { cut, paths });
        self.status = Some(if cut { "Cortado".to_string() } else { "Copiado".to_string() });
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(clipboard) = self.clipboard.clone() else { return };
        if self.active_panel().archive.is_some() {
            self.status = Some("No se puede pegar dentro de un archivo comprimido".to_string());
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
        if self.active_panel().archive.is_some() {
            self.status = Some("Todavía no se puede copiar desde un archivo comprimido".to_string());
            cx.notify();
            return;
        }
        self.transfer(cut, sources, dest, cx);
    }

    fn transfer(&mut self, cut: bool, sources: Vec<PathBuf>, dest: PathBuf, cx: &mut Context<Self>) {
        self.job = Some(Job {
            label: if cut { "Moviendo".to_string() } else { "Copiando".to_string() },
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
                            let verb = if cut { "Moviendo" } else { "Copiando" };
                            let label = if current.is_empty() {
                                verb.to_string()
                            } else {
                                format!("{verb} {current}")
                            };
                            this.job = Some(Job { label, done, total });
                        }
                        TransferUpdate::Done(Ok(())) => {
                            this.job = None;
                            this.status = Some(if cut {
                                "Movimiento completado".to_string()
                            } else {
                                "Copia completada".to_string()
                            });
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
        self.status = Some("Moviendo a la papelera…".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { rf_win::platform::trash_files(&paths).map_err(|e| format!("{e:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = Some(match result {
                    Ok(()) => "Movido a la papelera".to_string(),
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

    // -----------------------------------------------------------------------------------------
    // Dialogs.

    fn open_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_panel().archive.is_some() {
            return;
        }
        let Some(entry) = self.active_panel().selected_entry() else { return };
        let name = entry.name.to_string();
        let target = self.active_panel().dir.join(&*entry.name);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.confirm_overlay(window, cx);
                cx.stop_propagation();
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
        let input = cx.new(|cx| InputState::new(window, cx).default_value("Nueva carpeta"));
        input.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.confirm_overlay(window, cx);
                cx.stop_propagation();
            }
        });
        sub.detach();
        self.overlay = Some(Overlay::NewFolder { input });
        cx.notify();
    }

    fn open_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.overlay = Some(Overlay::Shortcuts);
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
                    self.status = Some("El nombre no puede estar vacío ni contener barras".to_string());
                } else {
                    self.status = Some("Renombrando…".to_string());
                    cx.spawn(async move |this, cx| {
                        let result = cx
                            .background_executor()
                            .spawn(async move {
                                let new = target.with_file_name(&name);
                                if new != target && new.exists() {
                                    return Err(format!("«{name}» ya existe"));
                                }
                                fs::rename(&target, &new).map_err(|e| format!("No se pudo renombrar: {e}"))
                            })
                            .await;
                        let _ = this.update(cx, |this, cx| match result {
                            Ok(()) => {
                                this.status = None;
                                this.load_panel(tab, panel, cx);
                            }
                            Err(error) => {
                                this.status = Some(error);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            Overlay::NewFolder { input } => {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() || name.contains('/') || name.contains('\\') {
                    self.status = Some("El nombre de la carpeta no puede estar vacío ni contener barras".to_string());
                } else {
                    let dir = self.active_panel().dir.clone();
                    self.status = Some("Creando carpeta…".to_string());
                    cx.spawn(async move |this, cx| {
                        let result = cx
                            .background_executor()
                            .spawn(async move {
                                let target = unique_target(&dir, &name);
                                fs::create_dir(&target).map_err(|e| format!("No se pudo crear la carpeta: {e}"))
                            })
                            .await;
                        let _ = this.update(cx, |this, cx| match result {
                            Ok(()) => {
                                this.status = None;
                                this.load_panel(tab, panel, cx);
                            }
                            Err(error) => {
                                this.status = Some(error);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            Overlay::ConfirmDelete { paths } => {
                self.status = Some("Eliminando…".to_string());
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
                            Ok(()) => "Eliminado".to_string(),
                            Err(error) => format!("No se pudo eliminar: {error}"),
                        });
                        this.load_panel(tab, panel, cx);
                    });
                })
                .detach();
            }
            Overlay::Shortcuts => {}
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let dir = self.active_panel().dir.clone();
        self.status = Some("Abriendo terminal…".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { rf_win::platform::reveal_in_terminal(&dir).map_err(|e| format!("{e:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(()) => None,
                    Err(error) => Some(format!("No se pudo abrir la terminal: {error}")),
                };
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------------------------
    // The quick filter.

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
        if panel.filter.is_empty() {
            return;
        }
        panel.filter.clear();
        panel.selected = None;
        cx.notify();
    }

    // -----------------------------------------------------------------------------------------
    // Keys.

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;

        if self.overlay.is_some() {
            match key {
                "escape" => self.close_overlay(window, cx),
                "enter" if matches!(self.overlay, Some(Overlay::ConfirmDelete { .. }) | Some(Overlay::Shortcuts)) => {
                    self.confirm_overlay(window, cx)
                }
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
                    self.status = Some("Escriba para filtrar la lista; Escape borra el filtro".to_string());
                    cx.notify();
                }
                "p" => self.toggle_preview(cx),
                "h" => self.toggle_hidden(cx),
                "r" => self.refresh(cx),
                "d" if mods.shift => self.toggle_dual(cx),
                _ => {}
            }
            return;
        }
        if mods.alt {
            let (tab, panel) = (self.active_tab, self.tab().active);
            match key {
                "left" => self.back(tab, panel, cx),
                "right" => self.forward(tab, panel, cx),
                "up" => self.up(tab, panel, cx),
                _ => {}
            }
            return;
        }
        if mods.platform {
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
            "f1" => self.open_shortcuts(cx),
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
                self.status = Some("Escriba para filtrar la lista; Escape borra el filtro".to_string());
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

    // -----------------------------------------------------------------------------------------
    // Pictures and the preview text, made off the interface thread.

    fn request_thumb(&mut self, path: PathBuf, size: u32, cx: &mut Context<Self>) {
        let key = (path.clone(), size);
        if self.thumbs.contains_key(&key) || !self.thumb_requests.insert(key.clone()) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let decoded = cx.background_executor().spawn(async move { load_thumbnail(&path, size) }).await;
            let image = decoded.and_then(bgra_to_image);
            let _ = this.update(cx, |this, cx| {
                this.thumb_requests.remove(&key);
                this.thumbs.insert(key, image);
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks for the pictures of what is on screen: the first entries of both panels, and the
    /// selected one at preview size. A few at a time, so a folder of thousands never floods
    /// the workers or the memory.
    fn request_thumbs(&mut self, cx: &mut Context<Self>) {
        if self.thumbs.len() > THUMBS_KEPT {
            self.thumbs.clear();
        }
        let row_size = if self.view == ViewMode::Grid { THUMB_GRID } else { THUMB_ROW };
        let panels: Vec<usize> = if self.dual { vec![0, 1] } else { vec![self.tab().active] };
        let mut wanted: Vec<PathBuf> = Vec::new();
        for panel_index in panels {
            let Some(panel) = self.tabs.get(self.active_tab).map(|t| &t.panels[panel_index]) else { continue };
            if panel.archive.is_some() {
                continue;
            }
            for entry in panel.entries.iter().take(THUMBS_PER_LOAD) {
                if may_have_picture(entry) {
                    wanted.push(panel.dir.join(&*entry.name));
                }
            }
        }
        let selected = self
            .active_panel()
            .selected_entry()
            .filter(|e| may_have_picture(e))
            .map(|e| self.active_panel().dir.join(&*e.name));
        for path in wanted {
            if self.thumb_requests.len() >= THUMBS_IN_FLIGHT {
                break;
            }
            self.request_thumb(path, row_size, cx);
        }
        if let Some(path) = selected {
            self.request_thumb(path.clone(), row_size, cx);
            if self.show_preview {
                self.request_thumb(path, THUMB_PREVIEW, cx);
            }
        }
    }

    fn request_preview(&mut self, cx: &mut Context<Self>) {
        let panel = self.active_panel();
        let selected = panel.selected_entry();
        let (path, wants_text, wants_dims) = match selected {
            Some(entry) if panel.archive.is_none() && !entry.is_dir() => {
                let wants_text = is_text_ext(&entry.ext);
                let wants_dims = kind_of(entry) == FileKind::Image;
                (Some(panel.dir.join(&*entry.name)), wants_text, wants_dims)
            }
            _ => (None, false, false),
        };
        let Some(path) = path else {
            if self.preview_text.is_some() || self.preview_dims.is_some() || self.preview_request.is_some() {
                self.preview_text = None;
                self.preview_dims = None;
                self.preview_request = None;
            }
            return;
        };
        if self.preview_request.as_ref() == Some(&path) {
            return;
        }
        let text_known = !wants_text || self.preview_text.as_ref().is_some_and(|(p, _)| *p == path);
        let dims_known = !wants_dims || self.preview_dims.as_ref().is_some_and(|(p, _)| *p == path);
        if text_known && dims_known {
            return;
        }
        self.preview_text = None;
        self.preview_dims = None;
        self.preview_request = Some(path.clone());
        cx.spawn(async move |this, cx| {
            let read_path = path.clone();
            let (text, dims) = cx
                .background_executor()
                .spawn(async move {
                    let text = if wants_text { read_text_preview(&read_path) } else { String::new() };
                    let dims = if wants_dims { rf_win::look::decode::dimensions(&read_path) } else { None };
                    (text, dims)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.preview_request.as_ref() == Some(&path) {
                    this.preview_request = None;
                }
                if wants_text {
                    this.preview_text = Some((path.clone(), text));
                }
                if let Some(dims) = dims {
                    this.preview_dims = Some((path, dims));
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------------------------
    // Drawing.

    /// The address row: the segments of the path, each one a step back up, as Explorer's
    /// breadcrumbs are.
    fn render_breadcrumbs(&self, cx: &mut Context<Self>) -> AnyElement {
        let (fg, muted, hover, accent) = {
            let theme = cx.theme();
            (theme.foreground, theme.muted_foreground, theme.button_hover, theme.accent)
        };
        let panel = self.active_panel();
        if let Some(archive) = &panel.archive {
            let mut label = archive.path.display().to_string();
            if !archive.prefix.is_empty() {
                label.push_str("  ›  /");
                label.push_str(archive.prefix.trim_end_matches('/'));
            }
            return h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::FileArchive).size(px(15.)).text_color(accent))
                .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().text_sm().child(label))
                .into_any_element();
        }

        let dir = panel.dir.clone();
        let mut segments: Vec<(String, PathBuf)> = Vec::new();
        let mut acc = PathBuf::new();
        for component in dir.components() {
            acc.push(component.as_os_str());
            let label = match component {
                Component::RootDir => "/".to_string(),
                other => other.as_os_str().to_string_lossy().into_owned(),
            };
            segments.push((label, acc.clone()));
        }
        let (tab, panel_index) = (self.active_tab, self.tab().active);
        let count = segments.len();
        let mut row = h_flex().flex_1().min_w_0().items_center().gap_0p5().overflow_hidden();
        for (index, (label, target)) in segments.into_iter().enumerate() {
            if index > 0 {
                row = row.child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(muted).flex_shrink_0());
            }
            let last = index + 1 == count;
            row = row.child(
                div()
                    .id(("crumb", index))
                    .h(px(24.))
                    .px_1p5()
                    .flex_shrink_0()
                    .max_w(px(220.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .overflow_hidden()
                    .text_sm()
                    .text_color(if last { fg } else { muted })
                    .when(last, |d| d.font_weight(gpui_kit::FontWeight::SEMIBOLD))
                    .hover(move |s| s.bg(hover))
                    .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
                    .on_click(cx.listener(move |this, _, _, cx| this.go(tab, panel_index, target.clone(), cx))),
            );
        }
        row.into_any_element()
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (border, muted, accent, hover, tab_bar, tab_active, tab_active_fg) = {
            let theme = cx.theme();
            (
                theme.title_bar_border,
                theme.muted_foreground,
                theme.accent,
                theme.button_hover,
                theme.tab_bar,
                theme.tab_active,
                theme.tab_active_foreground,
            )
        };
        let mut children: Vec<AnyElement> = Vec::new();
        children.push(
            h_flex()
                .h(px(26.))
                .px_2()
                .items_center()
                .child(Icon::new(IconName::FolderOpen).size(px(16.)).text_color(accent))
                .into_any_element(),
        );
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active_tab;
            let panel = &tab.panels[tab.active];
            let archive = panel.archive.is_some();
            let label = panel
                .archive
                .as_ref()
                .and_then(|a| a.path.file_name())
                .or_else(|| panel.dir.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| panel.dir.display().to_string());
            children.push(
                h_flex()
                    .id(("tab", index))
                    .h(px(26.))
                    .px_3()
                    .gap_1p5()
                    .items_center()
                    .rounded_t(px(6.))
                    .cursor_pointer()
                    .text_xs()
                    .when(active, |d| {
                        d.bg(tab_active).text_color(tab_active_fg).border_t_2().border_color(accent)
                    })
                    .when(!active, |d| d.text_color(muted).hover(move |s| s.bg(hover)))
                    .child(Icon::new(if archive { IconName::FileArchive } else { IconName::Folder }).size(px(13.)))
                    .child(div().max_w(px(180.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
                    .child(
                        div()
                            .id(("tab-close", index))
                            .size(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.))
                            .hover(move |s| s.bg(hover))
                            .child(Icon::new(IconName::X).size(px(11.)))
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
        children.push(
            div()
                .id("tab-new")
                .size(px(22.))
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
        h_flex()
            .h(px(32.))
            .flex_shrink_0()
            .items_end()
            .gap_1()
            .px_2()
            .bg(tab_bar)
            .border_b_1()
            .border_color(border)
            .children(children)
            .into_any_element()
    }

    fn render_nav_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (border, fg, accent, input_bg) = {
            let theme = cx.theme();
            (theme.border, theme.foreground, theme.accent, theme.background)
        };
        let active = self.active_panel();
        let can_back = active.archive.is_some() || active.history_at > 0;
        let can_forward = active.archive.is_none() && active.history_at + 1 < active.history.len();
        let can_up = active.archive.is_some() || active.dir.parent().is_some();
        let path_icon = if active.archive.is_some() { IconName::FileArchive } else { IconName::FolderOpen };
        let grid = self.view == ViewMode::Grid;
        h_flex()
            .h(px(36.))
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_2()
            .border_b_1()
            .border_color(border)
            .child(tool_button("back", IconName::ArrowLeft, "Atrás  (Alt+Izquierda)", can_back, false, cx, |this, cx| {
                let (tab, panel) = (this.active_tab, this.tab().active);
                this.back(tab, panel, cx)
            }))
            .child(tool_button("forward", IconName::ArrowRight, "Adelante  (Alt+Derecha)", can_forward, false, cx, |this, cx| {
                let (tab, panel) = (this.active_tab, this.tab().active);
                this.forward(tab, panel, cx)
            }))
            .child(tool_button("up", IconName::ArrowUp, "Subir  (Retroceso)", can_up, false, cx, |this, cx| {
                let (tab, panel) = (this.active_tab, this.tab().active);
                this.up(tab, panel, cx)
            }))
            .child(tool_button("refresh", IconName::RefreshCw, "Actualizar  (Ctrl+R)", true, false, cx, |this, cx| {
                this.refresh(cx)
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .mx_2()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(6.))
                    .bg(input_bg)
                    .border_1()
                    .border_color(border)
                    .gap_1()
                    .items_center()
                    .text_sm()
                    .text_color(fg)
                    .child(Icon::new(path_icon).size(px(14.)).text_color(accent).flex_shrink_0())
                    .child(self.render_breadcrumbs(cx)),
            )
            .child(tool_button(
                "view-details",
                IconName::List,
                "Detalles",
                true,
                !grid,
                cx,
                |this, cx| this.set_view(ViewMode::Details, cx),
            ))
            .child(tool_button(
                "view-grid",
                IconName::LayoutGrid,
                "Iconos grandes",
                true,
                grid,
                cx,
                |this, cx| this.set_view(ViewMode::Grid, cx),
            ))
            .child(tool_button("shortcuts", IconName::Info, "Atajos de teclado  (F1)", true, false, cx, |this, cx| {
                this.open_shortcuts(cx)
            }))
            .into_any_element()
    }

    fn render_command_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (border, accent, list_active) = {
            let theme = cx.theme();
            (theme.border, theme.accent, theme.list_active)
        };
        let active = self.active_panel();
        let in_archive = active.archive.is_some();
        let has_selection = active.selected.is_some();
        let has_clipboard = self.clipboard.is_some();
        h_flex()
            .h(px(34.))
            .flex_shrink_0()
            .items_center()
            .gap_0p5()
            .px_2()
            .border_b_1()
            .border_color(border)
            .child(action_button(
                "new-folder",
                IconName::FolderPlus,
                "Nueva carpeta",
                "Nueva carpeta  (Ctrl+Shift+N)",
                !in_archive,
                false,
                cx,
                |this, window, cx| this.open_new_folder(window, cx),
            ))
            .child(action_button(
                "rename",
                IconName::Pencil,
                "Renombrar",
                "Renombrar  (F2)",
                !in_archive && has_selection,
                false,
                cx,
                |this, window, cx| this.open_rename(window, cx),
            ))
            .child(action_button(
                "delete",
                IconName::Trash,
                "Eliminar",
                "Mover a la papelera  (Supr)",
                !in_archive && has_selection,
                false,
                cx,
                |this, _window, cx| this.trash_selected(cx),
            ))
            .child(separator(border))
            .child(action_button(
                "copy",
                IconName::Copy,
                "Copiar",
                "Copiar  (Ctrl+C)",
                !in_archive && has_selection,
                false,
                cx,
                |this, _window, cx| this.copy_selection(false, cx),
            ))
            .child(action_button(
                "cut",
                IconName::Scissors,
                "Cortar",
                "Cortar  (Ctrl+X)",
                !in_archive && has_selection,
                false,
                cx,
                |this, _window, cx| this.copy_selection(true, cx),
            ))
            .child(action_button(
                "paste",
                IconName::ClipboardPaste,
                "Pegar",
                "Pegar  (Ctrl+V)",
                !in_archive && has_clipboard,
                false,
                cx,
                |this, _window, cx| this.paste(cx),
            ))
            .child(separator(border))
            .child(action_button(
                "terminal",
                IconName::Terminal,
                "Terminal",
                "Abrir terminal aquí  (F4)",
                true,
                false,
                cx,
                |this, _window, cx| this.open_terminal(cx),
            ))
            .when(in_archive, |d| {
                d.child(action_button(
                    "extract",
                    IconName::Archive,
                    "Extraer",
                    "Extraer el comprimido  (F7)",
                    true,
                    false,
                    cx,
                    |this, _window, cx| this.extract_archive(cx),
                ))
            })
            .child(div().flex_1())
            .child(
                action_button(
                    "hidden",
                    if self.show_hidden { IconName::Eye } else { IconName::EyeOff },
                    "Ocultos",
                    "Mostrar u ocultar archivos ocultos  (Ctrl+H)",
                    true,
                    self.show_hidden,
                    cx,
                    |this, _window, cx| this.toggle_hidden(cx),
                )
                .into_any_element(),
            )
            .child(action_button(
                "dual",
                IconName::Columns2,
                "Doble panel",
                "Doble panel  (F3)",
                true,
                self.dual,
                cx,
                |this, _window, cx| this.toggle_dual(cx),
            ))
            .child(action_button(
                "preview",
                IconName::PanelRight,
                "Vista previa",
                "Mostrar u ocultar la vista previa  (Ctrl+P)",
                true,
                self.show_preview,
                cx,
                |this, _window, cx| this.toggle_preview(cx),
            ))
            .child(action_button(
                "theme",
                if self.dark { IconName::Sun } else { IconName::Moon },
                "Tema",
                "Cambiar entre tema oscuro y claro",
                true,
                false,
                cx,
                |this, _window, cx| this.toggle_theme(cx),
            ))
            .when_some(self.job.clone(), |d, job| {
                let pct = if job.total == 0 { 0 } else { (job.done * 100 / job.total).min(100) };
                d.child(separator(border)).child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .child(format!("{} · {pct}%", job.label))
                        .child(
                            div().w(px(90.)).h(px(4.)).rounded(px(2.)).bg(list_active).child(
                                div().w(px(0.9 * pct as f32)).h_full().rounded(px(2.)).bg(accent),
                            ),
                        ),
                )
            })
            .into_any_element()
    }

    /// The places and mounted devices beside the panels, as the Windows window has them. A
    /// click goes there in the panel that has the focus.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (muted, hover, selection, accent, sidebar, sidebar_border, sidebar_fg) = {
            let theme = cx.theme();
            (
                theme.muted_foreground,
                theme.button_hover,
                theme.sidebar_accent,
                theme.accent,
                theme.sidebar,
                theme.sidebar_border,
                theme.sidebar_foreground,
            )
        };
        let (tab, panel) = (self.active_tab, self.tab().active);
        let current = &self.active_panel().dir;

        let section = |label: &'static str| {
            div()
                .px_3()
                .pt_3()
                .pb_1()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(label)
                .into_any_element()
        };
        let row = |id: (&'static str, usize),
                   icon: IconName,
                   color: gpui_kit::Hsla,
                   label: String,
                   sub: Option<String>,
                   here: bool| {
            h_flex()
                .id(id)
                .mx_2()
                .h(px(if sub.is_some() { 34. } else { 28. }))
                .px_2()
                .gap_2()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .text_sm()
                .text_color(sidebar_fg)
                .when(here, |d| d.bg(selection))
                .hover(move |s| s.bg(hover))
                .child(Icon::new(icon).size(px(15.)).text_color(color))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
                        .when_some(sub, |d, sub| {
                            d.child(div().text_xs().text_color(muted).overflow_hidden().whitespace_nowrap().text_ellipsis().child(sub))
                        }),
                )
        };

        let mut children: Vec<AnyElement> = Vec::new();
        children.push(
            h_flex()
                .h(px(34.))
                .flex_shrink_0()
                .px_3()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(sidebar_border)
                .child(Icon::new(IconName::FolderOpen).size(px(15.)).text_color(accent))
                .child(div().text_sm().font_weight(gpui_kit::FontWeight::SEMIBOLD).child("rustyfiles"))
                .into_any_element(),
        );
        children.push(section("Acceso rápido"));
        let home_path = home();
        let home_here = *current == home_path;
        children.push(row(("place-home", 0), IconName::House, accent, "Inicio".to_string(), None, home_here).on_click(
            cx.listener(move |this, _, _, cx| this.go(tab, panel, home_path.clone(), cx)),
        ).into_any_element());
        for (index, (name, path, icon)) in self.places.iter().enumerate() {
            let here = path == current;
            let target = path.clone();
            children.push(
                row(("place", index), *icon, accent, name.clone(), None, here)
                    .on_click(cx.listener(move |this, _, _, cx| this.go(tab, panel, target.clone(), cx)))
                    .into_any_element(),
            );
        }

        children.push(section("Este equipo"));
        for (index, drive) in self.drives.iter().enumerate() {
            let here = drive.root == *current;
            let target = drive.root.clone();
            let icon = drive_icon(drive.kind);
            let label = drive_label(drive);
            let sub = (drive.total > 0).then(|| format!("{} libres de {}", format_size_es(drive.free), format_size_es(drive.total)));
            children.push(
                row(("drive", index), icon, muted, label, sub, here)
                    .on_click(cx.listener(move |this, _, _, cx| this.go(tab, panel, target.clone(), cx)))
                    .into_any_element(),
            );
        }

        children.push(section("Accesos rápidos"));
        for (index, (icon, label, path)) in quick_places().into_iter().enumerate() {
            let here = path == *current;
            let target = path;
            children.push(
                row(("quick", index), icon, muted, label, None, here)
                    .on_click(cx.listener(move |this, _, _, cx| this.go(tab, panel, target.clone(), cx)))
                    .into_any_element(),
            );
        }

        let clipboard = self.clipboard.as_ref().map(|c| {
            let verb = if c.cut { "cortados" } else { "copiados" };
            format!("{} {verb}", c.paths.len())
        });
        children.push(
            v_flex()
                .mt_auto()
                .flex_shrink_0()
                .p_2()
                .gap_0p5()
                .border_t_1()
                .border_color(sidebar_border)
                .child(footer_button(
                    "footer-shortcuts",
                    IconName::Keyboard,
                    "Atajos de teclado",
                    "F1",
                    cx,
                    |this, cx| this.open_shortcuts(cx),
                ))
                .child(footer_button(
                    "footer-theme",
                    if self.dark { IconName::Sun } else { IconName::Moon },
                    if self.dark { "Tema claro" } else { "Tema oscuro" },
                    "",
                    cx,
                    |this, cx| this.toggle_theme(cx),
                ))
                .when_some(clipboard, |d, text| d.child(div().px_2().pt_1().text_xs().text_color(accent).child(text)))
                .into_any_element(),
        );

        v_flex()
            .id("sidebar")
            .w(px(210.))
            .h_full()
            .flex_shrink_0()
            .bg(sidebar)
            .border_r_1()
            .border_color(sidebar_border)
            .overflow_y_scrollbar()
            .children(children)
            .into_any_element()
    }

    fn sort_arrow(sort: SortSpec, key: SortKey) -> &'static str {
        if sort.key != key {
            ""
        } else if sort.dir == rf_core::sort::SortDir::Asc {
            " ▲"
        } else {
            " ▼"
        }
    }

    fn render_details(
        &self,
        panel: &Panel,
        tab_index: usize,
        panel_index: usize,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fg, muted, accent, hover, selection, border, head, head_fg, active_border, even) = {
            let theme = cx.theme();
            (
                theme.foreground,
                theme.muted_foreground,
                theme.accent,
                theme.list_hover,
                theme.list_active,
                theme.border,
                theme.table_head,
                theme.table_head_foreground,
                theme.list_active_border,
                theme.table_even,
            )
        };
        let sort = panel.sort;
        let column = |id: (&'static str, usize),
                      label: &'static str,
                      key: SortKey,
                      width: Option<f32>,
                      right: bool,
                      cx: &mut Context<Self>| {
            div()
                .id(id)
                .h_full()
                .flex()
                .items_center()
                .px_1()
                .rounded(px(3.))
                .text_xs()
                .text_color(head_fg)
                .hover(move |s| s.bg(hover))
                .when(right, |d| d.justify_end())
                .when_some(width, |d, w| d.w(px(w)))
                .when(width.is_none(), |d| d.flex_1())
                .child(format!("{label}{}", Self::sort_arrow(sort, key)))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_sort(tab_index, panel_index, key, cx)))
        };
        let header = h_flex()
            .h(px(24.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .bg(head)
            .border_b_1()
            .border_color(border)
            .child(div().w(px(20.)))
            .child(column(("sort-name", tab_index * 2 + panel_index), "Nombre", SortKey::Name, None, false, cx))
            .when(!compact, |d| {
                d.child(column(("sort-type", tab_index * 2 + panel_index), "Tipo", SortKey::Type, Some(120.), false, cx))
            })
            .child(column(
                ("sort-size", tab_index * 2 + panel_index),
                "Tamaño",
                SortKey::Size,
                Some(if compact { 80. } else { 90. }),
                true,
                cx,
            ))
            .child(column(
                ("sort-modified", tab_index * 2 + panel_index),
                "Modificado",
                SortKey::Modified,
                Some(if compact { 118. } else { 150. }),
                true,
                cx,
            ));

        let visible = panel.visible(self.show_hidden);
        let mut rows: Vec<AnyElement> = Vec::new();
        for (position, index) in visible.into_iter().enumerate() {
            let entry = &panel.entries[index];
            let selected = panel.selected == Some(index);
            let kind = kind_of(entry);
            let icon = kind_icon(kind);
            let color = kind_color(kind, accent, muted);
            let name = entry.shown().to_string();
            let type_label = kind_label(kind);
            let file_size = if entry.is_dir() { String::new() } else { format_size_es(entry.size) };
            let modified = format_date_es(entry.modified_ms);
            let path = panel.dir.join(&*entry.name);
            let thumb = (!entry.is_dir() && panel.archive.is_none())
                .then(|| self.thumbs.get(&(path.clone(), THUMB_ROW)).cloned().flatten())
                .flatten();
            let no_thumb = thumb.is_none();
            rows.push(
                h_flex()
                    .id(("entry", tab_index * 100_000 + panel_index * 10_000 + index))
                    .h(px(ROW_H))
                    .flex_shrink_0()
                    .px_2()
                    .gap_1()
                    .items_center()
                    .text_sm()
                    .text_color(fg)
                    .when(position % 2 == 1, |d| d.bg(even))
                    .when(selected, |d| d.bg(selection))
                    .border_l_2()
                    .border_color(if selected { active_border } else { gpui_kit::hsla(0., 0., 0., 0.) })
                    .hover(move |s| s.bg(hover))
                    .child(
                        div()
                            .w(px(20.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when_some(thumb, |d, picture| {
                                d.child(img(picture).size(px(18.)).object_fit(ObjectFit::Contain))
                            })
                            .when(no_thumb, |d| d.child(Icon::new(icon).size(px(15.)).text_color(color))),
                    )
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name))
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .w(px(120.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(muted)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(type_label),
                        )
                    })
                    .child(
                        div()
                            .w(px(if compact { 80. } else { 90. }))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .text_right()
                            .child(file_size),
                    )
                    .child(
                        div()
                            .w(px(if compact { 118. } else { 150. }))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .text_right()
                            .child(modified),
                    )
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
            rows.push(self.empty_state(panel, muted));
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(
                v_flex()
                    .id(("details", tab_index * 2 + panel_index))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_grid(&self, panel: &Panel, tab_index: usize, panel_index: usize, cx: &mut Context<Self>) -> AnyElement {
        let (fg, muted, accent, hover, selection, border, active_border, tile_bg) = {
            let theme = cx.theme();
            (
                theme.foreground,
                theme.muted_foreground,
                theme.accent,
                theme.list_hover,
                theme.list_active,
                theme.border,
                theme.list_active_border,
                theme.muted,
            )
        };
        let visible = panel.visible(self.show_hidden);
        let mut tiles: Vec<AnyElement> = Vec::new();
        for index in visible {
            let entry = &panel.entries[index];
            let selected = panel.selected == Some(index);
            let kind = kind_of(entry);
            let icon = kind_icon(kind);
            let color = kind_color(kind, accent, muted);
            let name = entry.shown().to_string();
            let path = panel.dir.join(&*entry.name);
            let thumb = (!entry.is_dir() && panel.archive.is_none())
                .then(|| self.thumbs.get(&(path.clone(), THUMB_GRID)).cloned().flatten())
                .flatten();
            let no_thumb = thumb.is_none();
            tiles.push(
                v_flex()
                    .id(("tile", tab_index * 100_000 + panel_index * 10_000 + index))
                    .w(px(120.))
                    .h(px(128.))
                    .p_1p5()
                    .gap_1()
                    .items_center()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(fg)
                    .border_2()
                    .border_color(if selected { active_border } else { gpui_kit::hsla(0., 0., 0., 0.) })
                    .when(selected, |d| d.bg(selection))
                    .hover(move |s| s.bg(hover))
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .rounded(px(6.))
                            .bg(tile_bg)
                            .border_1()
                            .border_color(if selected { active_border } else { border })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when_some(thumb, |d, picture| {
                                d.child(img(picture).max_w_full().max_h_full().p_1().object_fit(ObjectFit::Contain))
                            })
                            .when(no_thumb, |d| d.child(Icon::new(icon).size(px(40.)).text_color(color))),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(28.))
                            .text_center()
                            .line_height(px(14.))
                            .line_clamp(2)
                            .overflow_hidden()
                            .child(name),
                    )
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
        if tiles.is_empty() {
            tiles.push(self.empty_state(panel, muted));
        }
        h_flex()
            .id(("grid", tab_index * 2 + panel_index))
            .flex_1()
            .min_h_0()
            .p_3()
            .gap_2()
            .flex_wrap()
            .items_start()
            .content_start()
            .overflow_y_scrollbar()
            .border_t_1()
            .border_color(border)
            .children(tiles)
            .into_any_element()
    }

    fn empty_state(&self, panel: &Panel, muted: gpui_kit::Hsla) -> AnyElement {
        let message = if panel.loading {
            "Leyendo…"
        } else if !panel.filter.is_empty() {
            "Sin coincidencias para el filtro"
        } else if panel.archive.is_some() {
            "Este archivo comprimido está vacío"
        } else {
            "Esta carpeta está vacía"
        };
        v_flex()
            .size_full()
            .min_h(px(160.))
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(muted)
            .child(Icon::new(IconName::FolderOpen).size(px(40.)))
            .child(div().child(message))
            .into_any_element()
    }

    fn render_panel(&self, tab_index: usize, panel_index: usize, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.tabs[tab_index].panels[panel_index];
        let active = self.tabs[tab_index].active == panel_index;
        let (bg, fg, muted, border, accent, hover, selection, danger) = {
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
            )
        };
        let path_label = match &panel.archive {
            Some(archive) => {
                let mut label = archive.path.display().to_string();
                if !archive.prefix.is_empty() {
                    label.push_str("  ›  /");
                    label.push_str(archive.prefix.trim_end_matches('/'));
                }
                label
            }
            None => panel.dir.display().to_string(),
        };
        let filter = panel.filter.clone();
        let archive_open = panel.archive.is_some();

        let header = v_flex()
            .flex_shrink_0()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .h(px(24.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .when(active, |d| d.bg(selection))
                    .child(
                        Icon::new(if archive_open { IconName::FileArchive } else { IconName::FolderOpen })
                            .size(px(13.))
                            .text_color(accent),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .text_color(muted)
                            .child(path_label),
                    )
                    .when(active && self.dual, |d| {
                        d.child(
                            div()
                                .px_1p5()
                                .h(px(16.))
                                .rounded(px(3.))
                                .bg(accent)
                                .text_xs()
                                .child("Activo"),
                        )
                    })
                    .when(!filter.is_empty(), |d| {
                        d.child(
                            h_flex()
                                .px_2()
                                .h(px(18.))
                                .rounded(px(4.))
                                .bg(hover)
                                .text_xs()
                                .text_color(muted)
                                .child(format!("Filtro: {filter}")),
                        )
                    }),
            )
            .child(
                h_flex()
                    .h(px(20.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .items_center()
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
                                "Filtro rápido: escriba, o pulse /".to_string()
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

        let body = match self.view {
            ViewMode::Details => self.render_details(panel, tab_index, panel_index, compact, cx),
            ViewMode::Grid => self.render_grid(panel, tab_index, panel_index, cx),
        };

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
            .when(panel_index > 0, |d| d.border_l_1().border_color(border))
            .when(active && self.dual, |d| d.border_t_1().border_color(accent))
            .child(header)
            .child(body)
            .children(status)
            .into_any_element()
    }

    /// The details pane: a large picture, the properties of the selected entry and, for a text
    /// file, its first lines.
    fn render_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let (fg, muted, border, accent, sidebar, hover, mono, tile) = {
            let theme = cx.theme();
            (
                theme.foreground,
                theme.muted_foreground,
                theme.border,
                theme.accent,
                theme.sidebar,
                theme.button_hover,
                theme.mono_font_family.clone(),
                theme.muted,
            )
        };
        let panel = self.active_panel();
        let selected = panel.selected_entry();
        let in_archive = panel.archive.is_some();
        let path = selected.and_then(|e| (!in_archive).then(|| panel.dir.join(&*e.name)));
        let thumb = path
            .as_ref()
            .and_then(|p| self.thumbs.get(&(p.clone(), THUMB_PREVIEW)).cloned().flatten());
        let no_thumb = thumb.is_none();
        let text = path
            .as_ref()
            .and_then(|p| self.preview_text.as_ref().filter(|(tp, _)| tp == p).map(|(_, text)| text.clone()));
        let dims = path
            .as_ref()
            .and_then(|p| self.preview_dims.as_ref().filter(|(dp, _)| dp == p).map(|(_, dims)| *dims));

        let header = h_flex()
            .h(px(28.))
            .flex_shrink_0()
            .px_3()
            .items_center()
            .border_b_1()
            .border_color(border)
            .text_xs()
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .text_color(muted)
            .child(div().flex_1().child("Vista previa"))
            .child(
                div()
                    .id("preview-close")
                    .size(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(Icon::new(IconName::X).size(px(12.)))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx))),
            );

        let body: AnyElement = match selected {
            Some(entry) => {
                let kind = kind_of(entry);
                let icon = kind_icon(kind);
                let color = kind_color(kind, accent, muted);
                let name = entry.shown().to_string();
                let type_text = type_line(entry);
                let file_size = if entry.is_dir() { "—".to_string() } else { format_size_es(entry.size) };
                let modified = format_date_long_es(entry.modified_ms);
                let full_path = if in_archive {
                    format!(
                        "{}  ›  /{}",
                        panel.archive.as_ref().map(|a| a.path.display().to_string()).unwrap_or_default(),
                        entry.name
                    )
                } else {
                    panel.dir.join(&*entry.name).display().to_string()
                };
                let mut details = v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .p_3()
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .w_full()
                            .h(px(170.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .bg(tile)
                            .border_1()
                            .border_color(border)
                            .when_some(thumb, |d, picture| {
                                d.child(img(picture).max_w_full().max_h_full().p_2().object_fit(ObjectFit::Contain))
                            })
                            .when(no_thumb, |d| {
                                d.child(Icon::new(icon).size(px(56.)).text_color(color))
                            }),
                    )
                    .child(div().text_sm().font_weight(gpui_kit::FontWeight::SEMIBOLD).text_color(fg).child(name))
                    .child(
                        v_flex()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(property_row("Tipo", type_text, muted, fg, border))
                            .child(property_row("Tamaño", file_size, muted, fg, border))
                            .when_some(dims, |d, (w, h)| {
                                d.child(property_row("Dimensiones", format!("{w} × {h} px"), muted, fg, border))
                            })
                            .child(property_row("Modificado", modified, muted, fg, border))
                            .child(property_row("Ruta", full_path, muted, fg, border)),
                    );
                if let Some(text) = text.filter(|t| !t.is_empty()) {
                    details = details.child(
                        v_flex()
                            .gap_1()
                            .child(div().text_xs().text_color(muted).child("Primeras líneas"))
                            .child(
                                div()
                                    .p_2()
                                    .rounded(px(4.))
                                    .bg(tile)
                                    .font_family(mono)
                                    .text_size(px(11.))
                                    .text_color(fg)
                                    .child(text),
                            ),
                    );
                }
                details.into_any_element()
            }
            None => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4()
                .text_center()
                .text_color(muted)
                .child(Icon::new(IconName::FileSearch).size(px(36.)))
                .child(div().text_xs().child("Seleccione un archivo para ver su vista previa"))
                .into_any_element(),
        };

        v_flex()
            .w(px(280.))
            .h_full()
            .flex_shrink_0()
            .bg(sidebar)
            .border_l_1()
            .border_color(border)
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (muted, fg, border, danger, accent, selection, status_bg) = {
            let theme = cx.theme();
            (
                theme.muted_foreground,
                theme.foreground,
                theme.status_bar_border,
                theme.danger,
                theme.accent,
                theme.list_active,
                theme.status_bar,
            )
        };
        let panel = self.active_panel();
        let count = panel.visible(self.show_hidden).len();
        let total = panel.entries.len();
        let selected = panel.selected_entry();
        let selected_text = selected.map(|e| {
            let size = if e.is_dir() { String::new() } else { format!(" · {}", format_size_es(e.size)) };
            format!("{}{size}", e.shown())
        });
        let clipboard = self.clipboard.as_ref().map(|c| {
            let verb = if c.cut { "cortados" } else { "copiados" };
            format!("{} {verb}", c.paths.len())
        });
        let free = self
            .drives
            .iter()
            .filter(|d| panel.dir.starts_with(&d.root))
            .max_by_key(|d| d.root.as_os_str().len())
            .map(|d| d.free)
            .filter(|free| *free > 0);
        h_flex()
            .h(px(26.))
            .flex_shrink_0()
            .px_3()
            .gap_4()
            .items_center()
            .bg(status_bg)
            .border_t_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .child(items_es(count))
            .when(count != total, |d| d.child(format!("de {total}")))
            .when_some(selected_text, |d, text| d.child(div().text_color(fg).child(text)))
            .child(div().flex_1())
            .when_some(self.status.clone(), |d, message| d.child(div().text_color(danger).child(message)))
            .when_some(clipboard, |d, text| d.child(text))
            .when_some(free, |d, free| d.child(format!("{} libres", format_size_es(free))))
            .when_some(self.job.clone(), |d, job| {
                let pct = if job.total == 0 { 0 } else { (job.done * 100 / job.total).min(100) };
                d.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(format!("{} · {pct}%", job.label))
                        .child(
                            div().w(px(110.)).h(px(4.)).rounded(px(2.)).bg(selection).child(
                                div().w(px(1.1 * pct as f32)).h_full().rounded(px(2.)).bg(accent),
                            ),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (fg, muted, border, card, hover, accent, accent_fg, danger) = {
            let theme = cx.theme();
            (
                theme.foreground,
                theme.muted_foreground,
                theme.border,
                theme.popover,
                theme.button_hover,
                theme.accent,
                theme.accent_foreground,
                theme.danger,
            )
        };
        let overlay = self.overlay.as_ref()?;
        let (title, message, input): (&str, &str, Option<&Entity<InputState>>) = match overlay {
            Overlay::Rename { input, .. } => ("Renombrar", "Escriba el nuevo nombre:", Some(input)),
            Overlay::NewFolder { input } => ("Nueva carpeta", "Escriba el nombre de la carpeta:", Some(input)),
            Overlay::ConfirmDelete { .. } => ("¿Eliminar de forma permanente?", "Estos elementos no irán a la papelera:", None),
            Overlay::Shortcuts => ("Atajos de teclado", "Todo lo que la ventana sabe hacer:", None),
        };
        let count = match overlay {
            Overlay::ConfirmDelete { paths } => paths.len(),
            _ => 0,
        };
        let is_delete = matches!(overlay, Overlay::ConfirmDelete { .. });
        let is_shortcuts = matches!(overlay, Overlay::Shortcuts);
        let confirm = if is_delete { "Eliminar" } else { "Aplicar" };

        let mut dialog = v_flex()
            .w(px(if is_shortcuts { 520. } else { 440. }))
            .gap_3()
            .p_5()
            .rounded(px(10.))
            .bg(card)
            .border_1()
            .border_color(border)
            .text_color(fg)
            .child(div().text_lg().font_weight(gpui_kit::FontWeight::SEMIBOLD).child(title))
            .child(div().text_sm().text_color(muted).child(message))
            .when(count > 0, |d| d.child(div().text_sm().child(selected_es(count))))
            .when_some(input, |d, input| d.child(Input::new(input)));
        if is_shortcuts {
            let shortcuts: [(&str, &str); 19] = [
                ("Ctrl+T", "Nueva pestaña"),
                ("Ctrl+W", "Cerrar pestaña"),
                ("Ctrl+Tab", "Cambiar de pestaña"),
                ("F3 / Ctrl+Shift+D", "Doble panel"),
                ("F5 / F6", "Copiar / mover al otro panel"),
                ("F2", "Renombrar"),
                ("Supr", "Mover a la papelera"),
                ("Mayús+Supr", "Eliminar permanentemente"),
                ("Ctrl+C / X / V", "Copiar / cortar / pegar"),
                ("Ctrl+Shift+N", "Nueva carpeta"),
                ("Ctrl+Shift+T", "Abrir terminal"),
                ("Ctrl+F o /", "Filtro rápido"),
                ("Ctrl+H", "Archivos ocultos"),
                ("Ctrl+P", "Vista previa"),
                ("Ctrl+R", "Actualizar"),
                ("F7", "Extraer el comprimido"),
                ("Alt+Izq / Der", "Atrás / adelante"),
                ("Retroceso", "Subir"),
                ("F1", "Esta ayuda"),
            ];
            let mut grid = v_flex().gap_1();
            for (key, action) in shortcuts {
                grid = grid.child(
                    h_flex()
                        .gap_3()
                        .text_xs()
                        .child(div().w(px(150.)).flex_shrink_0().text_color(accent).child(key))
                        .child(div().text_color(fg).child(action)),
                );
            }
            dialog = dialog.child(grid);
        }
        let footer = h_flex()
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
                    .child(if is_shortcuts { "Cerrar" } else { "Cancelar" })
                    .on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))),
            )
            .when(!is_shortcuts, |d| {
                d.child(
                    div()
                        .id("overlay-ok")
                        .px_4()
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .bg(if is_delete { danger } else { accent })
                        .text_color(accent_fg)
                        .child(confirm)
                        .on_click(cx.listener(|this, _, window, cx| this.confirm_overlay(window, cx))),
                )
            });
        Some(
            v_flex()
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .bg(hsla(0., 0., 0., 0.38))
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        this.close_overlay(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(dialog.child(footer))
                .into_any_element(),
        )
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.request_thumbs(cx);
        self.request_preview(cx);

        let (bg, fg, font_family, font_size) = {
            let theme = cx.theme();
            (theme.background, theme.foreground, theme.font_family.clone(), theme.font_size)
        };
        let viewport = f32::from(window.viewport_size().width);
        let show_sidebar = viewport >= 700.;
        let show_preview = self.show_preview && viewport >= 900.;

        let tab_bar = self.render_tab_bar(cx);
        let nav_bar = self.render_nav_bar(cx);
        let command_bar = self.render_command_bar(cx);

        let compact = self.dual || viewport < 1000.;
        let mut panels: Vec<AnyElement> = Vec::new();
        if self.dual {
            panels.push(self.render_panel(self.active_tab, 0, compact, cx));
            panels.push(self.render_panel(self.active_tab, 1, compact, cx));
        } else {
            panels.push(self.render_panel(self.active_tab, self.tab().active, compact, cx));
        }
        let content = h_flex()
            .flex_1()
            .min_h_0()
            .when(show_sidebar, |d| d.child(self.render_sidebar(cx)))
            .children(panels)
            .when(show_preview, |d| d.child(self.render_preview(cx)));

        let status_bar = self.render_status_bar(cx);
        let overlay = self.render_overlay(cx);

        v_flex()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .font_family(font_family)
            .text_size(font_size)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .child(tab_bar)
            .child(nav_bar)
            .child(command_bar)
            .child(content)
            .child(status_bar)
            .children(overlay)
    }
}

// ---------------------------------------------------------------------------------------------
// Small pieces.

fn separator(color: gpui_kit::Hsla) -> AnyElement {
    div().w(px(1.)).h(px(18.)).mx_1().bg(color).into_any_element()
}

fn property_row(
    label: &'static str,
    value: String,
    muted: gpui_kit::Hsla,
    fg: gpui_kit::Hsla,
    border: gpui_kit::Hsla,
) -> AnyElement {
    h_flex()
        .min_h(px(26.))
        .border_b_1()
        .border_color(border)
        .text_xs()
        .child(div().w(px(84.)).flex_shrink_0().px_2().py_1().text_color(muted).child(label))
        .child(div().flex_1().min_w_0().px_2().py_1().text_color(fg).child(value))
        .into_any_element()
}

/// A sidebar row of the footer: the whole width, a picture, a word and its key.
fn footer_button(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    hint: &'static str,
    cx: &mut Context<Browser>,
    run: impl Fn(&mut Browser, &mut Context<Browser>) + 'static,
) -> AnyElement {
    let (fg, muted, hover) = {
        let theme = cx.theme();
        (theme.foreground, theme.muted_foreground, theme.button_hover)
    };
    h_flex()
        .id(id)
        .h(px(26.))
        .px_2()
        .gap_2()
        .items_center()
        .rounded(px(4.))
        .cursor_pointer()
        .text_xs()
        .text_color(fg)
        .hover(move |s| s.bg(hover))
        .child(Icon::new(icon).size(px(13.)).text_color(muted))
        .child(div().flex_1().child(label))
        .when(!hint.is_empty(), |d| d.child(div().text_color(muted).child(hint)))
        .on_click(cx.listener(move |this, _, _, cx| run(this, cx)))
        .into_any_element()
}

/// The places under the drives: the root of the file system and the Trash, when the desktop
/// has one.
fn quick_places() -> Vec<(IconName, String, PathBuf)> {
    let mut out = vec![(IconName::HardDrive, "Raíz del sistema".to_string(), PathBuf::from("/"))];
    let trash = trash_dir();
    if trash.is_dir() {
        out.push((IconName::Trash, "Papelera".to_string(), trash));
    }
    out
}

fn trash_dir() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(data) => PathBuf::from(data).join("Trash/files"),
        None => home().join(".local/share/Trash/files"),
    }
}

fn tool_button(
    id: &'static str,
    icon: IconName,
    tip: &'static str,
    enabled: bool,
    active: bool,
    cx: &mut Context<Browser>,
    run: impl Fn(&mut Browser, &mut Context<Browser>) + 'static,
) -> AnyElement {
    let (fg, hover, disabled, on) = {
        let theme = cx.theme();
        (theme.foreground, theme.button_hover, theme.muted_foreground, theme.selection)
    };
    let mut button = div()
        .id(id)
        .size(px(28.))
        .flex_shrink_0()
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(w, cx))
        .when(active, |d| d.bg(on))
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)));
    if enabled {
        button = button.text_color(fg).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| run(this, cx)));
    } else {
        button = button.text_color(disabled);
    }
    button.child(Icon::new(icon).size(px(16.))).into_any_element()
}

fn action_button(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    tip: &'static str,
    enabled: bool,
    active: bool,
    cx: &mut Context<Browser>,
    run: impl Fn(&mut Browser, &mut Window, &mut Context<Browser>) + 'static,
) -> AnyElement {
    let (fg, hover, disabled, on) = {
        let theme = cx.theme();
        (theme.foreground, theme.button_hover, theme.muted_foreground, theme.selection)
    };
    let mut button = h_flex()
        .id(id)
        .h(px(30.))
        .px_2()
        .gap_1p5()
        .flex_shrink_0()
        .items_center()
        .rounded(px(6.))
        .text_xs()
        .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(w, cx))
        .when(active, |d| d.bg(on))
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)));
    if enabled {
        button = button
            .text_color(fg)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| run(this, window, cx)));
    } else {
        button = button.text_color(disabled);
    }
    button.child(Icon::new(icon).size(px(13.))).child(label).into_any_element()
}

/// The window's palette: a deep neutral background, one step of elevation for the bars and
/// cards, discreet borders, light text and the blue accent on the selection. Light keeps the
/// toolkit's own theme.
fn apply_theme(dark: bool, cx: &mut gpui_kit::App) {
    use gpui_kit::component::theme::{Theme, ThemeMode};
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    if !dark {
        return;
    }
    let white = |a: f32| gpui_kit::hsla(0., 0., 1., a);
    // The original dark window's accent is Windows' blue (#0078D4); the surfaces around it
    // are neutral near-black greys, one step apart.
    let accent: gpui_kit::Hsla = gpui_kit::rgb(0x0078D4).into();
    let accent_fill = gpui_kit::Hsla { a: 0.28, ..accent };
    let sidebar_accent = gpui_kit::Hsla { a: 0.24, ..accent };
    let input_selection = gpui_kit::Hsla { a: 0.34, ..accent };
    Theme::update(cx, |t| {
        t.background = gpui_kit::rgb(0x121212).into();
        t.foreground = gpui_kit::rgb(0xE8E8E8).into();
        t.border = gpui_kit::rgb(0x2A2A2A).into();
        t.accent = accent;
        t.accent_foreground = gpui_kit::rgb(0xFFFFFF).into();
        t.primary = accent;
        t.primary_foreground = gpui_kit::rgb(0xFFFFFF).into();
        t.ring = accent;
        t.secondary = gpui_kit::rgb(0x1B1B1B).into();
        t.secondary_foreground = gpui_kit::rgb(0xD0D0D0).into();
        t.secondary_hover = white(0.08);
        t.button = gpui_kit::rgb(0x1B1B1B).into();
        t.button_hover = white(0.08);
        t.muted = gpui_kit::rgb(0x1B1B1B).into();
        t.muted_foreground = gpui_kit::rgb(0x9A9A9A).into();
        t.popover = gpui_kit::rgb(0x1B1B1B).into();
        t.popover_foreground = gpui_kit::rgb(0xE8E8E8).into();
        t.input = gpui_kit::rgb(0x333333).into();
        t.selection = input_selection;
        t.colors.list = gpui_kit::rgb(0x121212).into();
        t.list_hover = white(0.06);
        t.list_active = accent_fill;
        t.list_active_border = accent;
        t.list_even = white(0.02);
        t.table_head = gpui_kit::rgb(0x101010).into();
        t.table_head_foreground = gpui_kit::rgb(0xA0A0A0).into();
        t.table_even = white(0.02);
        t.sidebar = gpui_kit::rgb(0x161616).into();
        t.sidebar_accent = sidebar_accent;
        t.sidebar_accent_foreground = gpui_kit::rgb(0xF2F2F2).into();
        t.sidebar_border = gpui_kit::rgb(0x202020).into();
        t.sidebar_foreground = gpui_kit::rgb(0xD0D0D0).into();
        t.tab_bar = gpui_kit::rgb(0x0C0C0C).into();
        t.tab_active = gpui_kit::rgb(0x1B1B1B).into();
        t.tab_active_foreground = gpui_kit::rgb(0xF0F0F0).into();
        t.tab_foreground = gpui_kit::rgb(0x9A9A9A).into();
        t.title_bar = gpui_kit::rgb(0x0C0C0C).into();
        t.title_bar_border = gpui_kit::rgb(0x202020).into();
        t.status_bar = gpui_kit::rgb(0x0C0C0C).into();
        t.status_bar_border = gpui_kit::rgb(0x202020).into();
        t.danger = gpui_kit::rgb(0xE5484D).into();
        t.scrollbar = gpui_kit::rgb(0x121212).into();
        t.scrollbar_thumb = white(0.18);
        t.scrollbar_thumb_hover = white(0.30);
    });
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn place_label(kind: KnownFolder) -> String {
    match kind {
        KnownFolder::Desktop => "Escritorio",
        KnownFolder::Downloads => "Descargas",
        KnownFolder::Documents => "Documentos",
        KnownFolder::Pictures => "Imágenes",
        KnownFolder::Music => "Música",
        KnownFolder::Videos => "Vídeos",
        KnownFolder::Profile => "Inicio",
    }
    .to_string()
}

fn place_icon(kind: KnownFolder) -> IconName {
    match kind {
        KnownFolder::Desktop => IconName::Monitor,
        KnownFolder::Downloads => IconName::Download,
        KnownFolder::Documents => IconName::FileText,
        KnownFolder::Pictures => IconName::Image,
        KnownFolder::Music => IconName::Music,
        KnownFolder::Videos => IconName::Video,
        KnownFolder::Profile => IconName::House,
    }
}

fn drive_icon(kind: DriveKind) -> IconName {
    match kind {
        DriveKind::Network => IconName::Server,
        DriveKind::Removable => IconName::Usb,
        DriveKind::Optical => IconName::Disc,
        DriveKind::RamDisk => IconName::MemoryStick,
        _ => IconName::HardDrive,
    }
}

/// The drive's name in Spanish: the volume's own label when it has one, else its kind's word
/// (`Drive::display_name` writes those in Turkish, the Windows app's source language).
fn drive_label(drive: &Drive) -> String {
    if drive.root == Path::new("/") {
        return "Sistema de archivos".to_string();
    }
    if !drive.label.is_empty() {
        return drive.label.clone();
    }
    match drive.kind {
        DriveKind::Removable => "Unidad USB",
        DriveKind::Network => "Unidad de red",
        DriveKind::Optical => "Unidad óptica",
        DriveKind::RamDisk => "Disco en memoria",
        DriveKind::Fixed => "Disco local",
        DriveKind::Unknown => "Unidad",
    }
    .to_string()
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
        return fs::read_dir(path).map(|rd| rd.flatten().map(|e| tree_size(&e.path())).sum()).unwrap_or(0);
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

/// The first lines of a text file for the preview, read off the interface thread: at most
/// 64 KB and 300 lines, and nothing at all from a binary file.
fn read_text_preview(path: &Path) -> String {
    let Ok(file) = fs::File::open(path) else { return String::new() };
    let mut bytes = Vec::new();
    if file.take(64 * 1024).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    if bytes.iter().take(4096).any(|&b| b == 0) {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut out = String::new();
    for line in text.lines().take(300) {
        out.push_str(line);
        out.push('\n');
    }
    out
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
                "Una carpeta no se puede copiar dentro de sí misma".to_string(),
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
            apply_theme(true, cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(gpui_kit::Bounds {
                    origin: point(px(80.), px(60.)),
                    size: size(px(1180.), px(760.)),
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
        assert_eq!(inside, vec![("c".to_string(), true), ("b.txt".to_string(), false)]);
    }

    #[test]
    fn sizes_and_dates_read_the_spanish_way() {
        assert_eq!(format_size_es(512), "512 bytes");
        assert_eq!(format_size_es(1536), "1,50 KB");
        assert_eq!(format_size_es(5 * 1024 * 1024), "5,00 MB");
        let ms = Local.with_ymd_and_hms(2026, 12, 7, 14, 35, 0).unwrap().timestamp_millis();
        assert_eq!(format_date_es(ms), "7 dic 2026, 14:35");
        assert_eq!(format_date_long_es(ms), "7 de diciembre de 2026, 14:35");
        assert_eq!(format_date_es(0), "");
    }

    #[test]
    fn hidden_names_are_hidden_whatever_the_attributes() {
        let dot = Entry::new(".bashrc", EntryKind::File, 1, 0, 0, 0);
        assert!(is_hidden(&dot));
        let plain = Entry::new("notas.txt", EntryKind::File, 1, 0, 0, 0);
        assert!(!is_hidden(&plain));
    }

    #[test]
    fn every_kind_has_its_own_picture_and_word() {
        let file = |name: &str| Entry::new(name, EntryKind::File, 1, 0, 0, 0);
        assert_eq!(kind_of(&file("foto.png")), FileKind::Image);
        assert_eq!(kind_of(&file("clip.mp4")), FileKind::Video);
        assert_eq!(kind_of(&file("tema.mp3")), FileKind::Audio);
        assert_eq!(kind_of(&file("datos.zip")), FileKind::Archive);
        assert_eq!(kind_of(&file("carta.pdf")), FileKind::Pdf);
        assert_eq!(kind_of(&file("main.rs")), FileKind::Code);
        assert_eq!(kind_of(&file("run.sh")), FileKind::Script);
        assert_eq!(kind_of(&file("notas.txt")), FileKind::Text);
        let dir = Entry::new("carpeta", EntryKind::Dir, 0, 0, 0, attrs::DIRECTORY);
        assert_eq!(kind_of(&dir), FileKind::Folder);
        assert_ne!(kind_icon(FileKind::Image), kind_icon(FileKind::Video));
        assert_eq!(kind_label(FileKind::Folder), "Carpeta");
    }
}

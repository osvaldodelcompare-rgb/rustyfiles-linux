//! Cross-platform OS abstraction layer (`platform`) for file manager operations.
//!
//! On Windows, delegates to `rf-win`'s Win32/COM implementations.
//! On Linux, uses FreeDesktop standards (`trash`, `xdg-open`, `/proc/mounts`,
//! `~/.cache/thumbnails`, and `notify`/`inotify`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::drives::Drive;
use crate::thumbs::{Bgra, Kind};
use crate::watch::{Changes, DirWatch};

/// Moves `paths` to the system Trash / Recycle Bin.
pub fn trash_files(paths: &[PathBuf]) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        crate::fileops::trash(paths).map(|_| ())
    }
    #[cfg(target_os = "linux")]
    {
        trash::delete_all(paths).map_err(|e| anyhow::anyhow!("trash failed: {e}"))
    }
}

/// Opens `path` with the user's default application (`xdg-open` on Linux, `ShellExecuteExW` on Windows).
pub fn open_file_default(path: &Path) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        crate::shell::open(path)
    }
    #[cfg(target_os = "linux")]
    {
        open::that_detached(path).map_err(|e| anyhow::anyhow!("failed to open {}: {e}", path.display()))
    }
}

/// Opens a terminal emulator with its working directory set to `dir`.
pub fn reveal_in_terminal(dir: &Path) -> anyhow::Result<()> {
    let target = if dir.is_dir() {
        dir
    } else {
        dir.parent().unwrap_or(Path::new("/"))
    };
    #[cfg(windows)]
    {
        crate::shell::run_program(Path::new("cmd.exe"), "/K cd /D .", Some(target))
    }
    #[cfg(target_os = "linux")]
    {
        linux::open_terminal(target)
    }
}

/// Lists mounted drives/filesystems, filtering out Linux pseudo-filesystems.
pub fn get_drives_and_mounts() -> Vec<Drive> {
    crate::drives::list_drives()
}

/// Loads a file icon or thumbnail into BGRA pixels, using `~/.cache/thumbnails` on Linux.
pub fn get_file_icon_and_thumbnail(path: &Path, size: u32, kind: Kind) -> anyhow::Result<Bgra> {
    #[cfg(windows)]
    {
        crate::thumbs::fetch(path, size, kind)
    }
    #[cfg(target_os = "linux")]
    {
        linux::icon_or_thumbnail(path, size, kind)
    }
}

/// Watches `dir` for direct-child changes (debounced), using `inotify` via `notify` on Linux.
pub fn watch_directory(
    dir: &Path,
    debounce: Duration,
    on_change: impl Fn(Changes) + Send + Sync + 'static,
) -> anyhow::Result<DirWatch> {
    crate::watch::watch_dir_changes(dir, debounce, on_change)
}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use md5::{Digest, Md5};

    use crate::drives::{Drive, DriveKind};
    use crate::thumbs::{Bgra, Kind};

    /// Pseudo-filesystems excluded from `/proc/mounts` when listing user-visible mounts.
    const PSEUDO_FS: &[&str] = &[
        "proc",
        "sysfs",
        "tmpfs",
        "devtmpfs",
        "devpts",
        "cgroup",
        "cgroup2",
        "overlay",
        "squashfs",
        "pstore",
        "bpf",
        "tracefs",
        "debugfs",
        "securityfs",
        "hugetlbfs",
        "mqueue",
        "fusectl",
        "configfs",
        "efivarfs",
        "autofs",
        "rpc_pipefs",
        "nfsd",
        "binfmt_misc",
        "nsfs",
        "ramfs",
        "selinuxfs",
        "fuse.portal",
        "fuse.gvfsd-fuse",
    ];

    pub fn open_terminal(dir: &Path) -> anyhow::Result<()> {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(term) = std::env::var("TERMINAL") {
            let trimmed = term.trim();
            if !trimmed.is_empty() {
                candidates.push(trimmed.to_string());
            }
        }
        for bin in [
            "x-terminal-emulator",
            "gnome-terminal",
            "konsole",
            "xfce4-terminal",
            "mate-terminal",
            "lxterminal",
            "kitty",
            "alacritty",
            "wezterm",
            "foot",
            "xterm",
        ] {
            candidates.push(bin.to_string());
        }

        for bin in candidates {
            let mut cmd = Command::new(&bin);
            cmd.current_dir(dir);
            if cmd.spawn().is_ok() {
                return Ok(());
            }
        }
        anyhow::bail!("no supported terminal emulator found in PATH")
    }

    /// Reads `/proc/mounts` (falling back to `/etc/mtab`) and returns real mounted filesystems.
    pub fn list_mounts() -> Vec<Drive> {
        let content = std::fs::read_to_string("/proc/mounts")
            .or_else(|_| std::fs::read_to_string("/etc/mtab"))
            .unwrap_or_default();

        let mut drives = Vec::new();
        let mut seen_roots = std::collections::HashSet::new();

        for line in content.lines() {
            let mut parts = line.split_whitespace();
            let Some(source) = parts.next() else { continue };
            let Some(raw_target) = parts.next() else { continue };
            let Some(fstype) = parts.next() else { continue };

            if PSEUDO_FS.iter().any(|&p| fstype == p || fstype.starts_with("cgroup")) {
                continue;
            }
            let mount_point = unescape_mount_path(raw_target);
            if mount_point.starts_with("/snap/") || mount_point.starts_with("/var/lib/docker/") {
                continue;
            }
            if !seen_roots.insert(mount_point.clone()) {
                continue;
            }

            let root = PathBuf::from(&mount_point);
            let (total, free) = statvfs_bytes(&root);
            let kind = classify_mount(source, &mount_point, fstype);
            let label = if mount_point == "/" {
                "Root".to_string()
            } else {
                root.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| mount_point.clone())
            };

            drives.push(Drive {
                root,
                letter: if mount_point == "/" { '/' } else { ' ' },
                label,
                kind,
                total,
                free,
                fs: fstype.to_string(),
                external: kind == DriveKind::Removable,
                no_media: false,
            });
        }
        drives
    }

    fn unescape_mount_path(s: &str) -> String {
        s.replace(r"\040", " ")
            .replace(r"\011", "\t")
            .replace(r"\012", "\n")
            .replace(r"\134", "\\")
    }

    fn classify_mount(source: &str, target: &str, fstype: &str) -> DriveKind {
        if matches!(fstype, "nfs" | "nfs4" | "cifs" | "smb3" | "sshfs" | "fuse.sshfs" | "9p") {
            return DriveKind::Network;
        }
        if matches!(fstype, "iso9660" | "udf") || source.starts_with("/dev/sr") {
            return DriveKind::Optical;
        }
        if target.starts_with("/media/") || target.starts_with("/run/media/") || target.starts_with("/mnt/") {
            return DriveKind::Removable;
        }
        DriveKind::Fixed
    }

    fn statvfs_bytes(path: &Path) -> (u64, u64) {
        let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
            return (0, 0);
        };
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut st) };
        if rc != 0 {
            return (0, 0);
        }
        let bsize = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
        let total = (st.f_blocks as u64).saturating_mul(bsize);
        let free = (st.f_bavail as u64).saturating_mul(bsize);
        (total, free)
    }

    /// Resolves a thumbnail from `~/.cache/thumbnails` (FreeDesktop Thumbnail Managing Standard)
    /// or generates one directly for images/SVGs.
    pub fn icon_or_thumbnail(path: &Path, size: u32, kind: Kind) -> anyhow::Result<Bgra> {
        let size = size.clamp(16, 512);
        if let Some(cached) = read_freedesktop_thumbnail(path, size) {
            return Ok(cached);
        }

        if let Some(ext) = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()) {
            if ext == "svg" || ext == "svgz" {
                if let Ok(bgra) = decode_svg_bgra(path, size) {
                    return Ok(bgra);
                }
            } else if matches!(
                ext.as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff" | "tga" | "qoi" | "pnm"
            ) {
                if let Ok(bgra) = decode_raster_bgra(path, size) {
                    return Ok(bgra);
                }
            }
        }

        if kind == Kind::ThumbnailOnly {
            anyhow::bail!("no thumbnail available for {}", path.display());
        }

        // Basic deterministic MIME/kind icon fallback (16x16..size BGRA).
        Ok(fallback_icon_bgra(path, size))
    }

    fn read_freedesktop_thumbnail(path: &Path, size: u32) -> Option<Bgra> {
        let cache_dir = dirs::cache_dir()?.join("thumbnails");
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let uri = format!("file://{}", abs.to_string_lossy());
        let hash = format!("{:x}", Md5::digest(uri.as_bytes()));
        let bucket = if size <= 128 { "normal" } else { "large" };
        let thumb_path = cache_dir.join(bucket).join(format!("{hash}.png"));
        if thumb_path.is_file() {
            decode_raster_bgra(&thumb_path, size).ok()
        } else {
            None
        }
    }

    fn decode_raster_bgra(path: &Path, size: u32) -> anyhow::Result<Bgra> {
        let img = image::open(path)?;
        let resized = img.thumbnail(size, size).to_rgba8();
        let (w, h) = (resized.width(), resized.height());
        let mut data = resized.into_raw();
        for px in data.chunks_exact_mut(4) {
            px.swap(0, 2); // RGBA -> BGRA
        }
        Ok(Bgra { width: w, height: h, data })
    }

    fn decode_svg_bgra(path: &Path, size: u32) -> anyhow::Result<Bgra> {
        let bytes = std::fs::read(path)?;
        let opt = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_data(&bytes, &opt)?;
        let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)
            .ok_or_else(|| anyhow::anyhow!("invalid pixmap size"))?;
        let ts = tree.size();
        let sx = size as f32 / ts.width().max(1.0);
        let sy = size as f32 / ts.height().max(1.0);
        let scale = sx.min(sy);
        let transform = resvg::tiny_skia::Transform::from_scale(scale, scale);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        let mut data = pixmap.take();
        for px in data.chunks_exact_mut(4) {
            px.swap(0, 2); // RGBA -> BGRA
        }
        Ok(Bgra { width: size, height: size, data })
    }

    fn fallback_icon_bgra(path: &Path, size: u32) -> Bgra {
        let color: [u8; 4] = if path.is_dir() {
            [0x4A, 0xB8, 0xF2, 0xFF] // BGRA warm folder amber
        } else {
            [0xC8, 0xC8, 0xC8, 0xFF] // BGRA neutral document
        };
        let total = (size as usize) * (size as usize) * 4;
        let mut data = Vec::with_capacity(total);
        for _ in 0..(size * size) {
            data.extend_from_slice(&color);
        }
        Bgra { width: size, height: size, data }
    }
}

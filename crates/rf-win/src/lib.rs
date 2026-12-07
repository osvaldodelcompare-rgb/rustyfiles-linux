//! rf-win: Windows platform layer (fast enumeration, Shell COM, icons/thumbnails, file ops, watcher).
//!
//! Every function here may block (disk, network, shell extensions). Never call them on the UI thread.

pub mod platform;

#[cfg(windows)]
pub mod accent;
#[cfg(windows)]
pub mod activate;
#[cfg(windows)]
pub mod appvolume;
pub mod tr;
pub mod apppkg;
#[cfg(windows)]
pub mod apps;
#[cfg(windows)]
pub mod autoplay;
#[cfg(windows)]
pub mod datefmt;
#[cfg(windows)]
pub mod folder_procs;
#[cfg(windows)]
pub mod share;
#[cfg(windows)]
pub mod apps_direct;
#[cfg(windows)]
pub mod bench;
#[cfg(windows)]
pub mod cert;
#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod collate;
#[cfg(windows)]
pub mod vfiles;
pub mod complete;
#[cfg(windows)]
pub mod ctxmenu;
#[cfg(windows)]
pub mod extpin;
#[cfg(windows)]
pub mod memory;
#[cfg(windows)]
pub mod menu_theme;
#[cfg(windows)]
pub mod default_fm;
#[cfg(windows)]
pub mod desktop;
pub mod design;
pub mod psd_thumb;
#[cfg(windows)]
pub mod dc_thumb;
pub mod embedded_thumb;
#[cfg(windows)]
pub mod dialog_reg;
#[cfg(windows)]
pub mod dialogs;
#[cfg(windows)]
pub mod diskusage;
pub mod elf;
#[cfg(windows)]
pub mod dnd;
#[cfg(windows)]
pub mod lockers;
#[cfg(windows)]
pub mod dock;
#[cfg(windows)]
pub mod docs;
pub mod drives;
#[cfg(windows)]
pub mod encoding;
#[cfg(windows)]
pub mod engine_guard;
#[cfg(windows)]
pub mod fastcopy;
#[cfg(windows)]
pub mod fastdelete;
#[cfg(windows)]
pub mod fastrecycle;
#[cfg(windows)]
pub mod fileops;
#[cfg(windows)]
pub mod foldersize;
#[cfg(windows)]
pub mod everything;
#[cfg(windows)]
pub mod sysparams;
#[cfg(windows)]
pub mod overlays;
#[cfg(windows)]
pub mod press_activate;
#[cfg(windows)]
pub mod syncroots;
#[cfg(windows)]
pub mod git;
#[cfg(windows)]
pub mod git_program;
#[cfg(windows)]
pub mod glass;
#[cfg(windows)]
pub mod hotkey;
pub mod hash;
pub mod indexer;
#[cfg(windows)]
pub mod inputlang;
pub mod known;
#[cfg(windows)]
pub mod libraries;
#[cfg(windows)]
pub mod ftp;
#[cfg(windows)]
pub mod keys;
#[cfg(windows)]
pub mod explorer_catch;
pub mod look;
pub mod listing;
#[cfg(windows)]
pub mod localized;
#[cfg(windows)]
pub mod mft;
pub mod nameindex;
#[cfg(windows)]
pub mod netprobe;
#[cfg(windows)]
pub mod organize;
#[cfg(windows)]
pub mod osver;
#[cfg(windows)]
pub mod pkgverbs;
#[cfg(windows)]
pub mod portable;
#[cfg(windows)]
pub mod neighbours;
pub mod openrules;
pub mod ownfolder;
#[cfg(windows)]
pub mod taskbar_autohide;
#[cfg(windows)]
pub mod taskbar_hide;
#[cfg(windows)]
pub mod taskbar_progress;
#[cfg(windows)]
pub mod usn;
#[cfg(windows)]
pub mod ethernet;
#[cfg(windows)]
pub mod network;
#[cfg(windows)]
pub mod pe;
#[cfg(windows)]
pub mod security;
#[cfg(windows)]
pub mod signature;
#[cfg(windows)]
pub mod shell_switch;
#[cfg(windows)]
pub mod statepipe;
#[cfg(windows)]
pub mod compat;
#[cfg(windows)]
pub mod folder_custom;
#[cfg(windows)]
pub mod fileactions;
#[cfg(windows)]
pub mod fileinfo;
#[cfg(windows)]
pub mod journal;
#[cfg(windows)]
pub mod editors;
#[cfg(windows)]
pub mod jumplist;
#[cfg(windows)]
pub mod jumplists;
#[cfg(windows)]
pub mod wsearch;
#[cfg(windows)]
pub mod preview_host;
#[cfg(windows)]
pub mod props;
#[cfg(windows)]
pub mod propcols;
pub mod recycle;
#[cfg(windows)]
pub mod recycle_settings;
pub mod search;
#[cfg(windows)]
pub mod runcmd;
#[cfg(windows)]
pub mod runfind;
#[cfg(windows)]
pub mod settingscat;
pub mod shell;
#[cfg(windows)]
pub mod shellfolder;
#[cfg(windows)]
pub mod sysstatus;
#[cfg(windows)]
pub mod shortcut;
#[cfg(windows)]
pub mod internet_shortcut;
#[cfg(windows)]
pub mod app_icon;
pub mod convert;
#[cfg(windows)]
pub mod device_eject;
#[cfg(windows)]
pub mod scrollbars;
#[cfg(windows)]
pub mod sendto;
#[cfg(windows)]
pub mod startup;
#[cfg(windows)]
pub mod single_instance;
#[cfg(windows)]
pub mod snip;
#[cfg(windows)]
pub mod handover;
#[cfg(windows)]
pub mod shell_window;
#[cfg(windows)]
pub mod shellhost;
#[cfg(windows)]
pub mod sta;
#[cfg(windows)]
pub mod stayup;
#[cfg(windows)]
pub mod switcher;
#[cfg(windows)]
pub mod holders;
#[cfg(windows)]
pub mod removal;
#[cfg(windows)]
pub mod pane_picture;
#[cfg(windows)]
pub mod rotate;
pub mod thumb_disk;
pub mod thumbs;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod tray_wire;
#[cfg(windows)]
pub mod trayhost;
pub mod watch;
#[cfg(windows)]
pub mod weather;
// the weather from Windows' location service instead of a typed city (see the module)
#[cfg(windows)]
pub mod weather_location;
#[cfg(windows)]
pub mod window;
#[cfg(windows)]
pub mod winkey;
#[cfg(windows)]
pub mod volume;
#[cfg(windows)]
pub mod tasklist;
// (not called `notify`: that is the name of a crate this one uses)
#[cfg(windows)]
pub mod sound;
#[cfg(windows)]
pub mod toast_post;
#[cfg(windows)]
pub mod toasts;
pub mod tree_watch;
#[cfg(windows)]
pub mod ui_watch;
#[cfg(windows)]
pub mod wide;
#[cfg(windows)]
pub mod workfit;

/// Held by tests that measure short times and by tests that load every core (the glass tests draw with the software renderer, which
/// uses them all), so the two kinds never run at the same moment: with both in one parallel run the keyboard hook's "under one
/// millisecond" test failed in half of the runs.
#[cfg(test)]
pub(crate) static TEST_QUIET: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub use drives::{Drive, DriveKind, list_drives};
pub use known::{KnownFolder, known_folders};
pub use listing::{ListError, has_subfolder, list_dir, stat_entry};

/// Milliseconds since Explorer's process was created (the one whose taskbar it is). `None` without an Explorer taskbar. For the
/// start-up timing at sign-in: Explorer is the first thing of the desktop Windows starts, so this is "how long after the sign-in".
#[cfg(windows)]
pub fn explorer_age_ms() -> Option<u64> {
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    let live = rf_shellguard::win::tbwin::list_taskbar_windows().ok()?;
    let start = live.iter().find(|w| w.class == rf_shellguard::tbmodel::PRIMARY && w.explorer && w.start != 0)?.start;
    let now = unsafe { GetSystemTimePreciseAsFileTime() };
    let now = ((now.dwHighDateTime as u64) << 32) | now.dwLowDateTime as u64;
    Some(now.saturating_sub(start) / 10_000)
}

#[cfg(not(windows))]
pub fn explorer_age_ms() -> Option<u64> {
    None
}

/// Milliseconds since this process was created (start-up timing).
#[cfg(windows)]
pub fn process_age_ms() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut created, mut a, mut b, mut c) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        if GetProcessTimes(GetCurrentProcess(), &mut created, &mut a, &mut b, &mut c).is_err() {
            return 0;
        }
        let now = GetSystemTimePreciseAsFileTime();
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        t(now).saturating_sub(t(created)) / 10_000
    }
}

#[cfg(not(windows))]
pub fn process_age_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

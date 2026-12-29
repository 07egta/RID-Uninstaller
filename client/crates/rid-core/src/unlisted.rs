//! Programs that are missing from every list: found by the uninstaller lying in their folder.
//!
//! The search only reads. What it finds may still be in use, and an uninstaller that is run in the wrong
//! place deletes the wrong files, so each one is judged here, once when it is listed and again right before
//! it is run:
//! - Inno Setup deletes the paths it wrote down during the installation. In a folder that was moved or
//!   copied since, that is another place than the one the user is looking at.
//! - NSIS takes the folder it lies in for the program's own, and many scripts delete all of it.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use serde::Serialize;

use crate::inventory::{App, date_from_unix};
use crate::safety::{self, Roots, norm, within};
use crate::uninstall::{self, Outcome};
use crate::{cmdline, elevation, innolog, installer, names, paths, procs, scan, startup};

/// Starts the id of a program found here; the uninstaller's path follows.
pub const PREFIX: &str = "FOUND:";

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Inno,
    Nsis,
    /// Named like an uninstaller, but nothing is known about what it would do.
    Other,
}

/// Why an uninstaller is only shown and not run.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    /// It would delete files in `related`, where the program was installed, and not here.
    Moved,
    /// Its log is missing or damaged, so what it would delete is unknown.
    NoLog,
    /// It may delete a folder (`related`) that other programs or files share.
    Shared,
    /// It lies in the folder of an installed program (`related`), which has an uninstaller of its own.
    InsideProgram,
    Unsupported,
}

#[derive(Serialize, Clone, Debug)]
pub struct Found {
    /// The program as the rest of Rid handles it. Its folder is left empty when it is not the program's alone,
    /// so that it can never be offered as a leftover.
    pub app: App,
    pub kind: Kind,
    pub uninstaller: String,
    pub folder: String,
    /// The folder also holds something else.
    pub shared: bool,
    /// Folders in it with programs of their own: parts of this one, or others that would go with it.
    pub inside: Vec<String>,
    pub blocked: Option<Blocked>,
    /// The folder or program `blocked` is about.
    pub related: String,
    /// Installed by an administrator, so its uninstaller will ask for one.
    pub admin: bool,
    /// Newest change to a file directly in the folder, `YYYY-MM-DD`.
    pub modified: Option<String>,
}

#[derive(Serialize, Debug, Default)]
pub struct Report {
    /// The folder that was searched.
    pub root: String,
    pub items: Vec<Found>,
    pub folders: usize,
    /// Folders that could not be read.
    pub unreadable: usize,
    /// Uninstallers of programs that are in the list already.
    pub listed: usize,
    pub stopped: bool,
}

/// Folder names that say "many programs", in the comparison form of `names::key`.
const SHARED_NAMES: [&str; 26] = [
    "games", "game", "goggames", "epicgames", "programs", "program", "programfiles", "programfilesx86", "apps", "app", "applications",
    "software", "tools", "portable", "portableapps", "download", "downloads", "temp", "游戏", "遊戲", "软件", "軟體", "程序", "工具", "下载", "jeux",
];

/// Never entered: Windows' own folders on any drive, and what Rid itself put away.
const SKIPPED: [&str; 7] =
    ["windows", "windowsapps", "$recycle.bin", "system volume information", "recovery", "$winreagent", "ridquarantine"];

const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

struct Walk<'a> {
    skip: Vec<String>,
    stop: &'a AtomicBool,
    folders: AtomicUsize,
    unreadable: AtomicUsize,
    found: Mutex<Vec<PathBuf>>,
}

impl Walk<'_> {
    /// Everything named like an uninstaller below `root`. Links are not followed.
    fn run(&self, root: &Path, progress: &(dyn Fn(usize, usize) + Sync)) {
        let queue = Mutex::new(vec![root.to_path_buf()]);
        // Folders queued or being read: the search is over when there are none.
        let open = AtomicUsize::new(1);
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    while open.load(Ordering::SeqCst) > 0 && !self.stop.load(Ordering::Relaxed) {
                        let next = queue.lock().ok().and_then(|mut q| q.pop());
                        let Some(dir) = next else {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        };
                        let inner = self.read(&dir);
                        open.fetch_add(inner.len(), Ordering::SeqCst);
                        if let Ok(mut q) = queue.lock() {
                            q.extend(inner);
                        }
                        open.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            }
            while open.load(Ordering::SeqCst) > 0 && !self.stop.load(Ordering::Relaxed) {
                progress(self.folders.load(Ordering::Relaxed), self.found.lock().map_or(0, |f| f.len()));
                for _ in 0..10 {
                    if open.load(Ordering::SeqCst) > 0 {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                }
            }
        });
    }

    fn read(&self, dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            self.unreadable.fetch_add(1, Ordering::Relaxed);
            return Vec::new();
        };
        self.folders.fetch_add(1, Ordering::Relaxed);
        let mut inner = Vec::new();
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if kind.is_dir() {
                let path = entry.path();
                if !SKIPPED.contains(&name.as_str()) && !norm(&path).is_none_or(|p| self.skip.contains(&p)) {
                    inner.push(path);
                }
            } else if kind.is_file() && name.ends_with(".exe") && name.contains("unins") {
                // A file that is only in the cloud would be downloaded by looking into it.
                let here = entry.metadata().is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS == 0);
                let path = entry.path();
                // "Some Uninstaller.exe" is a program for uninstalling others, or the setup of one.
                if here && (named_uninstaller(&path) || installer::is_nsis_uninstaller(&path)) && let Ok(mut found) = self.found.lock() {
                    found.push(path);
                }
            }
        }
        inner
    }
}

fn walk<'a>(root: &Path, exclude: &[PathBuf], stop: &'a AtomicBool, progress: &(dyn Fn(usize, usize) + Sync)) -> Walk<'a> {
    let own = [paths::user_store().ok(), paths::machine_store(false).ok()];
    let skip = exclude.iter().chain(own.iter().flatten()).filter_map(|p| norm(p)).collect();
    let walk = Walk { skip, stop, folders: AtomicUsize::new(0), unreadable: AtomicUsize::new(0), found: Mutex::new(Vec::new()) };
    walk.run(root, progress);
    walk
}

/// What the installed programs occupy, in `norm` form.
struct Listed {
    uninstallers: HashSet<String>,
    /// (folder, program)
    folders: Vec<(String, String)>,
    dirs: Vec<PathBuf>,
}

impl Listed {
    fn new(installed: &[App], roots: &Roots) -> Listed {
        let forms = |p: &Path| [norm(p), norm(&safety::resolve(p))].into_iter().flatten();
        let file = |command: &str| cmdline::exe_of(command).map(|exe| PathBuf::from(startup::expand_env(exe)));
        Listed {
            uninstallers: installed
                .iter()
                .flat_map(|a| [&a.uninstall_string, &a.quiet_uninstall_string])
                .filter_map(|c| file(c))
                .flat_map(|p| forms(&p).collect::<Vec<_>>())
                .collect(),
            folders: installed
                .iter()
                .filter_map(|a| Some((scan::own_dir(a)?, a)))
                .filter(|(dir, _)| safety::check_path(&safety::resolve(dir), roots, &[]).is_ok())
                .flat_map(|(dir, a)| forms(&dir).map(|f| (f, a.name.clone())).collect::<Vec<_>>())
                .collect(),
            dirs: scan::other_program_dirs(&[], installed),
        }
    }
}

/// Searches `root` for programs with an uninstaller that no list has. Nothing is run or changed.
pub fn search(
    root: &Path,
    exclude: &[PathBuf],
    installed: &[App],
    roots: &Roots,
    stop: &AtomicBool,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> io::Result<Report> {
    let place = norm(root).ok_or_else(|| io::Error::other("choose a folder on a drive of this computer"))?;
    if !root.is_dir() {
        return Err(io::Error::other("this folder does not exist"));
    }
    if norm(&roots.windows).is_some_and(|w| within(&place, &w)) {
        return Err(io::Error::other("this folder belongs to Windows"));
    }
    let walked = walk(root, exclude, stop, progress);
    let all = walked.found.into_inner().unwrap_or_default();
    let listed = Listed::new(installed, roots);
    let mut report = Report {
        root: root.to_string_lossy().into_owned(),
        folders: walked.folders.into_inner(),
        unreadable: walked.unreadable.into_inner(),
        stopped: stop.load(Ordering::Relaxed),
        ..Report::default()
    };
    for path in &all {
        let Some(at) = norm(path) else { continue };
        let known = listed.uninstallers.contains(&at)
            // The folder of a listed program, unless that is the place that was searched, or one around it.
            || listed.folders.iter().any(|(dir, _)| within(&at, dir) && (!within(&place, dir) || path.parent().and_then(norm).as_ref() == Some(dir)));
        if known {
            report.listed += 1;
            continue;
        }
        report.items.extend(judge(path, &all, &listed, roots));
    }
    measure(&mut report.items, stop);
    report.items.sort_by_cached_key(|f| (f.blocked.is_some(), f.app.name.to_lowercase(), f.uninstaller.to_lowercase()));
    Ok(report)
}

/// The sizes of the folders that are one program's alone.
fn measure(items: &mut [Found], stop: &AtomicBool) {
    let queue = Mutex::new(items.iter_mut().filter(|f| !f.shared).collect::<Vec<_>>());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let Some(found) = queue.lock().ok().and_then(|mut q| q.pop()) else { break };
                    found.app.size_kb = Some(paths::dir_size_kb(Path::new(&found.folder))).filter(|&kb| kb > 0);
                }
            });
        }
    });
}

/// Judges one uninstaller anew, with everything that lies in its program's folder now.
pub fn look_again(uninstaller: &Path, installed: &[App], roots: &Roots) -> Option<Found> {
    let listed = Listed::new(installed, roots);
    if !uninstaller.is_file() || norm(uninstaller).is_none_or(|at| listed.uninstallers.contains(&at)) {
        return None;
    }
    let first = judge(uninstaller, &[], &listed, roots)?;
    let all = walk(Path::new(&first.folder), &[], &AtomicBool::new(false), &|_, _| {}).found.into_inner().unwrap_or_default();
    judge(uninstaller, &all, &listed, roots)
}

/// `all`: the uninstallers known so far, this one among them or not.
fn judge(path: &Path, all: &[PathBuf], listed: &Listed, roots: &Roots) -> Option<Found> {
    let at = norm(path)?;
    let here = path.parent()?;
    let file = path.to_string_lossy().into_owned();
    let log = innolog::read(&path.with_extension("dat"));
    let kind = match () {
        _ if log.is_some() => Kind::Inno,
        _ if installer::is_nsis_uninstaller(path) => Kind::Nsis,
        _ if is_inno_name(path) => Kind::Inno,
        _ => Kind::Other,
    };

    // An uninstaller may lie in a folder of its own below the program's; its log says which folder that is.
    let recorded = log.as_ref().and_then(|l| l.folders.last()).map(PathBuf::from);
    let in_place = |dir: &Path| norm(dir).is_some_and(|d| within(&at, &d)) || real(dir).zip(real(path)).is_some_and(|(d, p)| within(&p, &d));
    let folder = recorded.as_deref().filter(|dir| in_place(dir)).unwrap_or(here).to_path_buf();
    let place = norm(&folder)?;

    let others: Vec<String> = all.iter().filter_map(|p| norm(p)).filter(|p| *p != at).collect();
    let holds_other = |dir: &str| others.iter().any(|p| within(p, dir));
    let inside = with_programs(&folder, path);
    let common = safety::check_path(&safety::resolve(&folder), roots, &listed.dirs).is_err() || is_common(&folder, path, &inside);
    let shared = common || holds_other(&place);
    // Emptied by the uninstaller, whatever is in there: never a folder around the program's own.
    let wipes_shared = || {
        log.iter().flat_map(|l| &l.wiped).find(|wiped| {
            let dir = before_wildcard(wiped);
            let Some(d) = norm(&dir) else { return true };
            safety::check_path(&safety::resolve(&dir), roots, &listed.dirs).is_err() || holds_other(&d) || (within(&place, &d) && (common || place != d))
        })
    };
    let around = listed.folders.iter().find(|(dir, _)| within(&at, dir));
    let (blocked, related) = match kind {
        _ if let Some((_, program)) = around => (Some(Blocked::InsideProgram), program.clone()),
        Kind::Other => (Some(Blocked::Unsupported), String::new()),
        Kind::Nsis if shared => (Some(Blocked::Shared), folder.to_string_lossy().into_owned()),
        Kind::Nsis => (None, String::new()),
        Kind::Inno => match (&log, &recorded) {
            (Some(l), Some(_)) => {
                if let Some(elsewhere) = l.folders.iter().find(|dir| !in_place(Path::new(dir))) {
                    (Some(Blocked::Moved), elsewhere.clone())
                } else if let Some(wiped) = wipes_shared() {
                    (Some(Blocked::Shared), wiped.clone())
                } else {
                    (None, String::new())
                }
            }
            _ => (Some(Blocked::NoLog), String::new()),
        },
    };

    let detail = |field| startup::version_string(&file, field).trim().to_string();
    let leaf = || folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = [log.as_ref().map(|l| l.app_name.trim().to_string()).unwrap_or_default(), detail("ProductName"), leaf()]
        .into_iter()
        .find(|n| !n.is_empty())
        .unwrap_or_else(|| file.clone());
    let folder_text = folder.to_string_lossy().into_owned();
    Some(Found {
        app: App {
            id: format!("{PREFIX}{at}"),
            name,
            version: detail("ProductVersion"),
            publisher: detail("CompanyName"),
            install_location: if shared { String::new() } else { folder_text.clone() },
            ..App::default()
        },
        kind,
        uninstaller: file,
        shared,
        inside,
        blocked,
        related,
        admin: log.is_some_and(|l| l.admin),
        modified: newest(&folder),
        folder: folder_text,
    })
}

/// `unins000.exe`, `unins001.exe`...
fn is_inno_name(path: &Path) -> bool {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    stem.strip_prefix("unins").is_some_and(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit()))
}

fn named_uninstaller(path: &Path) -> bool {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    stem.starts_with("unins") || stem.ends_with("uninstall") || stem.ends_with("uninst")
}

/// Where a path really is, all links followed, in `norm` form.
fn real(path: &Path) -> Option<String> {
    norm(&fs::canonicalize(path).ok()?)
}

/// The folder a pattern such as `D:\Games\*` reaches into; without a wildcard the path itself.
fn before_wildcard(path: &str) -> PathBuf {
    match path.find(['*', '?']) {
        Some(at) => PathBuf::from(path[..at].rsplit_once('\\').map_or("", |(dir, _)| dir)),
        None => PathBuf::from(path),
    }
}

/// Looks like a folder that many programs are kept in: by its name, or because the only program directly
/// in it is this uninstaller while several folders in it have programs of their own.
fn is_common(folder: &Path, uninstaller: &Path, inside: &[String]) -> bool {
    folder.file_name().is_none_or(|n| SHARED_NAMES.contains(&names::key(&n.to_string_lossy()).as_str()))
        || inside.len() > 1 && !has_program(folder, uninstaller)
}

fn has_program(folder: &Path, except: &Path) -> bool {
    let is_program = |p: PathBuf| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) && p != except;
    fs::read_dir(folder).into_iter().flatten().flatten().any(|e| is_program(e.path()))
}

/// The folders directly in `folder` that have a program in them.
fn with_programs(folder: &Path, uninstaller: &Path) -> Vec<String> {
    let mut found: Vec<String> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && has_program(&e.path(), uninstaller))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

fn newest(folder: &Path) -> Option<String> {
    let changed = fs::read_dir(folder).ok()?.flatten().filter_map(|e| e.metadata().ok().filter(|m| m.is_file())?.modified().ok()).max()?;
    Some(date_from_unix(changed.duration_since(UNIX_EPOCH).ok()?.as_secs()))
}

/// Runs the uninstaller of `found`, which has just been judged, with its own window. One that needs an
/// administrator asks through Windows, for itself: Rid's helper never runs a program named by the window.
pub fn run(found: &Found, parent: isize, cancel: &AtomicBool) -> Result<Outcome, String> {
    if found.blocked.is_some() || found.uninstaller.contains('"') {
        return Err("this uninstaller is not run from here".into());
    }
    // It would start itself again as administrator, out of sight of whoever waits for the first process.
    if found.admin && !elevation::is_elevated() {
        return run_as_admin(&found.uninstaller, parent, cancel);
    }
    match uninstall::run(&format!("\"{}\"", found.uninstaller), cancel) {
        Err(e) if e.raw_os_error() == Some(740) => run_as_admin(&found.uninstaller, parent, cancel),
        done => done.map_err(|e| e.to_string()),
    }
}

/// Such a process cannot be put into a job, nor ended from here. NSIS hands over to a copy of itself and
/// leaves, so what it started is waited for as well. Cancelling only ends the wait.
fn run_as_admin(file: &str, parent: isize, cancel: &AtomicBool) -> Result<Outcome, String> {
    use windows::Win32::Foundation::{HANDLE, HWND, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};

    let name = HSTRING::from(file);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: HWND(parent as *mut _),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(name.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points to outlive the call; the process handle it returns is owned below.
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|e| if e.code().0 as u32 & 0xFFFF == 1223 { crate::worker::DECLINED.to_string() } else { e.to_string() })?;
    if info.hProcess.is_invalid() {
        return Err("the uninstaller did not start".into());
    }
    // SAFETY: a process handle from ShellExecuteExW that nothing else owns.
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess.0) };
    let handle = HANDLE(process.as_raw_handle());
    // SAFETY: the handle is open until the end of this function, so the id keeps meaning this process.
    let mut family = HashSet::from([unsafe { GetProcessId(handle) }]);
    loop {
        let started = procs::started_by(&mut family);
        // SAFETY: as above.
        if unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT && !started {
            break;
        }
        if cancel.load(Ordering::Relaxed) {
            return Ok(Outcome { exit_code: 1, cancelled: true });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut exit_code = 0;
    // SAFETY: as above; the code is written to a local.
    let _ = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    Ok(Outcome { exit_code, cancelled: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Sandbox;

    /// The first header of an NSIS file, where its stub ends.
    fn nsis(uninstaller: bool) -> Vec<u8> {
        let mut file = vec![0u8; 1024];
        file.extend(u32::from(uninstaller).to_le_bytes());
        file.extend(0xDEAD_BEEFu32.to_le_bytes());
        file.extend(b"NullsoftInst");
        file.extend([0; 600]);
        file
    }

    struct Place {
        s: Sandbox,
        roots: Roots,
    }

    impl Place {
        fn new(name: &str) -> Place {
            let s = Sandbox::new(name);
            let roots = s.roots();
            Place { s, roots }
        }

        fn inno(&self, rel: &str, recorded: &str, wiped: &[&str]) -> PathBuf {
            let exe = self.s.file(rel);
            let full = |p: &str| self.s.0.join(p).to_string_lossy().into_owned();
            let wiped: Vec<String> = wiped.iter().map(|w| full(w)).collect();
            let wiped: Vec<&str> = wiped.iter().map(String::as_str).collect();
            fs::write(exe.with_extension("dat"), innolog::tests::sample("Some Game", &full(recorded), &wiped)).unwrap();
            exe
        }

        fn nsis(&self, rel: &str) -> PathBuf {
            let exe = self.s.file(rel);
            fs::write(&exe, nsis(true)).unwrap();
            exe
        }

        fn search(&self, rel: &str, installed: &[App]) -> Report {
            search(&self.s.0.join(rel), &[], installed, &self.roots, &AtomicBool::new(false), &|_, _| {}).unwrap()
        }

        fn verdict(&self, exe: &Path, installed: &[App]) -> (Option<Blocked>, bool) {
            let found = look_again(exe, installed, &self.roots).unwrap();
            assert_eq!(found.shared, found.app.install_location.is_empty(), "a shared folder is never the program's");
            (found.blocked, found.shared)
        }
    }

    #[test]
    fn a_game_outside_the_lists_is_found_with_its_folder() {
        let p = Place::new("unlisted-found");
        p.inno(r"D\Games\Example Game\unins000.exe", r"D\Games\Example Game", &[r"D\Games\Example Game\cache"]);
        p.s.file(r"D\Games\Example Game\game.exe");
        p.nsis(r"D\Games\Other One\Uninstall.exe");
        fs::write(p.s.file(r"D\Games\setups\uninstaller-setup.exe"), nsis(false)).unwrap();
        fs::write(p.s.file(r"D\Games\setups\Some Uninstaller 2.exe"), nsis(false)).unwrap();
        let report = p.search(r"D\Games", &[]);
        let short: Vec<_> = report.items.iter().map(|f| (f.app.name.as_str(), f.kind, f.blocked, f.shared)).collect();
        assert_eq!(
            short,
            [("Other One", Kind::Nsis, None, false), ("Some Game", Kind::Inno, None, false), ("setups", Kind::Other, Some(Blocked::Unsupported), false)]
        );
        assert!(report.items[1].admin && report.items[1].app.size_kb.is_some() && report.items[1].modified.is_some());
        assert_eq!(report.items[1].folder, p.s.0.join(r"D\Games\Example Game").to_string_lossy());
    }

    #[test]
    fn a_moved_or_copied_program_is_not_uninstalled() {
        let p = Place::new("unlisted-moved");
        // The original is still there: running the copy would delete that one.
        p.inno(r"D\Games\Example\unins000.exe", r"D\Games\Example", &[]);
        let copy = p.inno(r"E\Backup\Example\unins000.exe", r"D\Games\Example", &[]);
        let found = look_again(&copy, &[], &p.roots).unwrap();
        assert_eq!(found.blocked, Some(Blocked::Moved));
        assert_eq!(found.related, p.s.0.join(r"D\Games\Example").to_string_lossy());
        assert!(run(&found, 0, &AtomicBool::new(false)).is_err());
        let gone = p.inno(r"E\New\unins000.exe", r"D\Gone", &[]);
        assert_eq!(p.verdict(&gone, &[]).0, Some(Blocked::Moved));
        // An uninstaller kept in a folder below the program's is where it belongs.
        let below = p.inno(r"D\Games\Third\uninst\unins000.exe", r"D\Games\Third", &[]);
        let found = look_again(&below, &[], &p.roots).unwrap();
        assert_eq!((found.blocked, found.folder), (None, p.s.0.join(r"D\Games\Third").to_string_lossy().into_owned()));
    }

    #[test]
    fn an_inno_uninstaller_without_a_sound_log_is_not_run() {
        let p = Place::new("unlisted-nolog");
        let exe = p.inno(r"D\Thing\unins000.exe", r"D\Thing", &[]);
        assert_eq!(p.verdict(&exe, &[]).0, None);
        fs::write(exe.with_extension("dat"), b"Inno Setup Uninstall Log (b)").unwrap();
        assert_eq!(p.verdict(&exe, &[]).0, Some(Blocked::NoLog));
        fs::remove_file(exe.with_extension("dat")).unwrap();
        assert_eq!(p.verdict(&exe, &[]).0, Some(Blocked::NoLog));
    }

    #[test]
    fn a_folder_of_many_programs_is_never_emptied_nor_offered() {
        let p = Place::new("unlisted-shared");
        // Directly in the library folder: by its name, by a second uninstaller, by programs in its folders.
        let named = p.nsis(r"D\Games\uninstall.exe");
        assert_eq!(p.verdict(&named, &[]), (Some(Blocked::Shared), true));
        let beside = p.nsis(r"D\Stuff\uninstall.exe");
        assert_eq!(p.verdict(&beside, &[]), (None, false));
        p.nsis(r"D\Stuff\Deep\Down\uninst.exe");
        assert_eq!(p.verdict(&beside, &[]), (Some(Blocked::Shared), true));
        let portable = p.nsis(r"D\Mine\uninstall.exe");
        p.s.file(r"D\Mine\A\a.exe");
        assert_eq!(p.verdict(&portable, &[]), (None, false));
        p.s.file(r"D\Mine\B\b.exe");
        assert_eq!(look_again(&portable, &[], &p.roots).unwrap().inside, ["A", "B"], "named before anything is run");
        assert_eq!(p.verdict(&portable, &[]), (Some(Blocked::Shared), true));

        // Inno removes its own files only, unless it was told to empty a folder.
        let careful = p.inno(r"D\Library\unins000.exe", r"D\Library", &[]);
        p.inno(r"D\Library\Second\unins000.exe", r"D\Library\Second", &[]);
        assert_eq!(p.verdict(&careful, &[]), (None, true));
        for wiped in [r"D\Library", r"D\Library\*", r"D\Library\Second", r"D"] {
            let emptying = p.inno(r"D\Library\unins000.exe", r"D\Library", &[wiped]);
            assert_eq!(p.verdict(&emptying, &[]), (Some(Blocked::Shared), true), "{wiped}");
        }
        // Nothing else in there has an uninstaller to be noticed by.
        let above = p.inno(r"D\Maker\Thing\unins000.exe", r"D\Maker\Thing", &[r"D\Maker"]);
        assert_eq!(p.verdict(&above, &[]), (Some(Blocked::Shared), false));
        let windows = p.inno(r"D\Alone\unins000.exe", r"D\Alone", &["Windows"]);
        assert_eq!(p.verdict(&windows, &[]).0, Some(Blocked::Shared));
    }

    #[test]
    fn listed_programs_are_left_to_the_list() {
        let p = Place::new("unlisted-listed");
        let exe = p.inno(r"D\Games\Known\unins000.exe", r"D\Games\Known", &[]);
        p.nsis(r"D\Games\Suite\part\uninstall.exe");
        let known = App { name: "Known".into(), uninstall_string: format!("\"{}\"", exe.display()), ..App::default() };
        let suite = App { name: "Suite".into(), install_location: p.s.0.join(r"D\Games\Suite").to_string_lossy().into_owned(), ..App::default() };
        let installed = [known, suite];
        let report = p.search(r"D\Games", &installed);
        assert_eq!((report.items.len(), report.listed), (0, 2));
        assert!(look_again(&exe, &installed, &p.roots).is_none(), "listed since it was found");
        let part = p.search(r"D\Games\Suite\part", &installed);
        assert_eq!(part.items[0].blocked, Some(Blocked::InsideProgram));
        assert_eq!(part.items[0].related, "Suite");
    }

    #[test]
    fn links_exclusions_and_a_stop_are_respected() {
        let p = Place::new("unlisted-walk");
        p.nsis(r"D\One\uninstall.exe");
        p.nsis(r"D\Two\uninstall.exe");
        p.nsis(r"D\Windows\uninstall.exe");
        let look = |exclude: &[PathBuf], stop: bool| {
            search(&p.s.0.join("D"), exclude, &[], &p.roots, &AtomicBool::new(stop), &|_, _| {}).unwrap()
        };
        assert_eq!(look(&[], false).items.len(), 2);
        assert_eq!(look(&[p.s.0.join(r"d\TWO")], false).items.len(), 1);
        let stopped = look(&[], true);
        assert!(stopped.stopped && stopped.items.is_empty());
        let nowhere = |path: &str| search(Path::new(path), &[], &[], &p.roots, &AtomicBool::new(false), &|_, _| {}).is_err();
        assert!(nowhere(r"\\server\share") && nowhere(r"D\Games") && nowhere(&p.roots.windows.to_string_lossy()));
    }
}

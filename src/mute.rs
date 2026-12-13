//! The Windows mute for copy Studios (design `docs/design/place-copies.md`, "Sound").
//!
//! A hidden copy Studio plays its game's sound into the person's speakers like any program.
//! gate serve mutes the Windows audio sessions of every process in a copy's job (the copy's
//! Studio and the server and clients of a multiplayer test it starts), on every active output
//! device. Windows remembers a session's mute per program path and gives it to the next program
//! started from that path, so gate mutes **only** sessions whose identifier and program are
//! inside gate's own Studio folder (`studio_dir`): the person's own Studio, started from Studio's
//! normal folder, never inherits it. Anything else is left alone and the copy reports
//! `sound: "notMuted"` with the reason. gate only ever mutes; it never un-mutes, and never writes
//! a setting itself (Windows stores the mute).
//!
//! [`pass`] is the whole decision over a [`Mixer`] (the real one, [`WinMixer`], on Windows; a
//! fake session list in tests). Serve's mute thread (`server::serve`) calls
//! `Studios::mute_pass` every 250 ms while a copy boots, then on the watchdog tick.

use std::path::Path;

/// A copy's sound, as `gate copy list` and `gate status` show it (`sound`, `soundNote`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sound {
    /// Started with `--sound`: from Studio's normal folder, never muted.
    On,
    /// No audio session yet (Studio opens one a few seconds into its start); gate keeps looking.
    Pending,
    /// Every audio session of the copy's processes is muted (Windows says so).
    Muted,
    /// Not muted, and why.
    NotMuted(String),
}

impl Sound {
    pub fn as_str(&self) -> &'static str {
        match self {
            Sound::On => "on",
            Sound::Pending => "pending",
            Sound::Muted => "muted",
            Sound::NotMuted(_) => "notMuted",
        }
    }

    /// What `soundNote` says.
    pub fn note(&self) -> Option<String> {
        match self {
            Sound::On => Some("started with --sound: from Studio's normal folder, not muted, so it can be heard".into()),
            Sound::Pending => Some("no audio session yet: gate mutes it as soon as Studio opens one".into()),
            Sound::Muted => None,
            Sound::NotMuted(why) => Some(why.clone()),
        }
    }
}

/// One Windows audio session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The mixer's handle for [`Mixer::mute`].
    pub key: usize,
    pub pid: u32,
    /// `IAudioSessionControl2::GetSessionIdentifier`: `{device}|\Device\HarddiskVolume3\...\RobloxStudioBeta.exe%b{...}`.
    pub id: String,
    /// The process's program in the kernel's form (`\Device\HarddiskVolume3\...`), None when it
    /// couldn't be read.
    pub image: Option<String>,
    pub muted: bool,
}

/// Windows' audio sessions, or a fake list in tests.
pub trait Mixer {
    /// Every session on every active output device, read now.
    fn sessions(&mut self) -> Result<Vec<Session>, String>;
    /// Mutes session `key` of the last [`Mixer::sessions`], only if its identifier is still
    /// inside `folder`; true when Windows then says it is muted.
    fn mute(&mut self, key: usize, folder: &Folder) -> Result<bool, String>;
}

/// gate's own Studio folder as audio sessions name it: the kernel's form of the path
/// (`\device\harddiskvolume3\users\...\.gate\studio-win\`), lowercase, ending in `\`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    /// The folder as people read it.
    pub shown: String,
    forms: Vec<String>,
}

fn lower(s: &str) -> String {
    s.replace('/', "\\").to_lowercase()
}

impl Folder {
    /// `forms`: the folder's path(s) in the kernel's form; a trailing `\` is added.
    pub fn new(shown: impl Into<String>, forms: &[&str]) -> Folder {
        let forms = forms
            .iter()
            .map(|f| lower(f).trim_end_matches('\\').to_string() + "\\")
            .filter(|f| f.len() > 1)
            .collect();
        Folder { shown: shown.into(), forms }
    }

    /// Whether the program path `path` is inside the folder. A path with a `.` or `..` part, or
    /// an empty one (`\\`), never is: Windows writes neither, and `..` could lead back out.
    pub fn holds(&self, path: &str) -> bool {
        let p = lower(path);
        let odd = p.split('\\').skip(1).any(|part| part.is_empty() || part == "." || part == "..");
        !odd && self.forms.iter().any(|f| p.starts_with(f.as_str()))
    }

    /// Whether the session identifier `id` names a program inside the folder.
    pub fn holds_session(&self, id: &str) -> bool {
        session_program(id).is_some_and(|p| self.holds(p))
    }
}

/// The program path in a session identifier: between the first `|` and `%b`. None when the
/// identifier isn't of that form.
pub fn session_program(id: &str) -> Option<&str> {
    let (_, rest) = id.split_once('|')?;
    let end = rest.to_ascii_lowercase().find("%b").unwrap_or(rest.len());
    Some(&rest[..end]).filter(|p| !p.is_empty())
}

/// The processes of one copy whose sessions gate mutes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    pub pids: Vec<u32>,
}

/// One mute pass: reads the sessions once, mutes every session of each target's processes that
/// is inside `folder` (and not muted yet), and says each target's [`Sound`]. A session outside
/// the folder is never touched: its copy is `NotMuted` with the path. No session yet: `Pending`.
pub fn pass(mixer: Result<&mut dyn Mixer, String>, folder: Result<&Folder, String>, targets: &[Target]) -> Vec<(String, Sound)> {
    let all = |s: Sound| targets.iter().map(|t| (t.id.clone(), s.clone())).collect();
    if targets.is_empty() {
        return vec![];
    }
    let folder = match folder {
        Ok(f) => f,
        Err(e) => return all(Sound::NotMuted(format!("gate can't tell where its own Studio folder is for Windows ({e}), so it mutes nothing"))),
    };
    let mixer = match mixer {
        Ok(m) => m,
        Err(e) => return all(Sound::NotMuted(format!("Windows' audio sessions can't be read ({e}); gate tries again"))),
    };
    let sessions = match mixer.sessions() {
        Ok(s) => s,
        Err(e) => return all(Sound::NotMuted(format!("Windows' audio sessions can't be read ({e}); gate tries again"))),
    };
    let mut out = vec![];
    for t in targets {
        let mut why: Option<String> = None;
        let mut seen = 0;
        for s in sessions.iter().filter(|s| t.pids.contains(&s.pid)) {
            seen += 1;
            let program = session_program(&s.id).unwrap_or(&s.id);
            let refuse = if !folder.holds_session(&s.id) {
                Some(format!(
                    "process {} plays from {program}, outside gate's own Studio folder {}. gate mutes only Studios started from there, so the mute never carries over to your own Studio",
                    s.pid, folder.shown
                ))
            } else {
                match &s.image {
                    None => Some(format!("gate can't read process {}'s program, so it doesn't mute it", s.pid)),
                    Some(i) if !folder.holds(i) => Some(format!("process {} runs {i}, outside gate's own Studio folder {}, so gate doesn't mute it", s.pid, folder.shown)),
                    Some(_) => None,
                }
            };
            if let Some(r) = refuse {
                why.get_or_insert(r);
                continue;
            }
            if s.muted {
                continue;
            }
            match mixer.mute(s.key, folder) {
                Ok(true) => {}
                Ok(false) => {
                    why.get_or_insert(format!("Windows didn't keep the mute on process {}'s audio; gate tries again", s.pid));
                }
                Err(e) => {
                    why.get_or_insert(format!("couldn't mute process {}'s audio ({e}); gate tries again", s.pid));
                }
            }
        }
        let sound = match (why, seen) {
            (Some(w), _) => Sound::NotMuted(w),
            (None, 0) => Sound::Pending,
            (None, _) => Sound::Muted,
        };
        out.push((t.id.clone(), sound));
    }
    out
}

/// gate's own Studio folder `root` as audio sessions name it ([`Folder`]): the real path
/// (junctions resolved, as Windows names a program), its drive swapped for the kernel's device.
#[cfg(windows)]
pub fn folder_of(root: &Path) -> Result<Folder, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
    let real = std::fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let s = real.to_string_lossy().to_string();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
    let b = s.as_bytes();
    if b.len() < 3 || b[1] != b':' || b[2] != b'\\' {
        return Err(format!("{s} isn't on a drive letter"));
    }
    let drive: Vec<u16> = s[..2].encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { QueryDosDeviceW(PCWSTR(drive.as_ptr()), Some(&mut buf)) } as usize;
    if n == 0 {
        return Err(format!("Windows names no device for drive {}", &s[..2]));
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(n);
    let device = String::from_utf16_lossy(&buf[..end]);
    Ok(Folder::new(s.clone(), &[&format!("{device}{}", &s[2..])]))
}

#[cfg(not(windows))]
pub fn folder_of(_root: &Path) -> Result<Folder, String> {
    Err("the mute is Windows only".into())
}

#[cfg(windows)]
pub use win::WinMixer;

#[cfg(windows)]
mod win {
    use super::{Folder, Mixer, Session};
    use windows::core::Interface;
    use windows::Win32::Media::Audio::{
        eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

    /// `AUDCLNT_S_NO_SINGLE_PROCESS` (audioclient.h): `AUDCLNT_SUCCESS(0x00d)`.
    const AUDCLNT_S_NO_SINGLE_PROCESS: windows::core::HRESULT = windows::core::HRESULT(0x0889_000D);

    /// Windows' audio sessions through Core Audio, on the thread that made it (COM, one
    /// multithreaded apartment). Only `SetMute(true)` is ever called, never on a session outside
    /// the folder [`Mixer::mute`] is given.
    pub struct WinMixer {
        held: Vec<(IAudioSessionControl2, ISimpleAudioVolume)>,
        com: bool,
    }

    impl WinMixer {
        pub fn new() -> Result<WinMixer, String> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_err() {
                return Err(format!("COM didn't start: {hr:?}"));
            }
            Ok(WinMixer { held: vec![], com: true })
        }

        fn identifier(c: &IAudioSessionControl2) -> Result<String, String> {
            unsafe {
                let p = c.GetSessionIdentifier().map_err(|e| e.to_string())?;
                let s = p.to_string().map_err(|e| e.to_string());
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
        }
    }

    impl Drop for WinMixer {
        fn drop(&mut self) {
            self.held.clear();
            if self.com {
                unsafe { CoUninitialize() };
            }
        }
    }

    impl Mixer for WinMixer {
        fn sessions(&mut self) -> Result<Vec<Session>, String> {
            self.held.clear();
            let mut out = vec![];
            unsafe {
                let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("audio devices: {e}"))?;
                let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).map_err(|e| format!("audio devices: {e}"))?;
                let n = devices.GetCount().map_err(|e| format!("audio devices: {e}"))?;
                for d in 0..n {
                    // A device that goes away meanwhile is skipped; the next pass reads again.
                    let Ok(dev) = devices.Item(d) else { continue };
                    let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
                    let Ok(list) = mgr.GetSessionEnumerator() else { continue };
                    let Ok(count) = list.GetCount() else { continue };
                    for i in 0..count {
                        let Ok(c) = list.GetSession(i) else { continue };
                        let (Ok(c2), Ok(vol)) = (c.cast::<IAudioSessionControl2>(), c.cast::<ISimpleAudioVolume>()) else { continue };
                        // A session of several processes has no single pid: Windows still gives
                        // the first one, with the success code AUDCLNT_S_NO_SINGLE_PROCESS,
                        // which the wrapper reads as Ok. Such a session is never a copy's alone.
                        let mut pid = 0u32;
                        let hr = (Interface::vtable(&c2).GetProcessId)(Interface::as_raw(&c2), &mut pid);
                        if hr.is_err() || hr == AUDCLNT_S_NO_SINGLE_PROCESS {
                            continue;
                        }
                        let Ok(id) = Self::identifier(&c2) else { continue };
                        let Ok(muted) = vol.GetMute() else { continue };
                        let image = if pid == 0 { None } else { crate::runner::image_path(pid, true).ok() };
                        out.push(Session { key: self.held.len(), pid, id, image, muted: muted.as_bool() });
                        self.held.push((c2, vol));
                    }
                }
            }
            Ok(out)
        }

        fn mute(&mut self, key: usize, folder: &Folder) -> Result<bool, String> {
            let (c2, vol) = self.held.get(key).ok_or("no such session")?;
            // Read again right before: only a session inside gate's own folder is ever muted.
            let id = Self::identifier(c2)?;
            if !folder.holds_session(&id) {
                return Err(format!("its session is outside {} now", folder.shown));
            }
            unsafe {
                vol.SetMute(true, std::ptr::null()).map_err(|e| e.to_string())?;
                Ok(vol.GetMute().map_err(|e| e.to_string())?.as_bool())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Session identifiers as Windows writes them (spike "Sound"): the kernel's device form,
    /// never a drive letter.
    const OURS: &str = r"\Device\HarddiskVolume3\Users\p\.gate\studio-win";
    const NORMAL_EXE: &str = r"\Device\HarddiskVolume3\Users\p\AppData\Local\Roblox\Versions\version-1c723b482cbb4ba4\RobloxStudioBeta.exe";
    const OUR_EXE: &str = r"\Device\HarddiskVolume3\Users\p\.gate\studio-win\version-1c723b482cbb4ba4\RobloxStudioBeta.exe";

    fn id(exe: &str) -> String {
        format!("{{0.0.0.00000000}}.{{8b5a7d1e-0000-0000-0000-000000000001}}|{exe}%b{{00000000-0000-0000-0000-000000000000}}")
    }

    /// A fake session list: records every mute asked for, and what it then reports.
    #[derive(Default)]
    struct Fake {
        list: Vec<Session>,
        muted: Vec<usize>,
        keeps: bool,
        fail: Option<String>,
    }

    impl Mixer for Fake {
        fn sessions(&mut self) -> Result<Vec<Session>, String> {
            match &self.fail {
                Some(e) => Err(e.clone()),
                None => Ok(self.list.clone()),
            }
        }
        fn mute(&mut self, key: usize, folder: &Folder) -> Result<bool, String> {
            assert!(folder.holds_session(&self.list[key].id), "asked to mute a session outside gate's folder");
            self.muted.push(key);
            Ok(self.keeps)
        }
    }

    fn session(key: usize, pid: u32, exe: &str, muted: bool) -> Session {
        Session { key, pid, id: id(exe), image: Some(exe.to_string()), muted }
    }

    fn folder() -> Folder {
        Folder::new(r"C:\Users\p\.gate\studio-win", &[OURS])
    }

    fn target(id: &str, pids: &[u32]) -> Target {
        Target { id: id.into(), pids: pids.to_vec() }
    }

    #[test]
    fn a_session_identifier_is_read_in_the_kernels_form_only() {
        let f = folder();
        assert_eq!(session_program(&id(OUR_EXE)), Some(OUR_EXE));
        assert!(f.holds_session(&id(OUR_EXE)));
        assert!(f.holds_session(&id(&OUR_EXE.to_uppercase())));
        assert!(!f.holds_session(&id(NORMAL_EXE)));
        // a drive letter never matches: Windows doesn't write one
        assert!(!f.holds_session(&id(r"C:\Users\p\.gate\studio-win\version-1\RobloxStudioBeta.exe")));
        // a folder whose name only starts the same isn't inside
        assert!(!f.holds_session(&id(r"\Device\HarddiskVolume3\Users\p\.gate\studio-win2\x.exe")));
        assert!(!f.holds_session("no bar here"));
    }

    /// Path tricks that could lead a mute out of gate's folder all read "outside": a `..` back
    /// out, `.` and doubled separators, the `\\?\` and `\??\` prefixes, a drive letter, a short
    /// (8.3) name of the folder. Windows names programs in none of these forms, so nothing real
    /// is lost.
    #[test]
    fn path_tricks_never_count_as_inside_gates_folder() {
        let f = folder();
        let normal = r"\Device\HarddiskVolume3\Users\p\AppData\Local\Roblox\Versions\version-1\RobloxStudioBeta.exe";
        for tricky in [
            format!(r"{OURS}\..\..\AppData\Local\Roblox\Versions\version-1\RobloxStudioBeta.exe"),
            format!(r"{OURS}\version-1\..\..\..\AppData\Local\Roblox\Versions\version-1\RobloxStudioBeta.exe"),
            format!(r"{OURS}\.\version-1\RobloxStudioBeta.exe"),
            format!(r"{OURS}\\version-1\RobloxStudioBeta.exe"),
            format!(r"\\?\{OURS}\version-1\RobloxStudioBeta.exe"),
            format!(r"\??\{OURS}\version-1\RobloxStudioBeta.exe"),
            r"\\?\C:\Users\p\.gate\studio-win\version-1\RobloxStudioBeta.exe".to_string(),
            r"\Device\HarddiskVolume3\Users\p\.gate\STUDIO~1\version-1\RobloxStudioBeta.exe".to_string(),
            r"\Device\HarddiskVolume3\Users\p\.gate\studio-win".to_string(),
            r"\Device\HarddiskVolume4\Users\p\.gate\studio-win\version-1\RobloxStudioBeta.exe".to_string(),
            normal.to_string(),
        ] {
            assert!(!f.holds(&tricky), "{tricky}");
            assert!(!f.holds_session(&id(&tricky)), "{tricky}");
        }
        // forward slashes and case are the same path, still inside
        assert!(f.holds(&OUR_EXE.replace('\\', "/").to_uppercase()));
        let mut m = Fake { keeps: true, ..Fake::default() };
        m.list = vec![session(0, 10, &format!(r"{OURS}\..\..\AppData\Local\Roblox\Versions\version-1\RobloxStudioBeta.exe"), false)];
        let out = pass(Ok(&mut m), Ok(&f), &[target("a", &[10])]);
        assert!(matches!(&out[0].1, Sound::NotMuted(_)), "{out:?}");
        assert!(m.muted.is_empty());
    }

    #[test]
    fn only_sessions_of_the_copys_processes_inside_gates_folder_are_muted() {
        let mut m = Fake { keeps: true, ..Fake::default() };
        m.list = vec![
            session(0, 10, OUR_EXE, false),    // the copy's Studio
            session(1, 11, OUR_EXE, false),    // its multiplayer client
            session(2, 99, NORMAL_EXE, false), // the person's own Studio
            session(3, 12, OUR_EXE, true),     // another copy, already muted
        ];
        let out = pass(Ok(&mut m), Ok(&folder()), &[target("a", &[10, 11]), target("b", &[12])]);
        assert_eq!(out, [("a".to_string(), Sound::Muted), ("b".to_string(), Sound::Muted)]);
        assert_eq!(m.muted, [0, 1], "never the person's Studio, never one already muted");
    }

    #[test]
    fn a_copy_running_from_studios_normal_folder_is_never_muted_and_says_why() {
        let mut m = Fake { keeps: true, ..Fake::default() };
        m.list = vec![session(0, 10, NORMAL_EXE, false), session(1, 11, OUR_EXE, false)];
        let out = pass(Ok(&mut m), Ok(&folder()), &[target("a", &[10, 11])]);
        let Sound::NotMuted(why) = &out[0].1 else { panic!("{out:?}") };
        assert!(why.contains("outside gate's own Studio folder") && why.contains("version-1c723b482cbb4ba4"), "{why}");
        assert_eq!(m.muted, [1], "the session inside is still muted; the one outside never");
    }

    #[test]
    fn a_session_whose_process_runs_elsewhere_is_left_alone() {
        let mut m = Fake { keeps: true, ..Fake::default() };
        // the identifier says gate's folder, the process's own program doesn't (or can't be read)
        m.list = vec![
            Session { key: 0, pid: 10, id: id(OUR_EXE), image: Some(NORMAL_EXE.into()), muted: false },
            Session { key: 1, pid: 11, id: id(OUR_EXE), image: None, muted: false },
        ];
        let out = pass(Ok(&mut m), Ok(&folder()), &[target("a", &[10]), target("b", &[11])]);
        assert!(matches!(&out[0].1, Sound::NotMuted(w) if w.contains("runs")), "{out:?}");
        assert!(matches!(&out[1].1, Sound::NotMuted(w) if w.contains("can't read")), "{out:?}");
        assert!(m.muted.is_empty());
    }

    /// The folder's kernel form agrees with how Windows names a running program: this test's
    /// own exe, read back in the kernel's form, is inside `folder_of` its folder.
    #[cfg(windows)]
    #[test]
    fn gates_folder_in_the_kernels_form_holds_a_program_started_from_it() {
        let exe = std::env::current_exe().unwrap();
        let f = folder_of(exe.parent().unwrap()).unwrap();
        let native = crate::runner::image_path(std::process::id(), true).unwrap();
        assert!(native.to_ascii_lowercase().starts_with(r"\device\"), "{native}");
        assert!(f.holds(&native), "{f:?} doesn't hold {native}");
        assert!(!f.holds(&exe.to_string_lossy()), "a drive-letter path is never the kernel's form");
    }

    #[test]
    fn no_session_yet_is_pending_and_failures_say_so() {
        let mut m = Fake { keeps: false, ..Fake::default() };
        m.list = vec![session(0, 10, OUR_EXE, false)];
        let out = pass(Ok(&mut m), Ok(&folder()), &[target("a", &[10]), target("b", &[20])]);
        assert!(matches!(&out[0].1, Sound::NotMuted(w) if w.contains("didn't keep")), "{out:?}");
        assert_eq!(out[1].1, Sound::Pending);
        let mut bad = Fake { fail: Some("no audio service".into()), ..Fake::default() };
        let out = pass(Ok(&mut bad), Ok(&folder()), &[target("a", &[10])]);
        assert!(matches!(&out[0].1, Sound::NotMuted(w) if w.contains("no audio service")), "{out:?}");
        let out = pass(Ok(&mut Fake::default()), Err("no drive".into()), &[target("a", &[10])]);
        assert!(matches!(&out[0].1, Sound::NotMuted(w) if w.contains("no drive")), "{out:?}");
        assert!(pass(Err("COM".into()), Ok(&folder()), &[]).is_empty());
    }
}

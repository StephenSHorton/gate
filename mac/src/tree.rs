//! Which processes are a Studio's (design sections 3.2 and 19). macOS can't follow forks for us, so
//! every look walks the parent pids, and what was found before is remembered, so a child whose
//! parent died stays in the set.
//!
//! **Another Studio under it is never one of them**, nor is anything below that one: macOS gives
//! the files the person opens to the hidden Studio, which starts the person's Studio as its child.

use crate::record::Id;

/// What a process runs, as far as it matters here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Studio,
    Other,
    /// Can't be told (yet).
    Unknown,
}

/// What the program at `path` is, under a Studio whose program is called `studio`. A process that
/// was only just forked still runs its parent's, so a Studio's counts as a Studio.
pub fn kind_of(path: &str, studio: &str) -> Kind {
    let name = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    match name.as_str() {
        "" => Kind::Unknown,
        n if n.starts_with("robloxstudio") || n == studio.to_ascii_lowercase() => Kind::Studio,
        _ => Kind::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proc {
    pub id: Id,
    pub ppid: u32,
}

/// The user's living processes (no zombies), and the pids that couldn't be read.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub procs: Vec<Proc>,
    pub unreadable: Vec<u32>,
}

impl Snapshot {
    pub fn has(&self, id: Id) -> bool {
        self.procs.iter().any(|p| p.id == id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    pub main: Id,
    /// Every living descendant that is gate's to end, oldest first.
    pub children: Vec<Id>,
    /// The other Studios under it at the last look. Not gate's.
    pub studios: Vec<Id>,
}

impl Tree {
    pub fn new(main: Id) -> Tree {
        Tree { main, children: Vec::new(), studios: Vec::new() }
    }

    pub fn holds(&self, pid: u32) -> Option<Id> {
        std::iter::once(&self.main).chain(&self.children).find(|id| id.pid == pid).copied()
    }

    pub fn ids(&self) -> Vec<Id> {
        std::iter::once(self.main).chain(self.children.iter().copied()).collect()
    }

    /// Brings the children up to date; true if they changed. The process group proves nothing: the
    /// person's Studio inherits it too.
    pub fn look(&mut self, snap: &Snapshot, kind: impl Fn(Id) -> Kind) -> bool {
        // A parent is older than its child; else the pid was reused in between.
        let born = |p: &Proc, of: &[Id]| of.iter().any(|q| q.pid == p.ppid && q.created <= p.id.created);
        let (mut now, mut studios, mut parents) = (Vec::new(), Vec::new(), Vec::new());
        for c in self.children.iter().copied() {
            if !snap.has(c) {
                if snap.unreadable.contains(&c.pid) {
                    now.push(c);
                }
                continue;
            }
            match kind(c) {
                Kind::Studio => studios.push(c),
                Kind::Other => {
                    now.push(c);
                    parents.push(c);
                }
                Kind::Unknown => now.push(c), // once proven; asked again before any kill
            }
        }
        // A dead main's pid may be someone else's by now.
        if snap.has(self.main) {
            parents.push(self.main);
        }
        let mut judged: Vec<Id> = now.iter().chain(&studios).copied().collect();
        loop {
            let new = |p: &&Proc| p.id.pid > 1 && p.id.pid != self.main.pid && !judged.contains(&p.id) && born(p, &parents);
            let found: Vec<Id> = snap.procs.iter().filter(new).map(|p| p.id).collect();
            if found.is_empty() {
                break;
            }
            for id in found {
                judged.push(id);
                match kind(id) {
                    Kind::Studio => studios.push(id),
                    Kind::Other => {
                        now.push(id);
                        parents.push(id);
                    }
                    Kind::Unknown => {} // the next look asks again
                }
            }
        }
        // What is below another Studio goes with it, remembered or not.
        let mut barred = studios.clone();
        loop {
            let found: Vec<Id> = snap.procs.iter().filter(|p| p.id != self.main && !barred.contains(&p.id) && born(p, &barred)).map(|p| p.id).collect();
            if found.is_empty() {
                break;
            }
            barred.extend(found);
        }
        now.retain(|c| !barred.contains(c));
        now.sort_by_key(|c| (c.created, c.pid));
        let changed = now != self.children;
        self.children = now;
        self.studios = studios;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(pid: u32, created: u64) -> Id {
        Id { pid, created }
    }

    /// pid, start, parent
    fn snap(procs: &[(u32, u64, u32)]) -> Snapshot {
        let procs = procs.iter().map(|&(pid, created, ppid)| Proc { id: id(pid, created), ppid }).collect();
        Snapshot { procs, unreadable: vec![] }
    }

    fn other(_: Id) -> Kind {
        Kind::Other
    }

    #[test]
    fn a_reparented_child_stays_and_a_reused_pid_goes() {
        let mut t = Tree::new(id(50, 100));
        let all = snap(&[(49, 90, 1), (50, 100, 49), (60, 110, 50), (61, 120, 60), (99, 130, 1)]);
        assert!(t.look(&all, other));
        assert_eq!(t.children, [id(60, 110), id(61, 120)]);
        assert!(!t.look(&all, other));
        assert_eq!((t.holds(61), t.holds(99), t.holds(1)), (Some(id(61, 120)), None, None));
        assert_eq!(t.ids(), [id(50, 100), id(60, 110), id(61, 120)]);
        // 60 died, so 61 went to launchd; it is still the Studio's, and so is what it starts.
        assert!(t.look(&snap(&[(50, 100, 49), (61, 120, 1), (62, 140, 61)]), other));
        assert_eq!(t.children, [id(61, 120), id(62, 140)]);
        // 61's pid now belongs to something else, with a child of its own.
        assert!(t.look(&snap(&[(50, 100, 49), (61, 500, 1), (70, 510, 61)]), other));
        assert!(t.children.is_empty());
        // One that can't be read for once isn't forgotten.
        t.look(&all, other);
        let mut blind = snap(&[(50, 100, 49)]);
        blind.unreadable = vec![60];
        t.look(&blind, other);
        assert_eq!(t.children, [id(60, 110)]);
        // The Studio's pid reused: its new owner's children aren't ours, the remembered one is.
        t.look(&snap(&[(50, 900, 1), (60, 110, 1), (80, 910, 50)]), other);
        assert_eq!(t.children, [id(60, 110)]);
    }

    #[test]
    fn another_studio_and_all_below_it_are_never_ours() {
        let studio = |s: u32| move |i: Id| if i.pid == s { Kind::Studio } else { Kind::Other };
        // 70 is the person's, with 71 and 72 below; 60 is ours.
        let all = snap(&[(50, 100, 1), (60, 110, 50), (70, 120, 50), (71, 130, 70), (72, 140, 71)]);
        let mut t = Tree::new(id(50, 100));
        t.look(&all, studio(70));
        assert_eq!((&t.children[..], &t.studios[..]), (&[id(60, 110)][..], &[id(70, 120)][..]));
        // Remembered from before it was one (or from an older gate's record): it goes, and all below.
        let mut t = Tree::new(id(50, 100));
        t.look(&all, other);
        assert_eq!(t.children.len(), 4);
        assert!(t.look(&all, studio(70)));
        assert_eq!(t.children, [id(60, 110)]);
        // The same when the Studio that started it is dead, and what it left behind stays out.
        let mut t = Tree { children: vec![id(70, 120), id(71, 130)], ..Tree::new(id(50, 100)) };
        t.look(&snap(&[(70, 120, 1), (71, 130, 70)]), studio(70));
        assert!(t.children.is_empty());
        t.look(&snap(&[(50, 100, 1), (71, 130, 1)]), other);
        assert!(t.children.is_empty());
        // One that starts under a helper of ours.
        let mut t = Tree::new(id(50, 100));
        t.look(&all, studio(71));
        assert_eq!(t.children, [id(60, 110), id(70, 120)]);
    }

    #[test]
    fn one_that_cant_be_told_is_asked_about_again() {
        let all = snap(&[(50, 100, 1), (60, 110, 50), (61, 120, 60)]);
        for doubt in [Kind::Unknown, Kind::Studio] {
            let mut t = Tree::new(id(50, 100));
            // just forked: a Studio's program still, or none that can be read
            t.look(&all, |i| if i.pid == 60 { doubt } else { Kind::Other });
            assert!(t.children.is_empty());
            t.look(&all, other);
            assert_eq!(t.children, [id(60, 110), id(61, 120)]);
        }
    }

    #[test]
    fn a_studio_is_told_by_its_program() {
        for (path, want) in [
            ("/Applications/RobloxStudio.app/Contents/MacOS/RobloxStudio", Kind::Studio),
            ("/x/robloxstudiobeta", Kind::Studio),
            ("/x/gate-fake-studio", Kind::Studio),
            ("/Applications/RobloxStudio.app/Contents/MacOS/RobloxCrashHandler", Kind::Other),
            ("/x/gate-fake-studio/helper", Kind::Other),
            ("", Kind::Unknown),
        ] {
            assert_eq!(kind_of(path, "gate-fake-studio"), want, "{path}");
        }
    }
}

//! Which processes are a Studio's (design section 3.2, "Descendants"). macOS can't follow forks
//! for us, so every look walks the parent pids (and, on route A, the process group) and what was
//! found before is remembered, so a child whose parent died stays in the set.

use crate::record::Id;
use crate::route::Route;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proc {
    pub id: Id,
    pub ppid: u32,
    pub pgid: u32,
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
    pub route: Route,
    /// Every living descendant, oldest first.
    pub children: Vec<Id>,
}

impl Tree {
    pub fn new(main: Id, route: Route) -> Tree {
        Tree { main, route, children: Vec::new() }
    }

    pub fn holds(&self, pid: u32) -> Option<Id> {
        std::iter::once(&self.main).chain(&self.children).find(|id| id.pid == pid).copied()
    }

    pub fn ids(&self) -> Vec<Id> {
        std::iter::once(self.main).chain(self.children.iter().copied()).collect()
    }

    /// Brings the children up to date; true if they changed. `unreaped`: the main process is the
    /// caller's own child and not reaped, so its group's number can't belong to anyone else even
    /// if it is dead.
    pub fn look(&mut self, snap: &Snapshot, unreaped: bool) -> bool {
        let remembered = |c: &&Id| snap.has(**c) || snap.unreadable.contains(&c.pid);
        let mut now: Vec<Id> = self.children.iter().filter(remembered).copied().collect();
        let group = self.route.is_parent() && (unreaped || snap.has(self.main));
        // Parents whose children count. A dead main's pid may be someone else's by now.
        let mut parents: Vec<Id> = now.iter().copied().filter(|c| snap.has(*c)).collect();
        if snap.has(self.main) {
            parents.push(self.main);
        }
        loop {
            let ours = |p: &&Proc| {
                // A parent is older than its child; else the pid was reused in between.
                let born = parents.iter().any(|q| q.pid == p.ppid && q.created <= p.id.created);
                born || (group && p.pgid == self.main.pid)
            };
            let new = |p: &&Proc| p.id.pid > 1 && p.id.pid != self.main.pid && !now.contains(&p.id);
            let found: Vec<Id> = snap.procs.iter().filter(new).filter(ours).map(|p| p.id).collect();
            if found.is_empty() {
                break;
            }
            parents.extend(&found);
            now.extend(found);
        }
        now.sort_by_key(|c| (c.created, c.pid));
        let changed = now != self.children;
        self.children = now;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(pid: u32, created: u64) -> Id {
        Id { pid, created }
    }

    fn snap(procs: &[(u32, u64, u32, u32)]) -> Snapshot {
        let procs = procs.iter().map(|&(pid, created, ppid, pgid)| Proc { id: id(pid, created), ppid, pgid }).collect();
        Snapshot { procs, unreadable: vec![] }
    }

    #[test]
    fn a_reparented_child_stays_and_a_reused_pid_goes() {
        let mut t = Tree::new(id(50, 100), Route::Exec);
        let all = snap(&[(49, 90, 1, 49), (50, 100, 49, 50), (60, 110, 50, 50), (61, 120, 60, 61), (99, 130, 1, 99)]);
        assert!(t.look(&all, true));
        assert_eq!(t.children, [id(60, 110), id(61, 120)]);
        assert!(!t.look(&all, true));
        // 60 died, so 61 went to launchd, in a group of its own; it is still the Studio's, and so
        // is what it starts.
        assert!(t.look(&snap(&[(50, 100, 49, 50), (61, 120, 1, 61), (62, 140, 61, 62)]), true));
        assert_eq!(t.children, [id(61, 120), id(62, 140)]);
        // 61's pid now belongs to something else, with a child of its own.
        assert!(t.look(&snap(&[(50, 100, 49, 50), (61, 500, 1, 61), (70, 510, 61, 61)]), true));
        assert!(t.children.is_empty());
        // One that can't be read for once isn't forgotten.
        t.look(&all, true);
        let mut blind = snap(&[(50, 100, 49, 50)]);
        blind.unreadable = vec![60];
        t.look(&blind, true);
        assert_eq!(t.children, [id(60, 110)]);
    }

    #[test]
    fn a_dead_studios_group_counts_only_while_it_cant_be_reused() {
        // In the group, parent gone: found even if the Studio is dead but not reaped.
        let s = snap(&[(60, 110, 1, 50)]);
        let mut t = Tree::new(id(50, 100), Route::Exec);
        t.look(&s, true);
        assert_eq!(t.children, [id(60, 110)]);
        let mut t = Tree::new(id(50, 100), Route::Exec);
        assert!(!t.look(&s, false), "the number may be anyone's");
    }

    #[test]
    fn opened_by_launchd_only_parent_pids_count() {
        let mut t = Tree::new(id(50, 100), Route::Open);
        // The person's own Studio and other apps have the same parent: launchd.
        let s = snap(&[(49, 90, 1, 49), (50, 100, 1, 50), (51, 105, 1, 51), (52, 106, 1, 50), (60, 110, 50, 60)]);
        assert!(t.look(&s, false));
        assert_eq!(t.children, [id(60, 110)]);
        assert_eq!(t.ids(), [id(50, 100), id(60, 110)]);
        assert_eq!((t.holds(60), t.holds(51), t.holds(1)), (Some(id(60, 110)), None, None));
        // The Studio's pid reused: its new owner's children aren't ours, the remembered one is.
        t.look(&snap(&[(50, 900, 1, 50), (60, 110, 1, 60), (80, 910, 50, 80)]), false);
        assert_eq!(t.children, [id(60, 110)]);
    }
}

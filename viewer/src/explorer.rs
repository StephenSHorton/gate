//! The window's side panels: the file's instance tree (left), the selected instance's
//! properties (right), and the list of what is drawn approximately. Read-only.
//!
//! [`Objects`] is the file: the `WeakDom` and a flat index of it in tree order, built once a
//! load. [`Explorer`] is one window's state over it: what is open, the search, the selection.
//! The list of visible rows is made again only when one of those changes, and only the rows
//! on screen are drawn, so a place of 100k instances stays quick.

use std::ops::Range;
use std::sync::Arc;

use egui::{pos2, vec2, Align2, Color32, RichText, Sense, TextStyle};
use glam::Vec3;
use rbx_dom_weak::types::Ref;
use rbx_dom_weak::{Instance, WeakDom};

use crate::load::Loaded;
use crate::props::{details, one_line, path_of, Details, Prop};
use crate::scene::{Approximation, Bounds, Scene, SceneRefs};

/// `Node::parent` of the file's roots.
const NO_PARENT: u32 = u32::MAX;

/// See [`Objects::place`].
type Place = Vec<(String, usize)>;

#[derive(Debug, Clone, Copy)]
struct Node {
    id: Ref,
    parent: u32,
    /// The first node after this one's descendants.
    end: u32,
    depth: u32,
}

/// A file's instances. A node is an index into `nodes`: depth first, in the file's order.
#[derive(Debug)]
pub struct Objects {
    /// Shared with the thread that builds the scene again as assets arrive.
    pub dom: Arc<WeakDom>,
    nodes: Vec<Node>,
    /// The node of each of the scene's draws (ascending), and of each approximation.
    draws: Vec<u32>,
    approximations: Vec<u32>,
}

impl Objects {
    pub fn new(loaded: Loaded, refs: &SceneRefs) -> Objects {
        let dom = Arc::new(loaded.dom);
        let mut nodes: Vec<Node> = vec![];
        let mut stack: Vec<(Ref, u32, u32)> = dom.root().children().iter().rev().map(|r| (*r, NO_PARENT, 0)).collect();
        while let Some((id, parent, depth)) = stack.pop() {
            let Some(inst) = dom.get_by_ref(id) else { continue };
            let at = nodes.len() as u32;
            nodes.push(Node { id, parent, end: at + 1, depth });
            stack.extend(inst.children().iter().rev().map(|r| (*r, at, depth + 1)));
        }
        for i in (0..nodes.len()).rev() {
            let Node { parent, end, .. } = nodes[i];
            if parent != NO_PARENT {
                let p = &mut nodes[parent as usize];
                p.end = p.end.max(end);
            }
        }
        let mut o = Objects { dom, nodes, draws: vec![], approximations: vec![] };
        o.drawn_by(refs);
        o
    }

    /// Takes another scene of the same file.
    pub fn drawn_by(&mut self, refs: &SceneRefs) {
        // The scene is built in this same order.
        let find = |refs: &[Ref]| {
            let mut at = 0;
            refs.iter()
                .map(|r| {
                    while at < self.nodes.len() && self.nodes[at].id != *r {
                        at += 1;
                    }
                    at as u32
                })
                .collect::<Vec<_>>()
        };
        (self.draws, self.approximations) = (find(&refs.draws), find(&refs.approximations));
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn instance(&self, node: u32) -> Option<&Instance> {
        self.dom.get_by_ref(self.nodes.get(node as usize)?.id)
    }

    fn is_leaf(&self, node: u32) -> bool {
        self.nodes[node as usize].end == node + 1
    }

    /// The node of the scene's draw `i`.
    pub fn of_draw(&self, i: usize) -> Option<u32> {
        self.draws.get(i).copied()
    }

    fn of_ref(&self, id: Ref) -> Option<u32> {
        self.nodes.iter().position(|n| n.id == id).map(|i| i as u32)
    }

    fn ancestors(&self, node: u32) -> impl Iterator<Item = u32> + '_ {
        let up = |n: u32| self.nodes.get(n as usize).map(|n| n.parent).filter(|p| *p != NO_PARENT);
        std::iter::successors(up(node), move |n| up(*n))
    }

    /// The children of a node, or the file's roots.
    fn children(&self, of: Option<u32>) -> impl Iterator<Item = u32> + '_ {
        let (first, end) = of.map_or((0, self.nodes.len() as u32), |n| (n + 1, self.nodes[n as usize].end));
        let within = move |c: u32| (c < end).then_some(c);
        std::iter::successors(within(first), move |c| within(self.nodes[*c as usize].end))
    }

    /// The first instance at a dot path.
    pub fn find(&self, path: &str) -> Option<u32> {
        // Names may hold dots, so every child whose name fits is tried.
        let mut tries: Vec<(Option<u32>, &str)> = vec![(None, path)];
        while let Some((at, rest)) = tries.pop() {
            let mut deeper = vec![];
            for c in self.children(at) {
                let Some(after) = self.instance(c).and_then(|i| rest.strip_prefix(i.name.as_str())) else { continue };
                if after.is_empty() {
                    return Some(c);
                }
                if let Some(after) = after.strip_prefix('.') {
                    deeper.push((Some(c), after));
                }
            }
            tries.extend(deeper.into_iter().rev());
        }
        None
    }

    /// Where a node is, to find it in the file read again: at every level its name, and which
    /// one of that name.
    fn place(&self, node: u32) -> Place {
        let mut steps: Place = std::iter::once(node)
            .chain(self.ancestors(node))
            .filter_map(|s| {
                let name = &self.instance(s)?.name;
                let parent = Some(self.nodes[s as usize].parent).filter(|p| *p != NO_PARENT);
                let nth = self.children(parent).take_while(|c| *c < s).filter(|c| self.instance(*c).is_some_and(|i| i.name == *name)).count();
                Some((name.clone(), nth))
            })
            .collect();
        steps.reverse();
        steps
    }

    fn at_place(&self, place: &Place) -> Option<u32> {
        place.iter().try_fold(None, |at, (name, nth)| self.children(at).filter(|c| self.instance(*c).is_some_and(|i| i.name == *name)).nth(*nth).map(Some))?
    }

    /// The box around what is drawn of a node: the part's own, else around every part in it.
    fn corners(&self, scene: &Scene, node: u32) -> Option<[Vec3; 8]> {
        let n = self.nodes.get(node as usize)?;
        let first = self.draws.partition_point(|d| *d < node);
        let end = self.draws.partition_point(|d| *d < n.end);
        let draws = scene.draws.get(first..end)?;
        // (Terrain is many draws, and has none of its own.)
        if self.draws.get(first) == Some(&node) && self.draws.get(first + 1) != Some(&node) {
            return draws.first().map(|d| d.corners());
        }
        Bounds::from_points(draws.iter().flat_map(|d| d.corners())).map(|b| b.corners())
    }
}

/// Which of a node's children have a row.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Open {
    No,
    /// The ones that match the search, or hold a match.
    Matches,
    All,
}

#[derive(Debug, Clone)]
struct Found {
    open: Vec<Open>,
    /// Matches, and what holds them.
    shown: Vec<bool>,
}

#[derive(Debug, Clone)]
struct Selection {
    node: u32,
    details: Option<Details>,
    corners: Option<[Vec3; 8]>,
}

/// See [`Explorer::keep`].
#[derive(Debug)]
pub struct Kept {
    open: Vec<Place>,
    selected: Option<Place>,
    query: String,
}

/// One window's explorer.
#[derive(Debug, Clone, Default)]
pub struct Explorer {
    /// What is typed in the search field, and what `found` is for.
    pub query: String,
    searched: String,
    open: Vec<Open>,
    /// While searching: its own open and closed rows.
    found: Option<Found>,
    /// The nodes that have a row, top to bottom (ascending).
    rows: Vec<u32>,
    stale: bool,
    /// The widest row drawn so far.
    width: f32,
    scroll_to: Option<u32>,
    /// The rows drawn last.
    on_screen: Range<usize>,
    selected: Option<Selection>,
}

impl Explorer {
    /// Everything closed but the only root, or `Workspace`.
    pub fn new(o: &Objects) -> Explorer {
        let mut open = vec![Open::No; o.len()];
        let roots: Vec<u32> = o.children(None).collect();
        for r in &roots {
            if roots.len() == 1 || o.instance(*r).is_some_and(|i| i.class == "Workspace") {
                open[*r as usize] = Open::All;
            }
        }
        Explorer { open, stale: true, ..Default::default() }
    }

    /// What to carry over to the file read again. Holds nothing of `o`, which can go before
    /// the file is loaded: a big place is in memory once.
    pub fn keep(&self, o: &Objects) -> Kept {
        Kept {
            open: (0u32..).zip(&self.open).filter(|(_, s)| **s != Open::No).map(|(n, _)| o.place(n)).collect(),
            selected: self.selected.as_ref().map(|s| o.place(s.node)),
            query: self.query.clone(),
        }
    }

    /// The explorer for the file read again: open rows, search and selection stay.
    pub fn reloaded(kept: Kept, o: &Objects, scene: &Scene) -> Explorer {
        let mut ex = Explorer { open: vec![Open::No; o.len()], query: kept.query, stale: true, ..Default::default() };
        for n in kept.open.iter().filter_map(|p| o.at_place(p)) {
            ex.open[n as usize] = Open::All;
        }
        ex.select(o, scene, kept.selected.and_then(|p| o.at_place(&p)));
        ex
    }

    pub fn select(&mut self, o: &Objects, scene: &Scene, node: Option<u32>) {
        self.selected = node.map(|node| Selection {
            node,
            details: o.nodes.get(node as usize).and_then(|n| details(&o.dom, n.id)),
            corners: o.corners(scene, node),
        });
    }

    /// The selection again, on another scene of the same file.
    pub fn redrawn(&mut self, o: &Objects, scene: &Scene) {
        if let Some(s) = &mut self.selected {
            s.corners = o.corners(scene, s.node);
        }
    }

    /// Selects, and brings the row into view.
    pub fn go_to(&mut self, o: &Objects, scene: &Scene, node: Option<u32>) {
        self.select(o, scene, node);
        let Some(node) = node else { return };
        self.search(o);
        for a in o.ancestors(node) {
            self.open[a as usize] = Open::All;
            if let Some(f) = &mut self.found {
                f.shown[a as usize] = true;
                if f.open[a as usize] == Open::No {
                    f.open[a as usize] = Open::Matches;
                }
            }
        }
        if let Some(f) = &mut self.found {
            f.shown[node as usize] = true;
        }
        self.stale = true;
        self.scroll_to = Some(node);
    }

    /// The selected instance's properties.
    pub fn details(&self) -> Option<&Details> {
        self.selected.as_ref()?.details.as_ref()
    }

    /// The selected instance.
    pub fn selected_ref(&self, o: &Objects) -> Option<Ref> {
        o.nodes.get(self.selected.as_ref()?.node as usize).map(|n| n.id)
    }

    /// The box around the selection, if any of it is drawn.
    pub fn corners(&self) -> Option<[Vec3; 8]> {
        self.selected.as_ref()?.corners
    }

    /// Opens or closes a row.
    fn toggle(&mut self, node: u32) {
        let open = self.found.as_mut().map_or(&mut self.open, |f| &mut f.open);
        let s = &mut open[node as usize];
        *s = if *s == Open::No { Open::All } else { Open::No };
        self.stale = true;
    }

    /// Looks for what is typed, when that changed.
    fn search(&mut self, o: &Objects) {
        let query = self.query.trim().to_lowercase();
        if query == self.searched {
            return;
        }
        self.found = (!query.is_empty()).then(|| {
            let mut f = Found { open: vec![Open::No; o.len()], shown: vec![false; o.len()] };
            // Backwards, so what a node holds is known before it.
            for i in (0..o.len()).rev() {
                let hit = f.shown[i] || o.instance(i as u32).is_some_and(|x| holds(&x.name, &query) || holds(&x.class, &query));
                let parent = o.nodes[i].parent as usize;
                if hit {
                    f.shown[i] = true;
                    if parent < o.len() {
                        f.shown[parent] = true;
                        f.open[parent] = Open::Matches;
                    }
                }
            }
            f
        });
        // Back in the whole tree, at the selection.
        self.scroll_to = None;
        if let Some(s) = self.selected.as_ref().filter(|_| query.is_empty()) {
            for a in o.ancestors(s.node) {
                self.open[a as usize] = Open::All;
            }
            self.scroll_to = Some(s.node);
        }
        self.searched = query;
        self.stale = true;
    }

    /// Makes the list of rows again if it needs to be; whether it did.
    fn list(&mut self, o: &Objects) -> bool {
        self.search(o);
        let stale = std::mem::take(&mut self.stale);
        if stale {
            self.rows.clear();
            self.width = 0.0;
            let open = self.found.as_ref().map_or(&self.open, |f| &f.open);
            let mut i = 0;
            while i < o.nodes.len() {
                let n = o.nodes[i];
                let matches_only = match n.parent {
                    NO_PARENT => self.found.is_some(),
                    p => open[p as usize] == Open::Matches,
                };
                if matches_only && self.found.as_ref().is_some_and(|f| !f.shown[i]) {
                    i = n.end as usize;
                    continue;
                }
                self.rows.push(i as u32);
                i = if open[i] == Open::No { n.end as usize } else { i + 1 };
            }
        }
        stale
    }
}

/// Whether `text` holds `lower` (lower case), in any case.
fn holds(text: &str, lower: &str) -> bool {
    if text.is_ascii() {
        return lower.len() <= text.len() && text.as_bytes().windows(lower.len()).any(|w| w.eq_ignore_ascii_case(lower.as_bytes()));
    }
    text.to_lowercase().contains(lower)
}

const INDENT: f32 = 14.0;
/// Text beside what it belongs to (egui's own weak text is too faint on white).
const DIM: Color32 = Color32::from_gray(105);

/// The left panel's content: the search field and the tree.
pub fn tree(ui: &mut egui::Ui, o: &Objects, scene: &Scene, ex: &mut Explorer) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if !ex.query.is_empty() && ui.small_button("×").on_hover_text("Clear the search").clicked() {
                ex.query.clear();
            }
            ui.add(egui::TextEdit::singleline(&mut ex.query).id(egui::Id::unique("explorer search")).hint_text("Search").desired_width(f32::INFINITY));
        });
    });
    let remade = ex.list(o);
    let row_h = ui.text_style_height(&TextStyle::Body) + 4.0;
    let scroll_to = ex.scroll_to.and_then(|n| ex.rows.binary_search(&n).ok());
    let (mut clicked, mut toggled) = (None, None);
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut area = egui::ScrollArea::both().id_salt("tree").auto_shrink(false);
    if let Some(row) = scroll_to {
        let room = ui.available_size();
        // A deep row: to its name, not the space before it.
        let x = o.nodes[ex.rows[row] as usize].depth as f32 * INDENT;
        let deep = x > room.x * 0.6;
        if remade {
            // egui scrolls within what the tree measured a frame ago: next frame.
            if deep {
                ex.width = x + room.x;
            }
            ui.ctx().request_repaint();
        } else {
            if row <= ex.on_screen.start || row + 2 >= ex.on_screen.end {
                let most = (ex.rows.len() as f32 * row_h - room.y).max(0.0);
                area = area.vertical_scroll_offset((row as f32 * row_h - (room.y - row_h) / 2.0).clamp(0.0, most));
            }
            area = area.horizontal_scroll_offset(if deep { x - room.x * 0.2 } else { 0.0 });
            ex.scroll_to = None;
        }
    }
    area.show_rows(ui, row_h, ex.rows.len(), |ui, range| {
        let full = ex.width.max(ui.available_width());
        ui.set_min_width(full);
        ex.on_screen = range.clone();
        for node in &ex.rows[range] {
            let (rect, r) = ui.allocate_exact_size(vec2(full, row_h), Sense::click());
            let Some(inst) = o.instance(*node) else { continue };
            let x = rect.left() + o.nodes[*node as usize].depth as f32 * INDENT;
            let v = ui.visuals();
            let selected = ex.selected.as_ref().is_some_and(|s| s.node == *node);
            if selected {
                ui.painter().rect_filled(rect, 2.0, v.selection.bg_fill);
            } else if r.hovered() || r.context_menu_opened() {
                ui.painter().rect_filled(rect, 2.0, v.widgets.hovered.weak_bg_fill);
            }
            r.context_menu(|ui| copy_item(ui, "Copy path", || path_of(&o.dom, inst.referent())));
            let (strong, weak) = (v.strong_text_color(), if selected { v.text_color() } else { DIM });
            let leaf = o.is_leaf(*node);
            if !leaf {
                let open = ex.found.as_ref().map_or(&ex.open, |f| &f.open)[*node as usize] != Open::No;
                let c = pos2(x + 8.0, rect.center().y);
                let tri = if open { [vec2(-4.0, -2.5), vec2(4.0, -2.5), vec2(0.0, 3.5)] } else { [vec2(-2.5, -4.0), vec2(3.5, 0.0), vec2(-2.5, 4.0)] };
                ui.painter().add(egui::Shape::convex_polygon(tri.map(|t| c + t).to_vec(), v.text_color(), egui::Stroke::NONE));
            }
            let font = TextStyle::Body.resolve(ui.style());
            let name = ui.painter().text(pos2(x + 17.0, rect.center().y), Align2::LEFT_CENTER, one_line(&inst.name), font.clone(), strong);
            let class = ui.painter().text(pos2(name.right() + 8.0, rect.center().y), Align2::LEFT_CENTER, inst.class.as_str(), font, weak);
            ex.width = ex.width.max(class.right() + 6.0 - rect.left());
            if r.clicked() {
                let on_arrow = !leaf && r.interact_pointer_pos().is_some_and(|p| p.x < x + 16.0);
                *if on_arrow { &mut toggled } else { &mut clicked } = Some(*node);
            }
        }
    });
    if let Some(n) = toggled {
        ex.toggle(n);
        ui.ctx().request_repaint();
    }
    if let Some(n) = clicked {
        ex.select(o, scene, Some(n));
        ui.ctx().request_repaint();
    }
}

fn sample(ui: &mut egui::Ui, c: [u8; 3]) {
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    ui.painter().rect(rect, 2.0, Color32::from_rgb(c[0], c[1], c[2]), egui::Stroke::new(1.0, Color32::from_gray(140)), egui::StrokeKind::Inside);
}

/// A right-click menu's one item: copies `text`.
fn copy_item(ui: &mut egui::Ui, name: &str, text: impl FnOnce() -> Option<String>) {
    if ui.button(name).clicked() {
        if let Some(t) = text() {
            ui.ctx().copy_text(t);
        }
        ui.close();
    }
}

/// Rows of name and value; the reference that was clicked.
fn prop_rows(ui: &mut egui::Ui, props: &[Prop]) -> Option<Ref> {
    let mut go = None;
    let names = (ui.available_width() * 0.42).floor();
    for p in props {
        let row = ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(names, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_min_width(names);
                ui.add(egui::Label::new(RichText::new(&p.name).color(DIM)).truncate());
            });
            if let Some(c) = p.color {
                sample(ui, c);
            }
            match p.target {
                Some(t) => {
                    if ui.add(egui::Link::new(&p.value)).on_hover_text("Select it").clicked() {
                        go = Some(t);
                    }
                }
                None => {
                    ui.add(egui::Label::new(RichText::new(&p.value).color(ui.visuals().strong_text_color())).wrap());
                }
            }
        });
        if p.copy.is_some() {
            row.response.container_context_menu(|ui| copy_item(ui, "Copy value", || p.copy.clone()));
        }
    }
    go
}

/// The right panel's content: the selected instance.
pub fn properties(ui: &mut egui::Ui, o: &Objects, scene: &Scene, ex: &mut Explorer) {
    // An empty panel would shrink.
    ui.set_min_size(ui.available_size());
    let mut go = None;
    if let Some(d) = ex.details() {
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(&d.name).strong()).truncate());
        ui.label(&d.class);
        let path = ui.add(egui::Label::new(RichText::new(one_line(&d.path)).color(DIM)).wrap());
        path.container_context_menu(|ui| copy_item(ui, "Copy value", || Some(d.path.clone())));
        ui.separator();
        egui::ScrollArea::vertical().id_salt(("properties", &d.path)).auto_shrink(false).show(ui, |ui| {
            go = prop_rows(ui, &d.props);
            if !d.attributes.is_empty() {
                ui.separator();
                ui.label(RichText::new("Attributes").strong());
                go = go.or(prop_rows(ui, &d.attributes));
            }
            if !d.tags.is_empty() {
                ui.separator();
                ui.label(RichText::new("Tags").strong());
                for t in &d.tags {
                    let tag = ui.add(egui::Label::new(one_line(t)).wrap());
                    tag.container_context_menu(|ui| copy_item(ui, "Copy value", || Some(t.clone())));
                }
            }
        });
    }
    if let Some(n) = go.and_then(|r| o.of_ref(r)) {
        ex.go_to(o, scene, Some(n));
        ui.ctx().request_repaint();
    }
}

/// The list of what is drawn approximately, as a window in the window; a click selects.
pub fn approximations(ctx: &egui::Context, o: &Objects, scene: &Scene, ex: &mut Explorer, open: &mut bool) {
    let list: &[Approximation] = &scene.approximations;
    let mut clicked = None;
    let area = ctx.content_rect();
    let window = egui::Window::new("Approximations").open(open).collapsible(false).fade_in(false);
    window.default_size([460.0, 320.0]).default_pos(area.center_top() + vec2(-230.0, 110.0)).max_height(area.height() * 0.8).show(ctx, |ui| {
        let line = ui.text_style_height(&TextStyle::Body);
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, line * 2.0 + 8.0, list.len(), |ui, range| {
            for i in range {
                let a = &list[i];
                let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), line * 2.0 + 8.0), Sense::click());
                let v = ui.visuals();
                if r.hovered() {
                    ui.painter().rect_filled(rect, 2.0, v.widgets.hovered.weak_bg_fill);
                }
                let why = a.detail.as_deref().unwrap_or(a.why.as_str());
                let mut text = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(4.0, 3.0))));
                text.add(egui::Label::new(RichText::new(format!("{}  ({})", one_line(&a.path), a.class)).strong()).truncate().sense(Sense::empty()));
                text.add(egui::Label::new(RichText::new(why).color(DIM)).truncate().sense(Sense::empty()));
                if r.clicked() {
                    clicked = o.approximations.get(i).copied();
                }
            }
        });
    });
    if let Some(n) = clicked {
        ex.go_to(o, scene, Some(n));
        ctx.request_repaint();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::load::{Format, Kind};
    use crate::scene::{scene_with_refs, SceneOptions};
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    pub fn part(class: &str, name: &str, x: f32) -> InstanceBuilder {
        InstanceBuilder::new(class)
            .with_name(name)
            .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
            .with_property("CFrame", CFrame::new(Vector3::new(x, 0.0, 0.0), Matrix3::identity()))
    }

    pub fn opened(roots: Vec<InstanceBuilder>) -> (Objects, Scene) {
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_children(roots));
        let loaded = Loaded { dom, format: Format::Binary, kind: Kind::Model, warnings: vec![] };
        let (scene, refs) = scene_with_refs(&loaded, &SceneOptions::default());
        (Objects::new(loaded, &refs), scene)
    }

    /// Harbor > Crane (Hook, an unseen Hook, Hook), Dock.Base (Plank), Script.
    fn harbor() -> Vec<InstanceBuilder> {
        let crane = InstanceBuilder::new("Model").with_name("Crane").with_children([
            part("Part", "Hook", 0.0),
            part("Part", "Hook", 10.0).with_property("Transparency", 1.0f32),
            part("MeshPart", "Hook", 20.0),
        ]);
        let dock = InstanceBuilder::new("Model").with_name("Dock.Base").with_child(part("Part", "Plank", 100.0));
        vec![InstanceBuilder::new("Model").with_name("Harbor").with_children([crane, dock, InstanceBuilder::new("Script").with_name("Spin")])]
    }

    fn rows(ex: &mut Explorer, o: &Objects) -> Vec<String> {
        ex.list(o);
        ex.rows.iter().map(|n| o.instance(*n).unwrap().name.clone()).collect()
    }

    #[test]
    fn explorer_a_click_on_terrain_picks_it_and_boxes_all_of_it() {
        use crate::terrain::{encode, tests::grid};
        let blob = encode(&grid([[0, 0, 0], [3, 0, 0]], |[_, y, _]| if y < 4 { (2, 255, 0) } else { (0, 0, 0) }));
        let region = InstanceBuilder::new("TerrainRegion").with_name("Ground").with_property("SmoothGrid", rbx_dom_weak::types::Variant::BinaryString(blob.into()));
        let (o, scene) = opened(vec![part("Part", "First", 0.0), region, part("Part", "Last", 0.0)]);
        let ground = o.find("Ground").unwrap();
        let (hit, _) = crate::window::pick(&scene.draws, Vec3::new(450.0, 100.0, 60.0), -Vec3::Y).expect("the second chunk");
        assert_eq!(o.of_draw(hit), Some(ground));
        let c = o.corners(&scene, ground).unwrap();
        let wide = c.iter().map(|p| p.x).fold(f32::MIN, f32::max) - c.iter().map(|p| p.x).fold(f32::MAX, f32::min);
        assert_eq!(wide, 516.0, "and 2 studs past the voxels each way");
    }

    #[test]
    fn explorer_opens_closes_and_goes_to_a_row() {
        let (o, scene) = opened(harbor());
        assert_eq!(o.len(), 8);
        let mut ex = Explorer::new(&o);
        assert_eq!(rows(&mut ex, &o), ["Harbor", "Crane", "Dock.Base", "Spin"], "the only root is open");
        ex.toggle(0);
        assert_eq!(rows(&mut ex, &o), ["Harbor"]);
        // The second part drawn is the third Hook: its row, not the first of that name or path.
        let hook = o.of_draw(1).unwrap();
        ex.go_to(&o, &scene, Some(hook));
        assert_eq!(rows(&mut ex, &o), ["Harbor", "Crane", "Hook", "Hook", "Hook", "Dock.Base", "Spin"]);
        assert_eq!((ex.details().unwrap().class.as_str(), ex.scroll_to), ("MeshPart", Some(4)));
        assert_eq!(hook, 4);
        assert_eq!(o.approximations, [4]);
        ex.go_to(&o, &scene, None);
        assert!(ex.details().is_none() && ex.corners().is_none());
    }

    #[test]
    fn explorer_finds_by_path_and_boxes_what_is_drawn() {
        let (o, scene) = opened(harbor());
        assert_eq!(o.find("Harbor.Dock.Base.Plank"), Some(6), "a name with a dot in it");
        assert_eq!(o.find("Harbor.Cran"), None);
        assert_eq!(o.find("Harbor.Crane.Hook"), Some(2));
        let x = |node: u32| o.corners(&scene, node).and_then(Bounds::from_points).map(|b| (b.min[0], b.max[0]));
        assert_eq!(x(4), Some((18.0, 22.0)));
        assert_eq!(x(1), Some((-2.0, 22.0)), "a model: around its parts");
        assert_eq!(x(0), Some((-2.0, 102.0)));
        assert_eq!(x(3), None, "not drawn");
        assert_eq!(x(7), None);
    }

    #[test]
    fn explorer_search_shows_matches_and_what_holds_them() {
        let (o, scene) = opened(harbor());
        let mut ex = Explorer::new(&o);
        ex.query = " PLANK".into();
        assert_eq!(rows(&mut ex, &o), ["Harbor", "Dock.Base", "Plank"]);
        ex.query = "meshpart".into();
        assert_eq!(rows(&mut ex, &o), ["Harbor", "Crane", "Hook"], "by class too");
        // Going to one that doesn't match still shows its row.
        ex.go_to(&o, &scene, o.find("Harbor.Dock.Base.Plank"));
        assert_eq!(rows(&mut ex, &o), ["Harbor", "Crane", "Hook", "Dock.Base", "Plank"]);
        // A match is closed; opened, it shows all it holds.
        ex.query = "crane".into();
        assert_eq!(rows(&mut ex, &o), ["Harbor", "Crane"]);
        ex.toggle(1);
        assert_eq!(rows(&mut ex, &o), ["Harbor", "Crane", "Hook", "Hook", "Hook"]);
        ex.query = "nothing like it".into();
        assert_eq!(rows(&mut ex, &o), Vec::<String>::new());
        // The whole tree again, with the selection in it.
        ex.query.clear();
        assert_eq!(rows(&mut ex, &o), ["Harbor", "Crane", "Dock.Base", "Plank", "Spin"]);
        assert_eq!(ex.scroll_to, Some(6));
        assert!(holds("ÉCLAIR", "éclair") && !holds("abc", "abcd"));
    }

    #[test]
    fn explorer_reload_keeps_open_rows_and_the_selection() {
        let (old, scene) = opened(harbor());
        let mut ex = Explorer::new(&old);
        ex.go_to(&old, &scene, Some(4));
        // Read again with another root before it and the crane's parts as they were.
        let mut roots = harbor();
        roots.insert(0, InstanceBuilder::new("Folder").with_name("New"));
        let (new, scene) = opened(roots);
        let mut after = Explorer::reloaded(ex.keep(&old), &new, &scene);
        assert_eq!(rows(&mut after, &new), ["New", "Harbor", "Crane", "Hook", "Hook", "Hook", "Dock.Base", "Spin"]);
        assert_eq!(after.selected.as_ref().map(|s| s.node), Some(5), "the third Hook still");
        let (gone, scene) = opened(vec![InstanceBuilder::new("Folder").with_name("New")]);
        assert!(Explorer::reloaded(ex.keep(&old), &gone, &scene).details().is_none());
    }
}

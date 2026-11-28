//! The session tree: groups → workspaces → split panes → surfaces (tabs).
//! The daemon owns it; clients receive read-only copies.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub type Id = u64;

/// Log entries retained per workspace.
pub const MAX_LOGS: usize = 100;
/// Notifications retained in total.
pub const MAX_NOTIFICATIONS: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub next_id: Id,
    pub groups: Vec<Group>,
    pub workspaces: Vec<Workspace>,
    pub active_workspace: Option<Id>,
    pub notifications: Vec<Notification>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Group {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(flatten)]
    pub settings: GroupSettings,
}

/// What a group gives to the terminals opened in it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupSettings {
    /// Where new terminals start.
    pub cwd: Option<PathBuf>,
    /// Typed into new terminals that are not given a command of their own.
    pub command: Option<String>,
    /// `#rrggbb`
    pub color: Option<String>,
}

impl GroupSettings {
    /// Trims, expands `~`, turns blanks into `None` and rejects bad values.
    pub fn validated(self) -> Result<Self, String> {
        let cwd = match self.cwd {
            Some(path) if !path.as_os_str().is_empty() => {
                let path = crate::paths::expand_home(&path);
                if !path.is_absolute() {
                    return Err(format!("not an absolute path: {}", path.display()));
                }
                if !path.is_dir() {
                    return Err(format!("no such directory: {}", path.display()));
                }
                Some(path)
            }
            _ => None,
        };
        let command = self
            .command
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());
        let color = self.color.filter(|c| !c.is_empty());
        if let Some(color) = &color
            && !color
                .strip_prefix('#')
                .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(format!("not a #rrggbb colour: {color}"));
        }
        Ok(Self {
            cwd,
            command,
            color,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: Id,
    /// User-chosen name. When unset the UI derives one from the working directory.
    pub name: Option<String>,
    pub group: Option<Id>,
    pub root: Node,
    pub focused_pane: Id,
    #[serde(default)]
    pub status: BTreeMap<String, StatusEntry>,
    #[serde(default)]
    pub progress: Option<Progress>,
    #[serde(default)]
    pub logs: Vec<LogEntry>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub ports: Vec<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Pane(Pane),
    Split {
        id: Id,
        axis: Axis,
        /// Fraction of the space given to `first`.
        ratio: f32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// Children side by side.
    Horizontal,
    /// Children stacked.
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub fn axis(self) -> Axis {
        match self {
            Direction::Left | Direction::Right => Axis::Horizontal,
            Direction::Up | Direction::Down => Axis::Vertical,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pane {
    pub id: Id,
    pub surfaces: Vec<Surface>,
    pub active: usize,
}

impl Pane {
    pub fn active_surface(&self) -> Option<&Surface> {
        self.surfaces.get(self.active).or(self.surfaces.last())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Surface {
    pub id: Id,
    /// User-chosen name, which takes precedence over `title`.
    pub name: Option<String>,
    /// Title set by the program running in the terminal.
    #[serde(default)]
    pub title: String,
    pub cwd: PathBuf,
    /// Typed into the new shell when this terminal is restored after a restart.
    #[serde(default)]
    pub resume_command: Option<String>,
}

impl Surface {
    pub fn label(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        if !self.title.is_empty() {
            return self.title.clone();
        }
        short_dir(&self.cwd)
    }
}

/// The last component of a directory, or `~` for the home directory.
pub fn short_dir(path: &std::path::Path) -> String {
    if path == crate::paths::home() {
        return "~".into();
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusEntry {
    pub value: String,
    /// `#rrggbb`
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Progress {
    /// 0.0 ..= 1.0
    pub value: f32,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub level: String,
    pub message: String,
    /// Seconds since the Unix epoch.
    pub time: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    pub id: Id,
    pub workspace: Id,
    pub surface: Id,
    pub title: String,
    pub subtitle: Option<String>,
    pub body: String,
    pub unread: bool,
    pub time: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Node {
    pub fn panes(&self) -> Vec<&Pane> {
        let mut out = Vec::new();
        self.visit(&mut |p| out.push(p));
        out
    }

    fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Pane)) {
        match self {
            Node::Pane(pane) => f(pane),
            Node::Split { first, second, .. } => {
                first.visit(f);
                second.visit(f);
            }
        }
    }

    pub fn pane(&self, id: Id) -> Option<&Pane> {
        self.panes().into_iter().find(|p| p.id == id)
    }

    pub fn pane_mut(&mut self, id: Id) -> Option<&mut Pane> {
        match self {
            Node::Pane(pane) => (pane.id == id).then_some(pane),
            Node::Split { first, second, .. } => match first.pane_mut(id) {
                Some(pane) => Some(pane),
                None => second.pane_mut(id),
            },
        }
    }

    /// This node and `new` sharing its space, with `new` on the `direction` side.
    pub fn beside(self, direction: Direction, split_id: Id, new: Node) -> Node {
        let (old, new) = (Box::new(self), Box::new(new));
        let (first, second) = match direction {
            Direction::Left | Direction::Up => (new, old),
            Direction::Right | Direction::Down => (old, new),
        };
        Node::Split {
            id: split_id,
            axis: direction.axis(),
            ratio: 0.5,
            first,
            second,
        }
    }

    /// Replaces pane `target` with a split holding it and `new`.
    /// Returns false if `target` is not in this tree.
    pub fn split(&mut self, target: Id, direction: Direction, split_id: Id, new: Node) -> bool {
        match self {
            Node::Pane(pane) if pane.id == target => {
                let old = Node::Pane(pane.clone());
                *self = old.beside(direction, split_id, new);
                true
            }
            Node::Pane(_) => false,
            Node::Split { first, second, .. } => {
                if first.pane(target).is_some() {
                    first.split(target, direction, split_id, new)
                } else {
                    second.split(target, direction, split_id, new)
                }
            }
        }
    }

    /// Removes a pane, collapsing its parent split into the sibling.
    /// Returns `None` when nothing is left.
    pub fn without_pane(self, target: Id) -> Option<Node> {
        match self {
            Node::Pane(pane) => (pane.id != target).then_some(Node::Pane(pane)),
            Node::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => match (first.without_pane(target), second.without_pane(target)) {
                (Some(first), Some(second)) => Some(Node::Split {
                    id,
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            },
        }
    }

    pub fn set_ratio(&mut self, split: Id, value: f32) -> bool {
        match self {
            Node::Pane(_) => false,
            Node::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if *id == split {
                    *ratio = value.clamp(0.1, 0.9);
                    true
                } else {
                    first.set_ratio(split, value) || second.set_ratio(split, value)
                }
            }
        }
    }

    /// Pane rectangles within the unit square.
    pub fn layout(&self) -> Vec<(Id, Rect)> {
        let mut out = Vec::new();
        self.layout_into(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            &mut out,
        );
        out
    }

    fn layout_into(&self, r: Rect, out: &mut Vec<(Id, Rect)>) {
        match self {
            Node::Pane(pane) => out.push((pane.id, r)),
            Node::Split {
                axis,
                ratio,
                first,
                second,
                ..
            } => {
                let (a, b) = match axis {
                    Axis::Horizontal => {
                        let w = r.w * ratio;
                        (
                            Rect { w, ..r },
                            Rect {
                                x: r.x + w,
                                w: r.w - w,
                                ..r
                            },
                        )
                    }
                    Axis::Vertical => {
                        let h = r.h * ratio;
                        (
                            Rect { h, ..r },
                            Rect {
                                y: r.y + h,
                                h: r.h - h,
                                ..r
                            },
                        )
                    }
                };
                first.layout_into(a, out);
                second.layout_into(b, out);
            }
        }
    }

    /// The pane adjacent to `from` in `direction`, preferring the one with the
    /// largest shared edge.
    pub fn neighbor(&self, from: Id, direction: Direction) -> Option<Id> {
        const EPS: f32 = 1e-4;
        let layout = self.layout();
        let (_, a) = *layout.iter().find(|(id, _)| *id == from)?;
        layout
            .iter()
            // `max_by` keeps the last of equals; reversed, that is the top-left.
            .rev()
            .filter(|(id, _)| *id != from)
            .filter_map(|(id, b)| {
                let touching = match direction {
                    Direction::Left => (b.x + b.w - a.x).abs() < EPS,
                    Direction::Right => (a.x + a.w - b.x).abs() < EPS,
                    Direction::Up => (b.y + b.h - a.y).abs() < EPS,
                    Direction::Down => (a.y + a.h - b.y).abs() < EPS,
                };
                let overlap = match direction.axis() {
                    Axis::Horizontal => (a.y + a.h).min(b.y + b.h) - a.y.max(b.y),
                    Axis::Vertical => (a.x + a.w).min(b.x + b.w) - a.x.max(b.x),
                };
                (touching && overlap > EPS).then_some((*id, overlap))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }
}

/// Something being moved to another place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveSource {
    /// One terminal.
    Surface(Id),
    /// A workspace with its whole layout.
    Workspace(Id),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum MoveTarget {
    /// Join a pane as tabs.
    Tab { pane: Id },
    /// Split a pane.
    Split { pane: Id, direction: Direction },
    /// Take one side of a whole workspace, spanning all of its panes.
    Edge { workspace: Id, direction: Direction },
    /// Become a workspace of its own.
    NewWorkspace { group: Option<Id> },
}

/// Where a surface lives in the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    pub workspace: Id,
    pub pane: Id,
}

impl State {
    pub fn alloc_id(&mut self) -> Id {
        self.next_id += 1;
        self.next_id
    }

    pub fn workspace(&self, id: Id) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id == id)
    }

    pub fn workspace_mut(&mut self, id: Id) -> Option<&mut Workspace> {
        self.workspaces.iter_mut().find(|w| w.id == id)
    }

    pub fn group(&self, id: Id) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    pub fn active(&self) -> Option<&Workspace> {
        self.active_workspace
            .and_then(|id| self.workspace(id))
            .or(self.workspaces.first())
    }

    /// The surface the user is looking at.
    pub fn focused_surface(&self) -> Option<Id> {
        let ws = self.active()?;
        Some(ws.root.pane(ws.focused_pane)?.active_surface()?.id)
    }

    pub fn surfaces(&self) -> impl Iterator<Item = &Surface> {
        self.workspaces
            .iter()
            .flat_map(|w| w.root.panes())
            .flat_map(|p| p.surfaces.iter())
    }

    pub fn surface(&self, id: Id) -> Option<&Surface> {
        self.surfaces().find(|s| s.id == id)
    }

    pub fn surface_mut(&mut self, id: Id) -> Option<&mut Surface> {
        let at = self.locate(id)?;
        self.workspace_mut(at.workspace)?
            .root
            .pane_mut(at.pane)?
            .surfaces
            .iter_mut()
            .find(|s| s.id == id)
    }

    pub fn locate(&self, surface: Id) -> Option<Location> {
        self.workspaces.iter().find_map(|w| {
            w.root
                .panes()
                .into_iter()
                .find(|p| p.surfaces.iter().any(|s| s.id == surface))
                .map(|p| Location {
                    workspace: w.id,
                    pane: p.id,
                })
        })
    }

    /// Workspaces in sidebar order: each group's members, then ungrouped ones.
    pub fn sidebar_order(&self) -> Vec<Id> {
        let grouped = self.groups.iter().flat_map(|g| {
            self.workspaces
                .iter()
                .filter(move |w| w.group == Some(g.id))
        });
        let loose = self
            .workspaces
            .iter()
            .filter(|w| w.group.is_none_or(|g| self.group(g).is_none()));
        grouped.chain(loose).map(|w| w.id).collect()
    }

    pub fn workspace_label(&self, ws: &Workspace) -> String {
        if let Some(name) = &ws.name {
            return name.clone();
        }
        ws.root
            .pane(ws.focused_pane)
            .and_then(Pane::active_surface)
            .map(|s| short_dir(&s.cwd))
            .unwrap_or_else(|| format!("workspace {}", ws.id))
    }

    /// Makes `surface` the active tab of the focused pane of the active workspace
    /// and marks its notifications read.
    pub fn focus_surface(&mut self, surface: Id) -> bool {
        let Some(at) = self.locate(surface) else {
            return false;
        };
        let Some(ws) = self.workspace_mut(at.workspace) else {
            return false;
        };
        ws.focused_pane = at.pane;
        if let Some(pane) = ws.root.pane_mut(at.pane)
            && let Some(index) = pane.surfaces.iter().position(|s| s.id == surface)
        {
            pane.active = index;
        }
        self.active_workspace = Some(at.workspace);
        self.mark_read(surface);
        true
    }

    pub fn mark_read(&mut self, surface: Id) {
        for n in &mut self.notifications {
            if n.surface == surface {
                n.unread = false;
            }
        }
    }

    /// Removes a surface, along with any pane and workspace that become empty.
    pub fn remove_surface(&mut self, surface: Id) -> bool {
        let Some(at) = self.locate(surface) else {
            return false;
        };
        self.notifications.retain(|n| n.surface != surface);
        let Some(ws) = self.workspace_mut(at.workspace) else {
            return false;
        };
        let Some(pane) = ws.root.pane_mut(at.pane) else {
            return false;
        };
        let Some(index) = pane.surfaces.iter().position(|s| s.id == surface) else {
            return false;
        };
        pane.surfaces.remove(index);
        if pane.active > index || pane.active >= pane.surfaces.len() {
            pane.active = pane.active.saturating_sub(1);
        }
        if !pane.surfaces.is_empty() {
            return true;
        }
        // Pick the focus target before the layout changes.
        let next_focus = [
            Direction::Left,
            Direction::Up,
            Direction::Right,
            Direction::Down,
        ]
        .into_iter()
        .find_map(|d| ws.root.neighbor(at.pane, d));
        match ws.root.clone().without_pane(at.pane) {
            Some(root) => {
                ws.root = root;
                if ws.focused_pane == at.pane {
                    ws.focused_pane = next_focus.unwrap_or_else(|| ws.root.panes()[0].id);
                }
            }
            None => self.remove_workspace(at.workspace),
        }
        true
    }

    fn locate_pane(&self, pane: Id) -> Option<Id> {
        self.workspaces
            .iter()
            .find(|w| w.root.pane(pane).is_some())
            .map(|w| w.id)
    }

    /// Rearranges terminals without disturbing what runs in them. Nothing
    /// changes if the move is impossible or would have no effect.
    pub fn move_item(&mut self, source: MoveSource, target: MoveTarget) -> Result<(), String> {
        let nothing = || Err("that would change nothing".to_string());
        // The workspace receiving the terminals, if it exists already.
        let destination = match target {
            MoveTarget::Tab { pane } | MoveTarget::Split { pane, .. } => Some(
                self.locate_pane(pane)
                    .ok_or_else(|| format!("no pane with id {pane}"))?,
            ),
            MoveTarget::Edge { workspace, .. } => Some(
                self.workspace(workspace)
                    .ok_or_else(|| format!("no workspace with id {workspace}"))?
                    .id,
            ),
            MoveTarget::NewWorkspace { group } => {
                if let Some(group) = group
                    && self.group(group).is_none()
                {
                    return Err(format!("no group with id {group}"));
                }
                None
            }
        };
        let moved = match source {
            MoveSource::Workspace(id) => {
                let ws = self
                    .workspace(id)
                    .ok_or_else(|| format!("no workspace with id {id}"))?;
                if destination == Some(id) {
                    return nothing();
                }
                if let MoveTarget::NewWorkspace { group } = target {
                    if ws.group == group {
                        return nothing();
                    }
                    if let Some(ws) = self.workspace_mut(id) {
                        ws.group = group;
                    }
                    return Ok(());
                }
                let mut root = ws.root.clone();
                // A lone terminal keeps the name its workspace was known by.
                if let (Some(name), Node::Pane(pane)) = (&ws.name, &mut root)
                    && let [surface] = pane.surfaces.as_mut_slice()
                {
                    surface.name.get_or_insert_with(|| name.clone());
                }
                let notifications = std::mem::take(&mut self.notifications);
                self.remove_workspace(id);
                self.notifications = notifications;
                root
            }
            MoveSource::Surface(id) => {
                let at = self
                    .locate(id)
                    .ok_or_else(|| format!("no terminal with id {id}"))?;
                let home = self.workspace(at.workspace).ok_or("no such workspace")?;
                let alone_in_pane = home
                    .root
                    .pane(at.pane)
                    .is_some_and(|p| p.surfaces.len() == 1);
                let alone = alone_in_pane && matches!(home.root, Node::Pane(_));
                match target {
                    MoveTarget::Tab { pane } if pane == at.pane => return nothing(),
                    MoveTarget::Split { pane, .. } if pane == at.pane && alone_in_pane => {
                        return nothing();
                    }
                    MoveTarget::Edge { workspace, .. } if workspace == at.workspace && alone => {
                        return nothing();
                    }
                    MoveTarget::NewWorkspace { group } if alone && home.group == group => {
                        return nothing();
                    }
                    _ => {}
                }
                // Moving a whole workspace's only terminal elsewhere.
                if alone && destination != Some(at.workspace) {
                    return self
                        .move_item(MoveSource::Workspace(at.workspace), target)
                        .map(|()| self.focus_moved(id));
                }
                let surface = self.surface(id).ok_or("no such terminal")?.clone();
                let notifications = std::mem::take(&mut self.notifications);
                self.remove_surface(id);
                self.notifications = notifications;
                Node::Pane(Pane {
                    id: self.alloc_id(),
                    surfaces: vec![surface],
                    active: 0,
                })
            }
        };
        let panes = moved.panes();
        let focus = panes[0].active_surface().ok_or("nothing to move")?.id;
        let surfaces: Vec<Surface> = panes.iter().flat_map(|p| p.surfaces.clone()).collect();
        match target {
            MoveTarget::Tab { pane } => {
                let ws = destination.and_then(|id| self.workspace_mut(id));
                let target = ws
                    .and_then(|w| w.root.pane_mut(pane))
                    .ok_or("the destination vanished")?;
                target.surfaces.extend(surfaces.clone());
            }
            MoveTarget::Split { pane, direction } => {
                let split = self.alloc_id();
                let ws = destination
                    .and_then(|id| self.workspace_mut(id))
                    .ok_or("the destination vanished")?;
                if !ws.root.split(pane, direction, split, moved) {
                    return Err("the destination vanished".into());
                }
            }
            MoveTarget::Edge { direction, .. } => {
                let split = self.alloc_id();
                let ws = destination
                    .and_then(|id| self.workspace_mut(id))
                    .ok_or("the destination vanished")?;
                ws.root = ws.root.clone().beside(direction, split, moved);
            }
            MoveTarget::NewWorkspace { group } => {
                let id = self.alloc_id();
                let focused_pane = moved.panes()[0].id;
                self.workspaces.push(Workspace {
                    id,
                    name: surfaces[0].name.clone(),
                    group,
                    root: moved,
                    focused_pane,
                    status: Default::default(),
                    progress: None,
                    logs: Vec::new(),
                    branch: None,
                    ports: Vec::new(),
                });
            }
        }
        for surface in &surfaces {
            if let Some(at) = self.locate(surface.id) {
                for n in &mut self.notifications {
                    if n.surface == surface.id {
                        n.workspace = at.workspace;
                    }
                }
            }
        }
        self.focus_moved(focus);
        Ok(())
    }

    fn focus_moved(&mut self, surface: Id) {
        self.focus_surface(surface);
    }

    pub fn remove_workspace(&mut self, id: Id) {
        let order = self.sidebar_order();
        let position = order.iter().position(|&w| w == id);
        self.workspaces.retain(|w| w.id != id);
        self.notifications.retain(|n| n.workspace != id);
        if self.active_workspace == Some(id) {
            let rest = self.sidebar_order();
            self.active_workspace = position
                .and_then(|p| rest.get(p.saturating_sub(1)).or(rest.first()))
                .copied();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: Id, surface: Id) -> Pane {
        Pane {
            id,
            surfaces: vec![Surface {
                id: surface,
                name: None,
                title: String::new(),
                cwd: "/".into(),
                resume_command: None,
            }],
            active: 0,
        }
    }

    fn state() -> State {
        let mut root = Node::Pane(pane(2, 3));
        assert!(root.split(2, Direction::Right, 4, Node::Pane(pane(5, 6))));
        assert!(root.split(5, Direction::Down, 7, Node::Pane(pane(8, 9))));
        State {
            next_id: 9,
            workspaces: vec![Workspace {
                id: 1,
                name: None,
                group: None,
                root,
                focused_pane: 8,
                status: Default::default(),
                progress: None,
                logs: vec![],
                branch: None,
                ports: vec![],
            }],
            active_workspace: Some(1),
            ..Default::default()
        }
    }

    #[test]
    fn neighbors_follow_geometry() {
        let state = state();
        let root = &state.workspaces[0].root;
        assert_eq!(root.neighbor(2, Direction::Right), Some(5));
        assert_eq!(root.neighbor(8, Direction::Up), Some(5));
        assert_eq!(root.neighbor(8, Direction::Left), Some(2));
        assert_eq!(root.neighbor(2, Direction::Left), None);
    }

    #[test]
    fn removing_last_surface_collapses_the_split() {
        let mut state = state();
        assert!(state.remove_surface(9));
        let ws = &state.workspaces[0];
        assert_eq!(ws.root.panes().len(), 2);
        assert_eq!(ws.focused_pane, 2);
        assert!(state.remove_surface(3));
        assert!(state.remove_surface(6));
        assert!(state.workspaces.is_empty());
        assert_eq!(state.active_workspace, None);
    }

    #[test]
    fn survives_a_json_round_trip() {
        let json = serde_json::to_string(&state()).unwrap();
        let back: State = serde_json::from_str(&json).unwrap();
        assert_eq!(back.surfaces().count(), 3);
        assert_eq!(back.focused_surface(), Some(9));
    }

    #[test]
    fn grouped_workspaces_come_first_in_the_sidebar() {
        let mut state = state();
        let mut second = state.workspaces[0].clone();
        second.id = 20;
        second.group = Some(30);
        state.workspaces.push(second);
        state.groups.push(Group {
            id: 30,
            name: "g".into(),
            collapsed: false,
            settings: Default::default(),
        });
        assert_eq!(state.sidebar_order(), vec![20, 1]);
    }

    /// Three single-terminal workspaces: terminals 11, 21 and 31.
    fn three() -> State {
        let mut state = State {
            next_id: 100,
            ..Default::default()
        };
        for n in [10, 20, 30] {
            state.workspaces.push(Workspace {
                id: n,
                name: Some(format!("w{n}")),
                group: None,
                root: Node::Pane(pane(n + 2, n + 1)),
                focused_pane: n + 2,
                status: Default::default(),
                progress: None,
                logs: vec![],
                branch: None,
                ports: vec![],
            });
        }
        state.active_workspace = Some(10);
        state
    }

    fn rect(state: &State, surface: Id) -> Rect {
        let at = state.locate(surface).unwrap();
        let layout = state.workspace(at.workspace).unwrap().root.layout();
        layout.into_iter().find(|(p, _)| *p == at.pane).unwrap().1
    }

    #[test]
    fn a_terminal_can_span_below_two_others_or_sit_under_one() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        let mut state = three();
        let side = MoveTarget::Split {
            pane: 12,
            direction: Direction::Right,
        };
        state.move_item(MoveSource::Workspace(20), side).unwrap();
        let mut under_one = state.clone();

        let below_all = MoveTarget::Edge {
            workspace: 10,
            direction: Direction::Down,
        };
        state
            .move_item(MoveSource::Workspace(30), below_all)
            .unwrap();
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(rect(&state, 31), r(0.0, 0.5, 1.0, 0.5));
        assert_eq!(rect(&state, 21), r(0.5, 0.0, 0.5, 0.5));
        assert_eq!(state.focused_surface(), Some(31));
        assert_eq!(state.surface(31).unwrap().name.as_deref(), Some("w30"));

        let below_first = MoveTarget::Split {
            pane: 12,
            direction: Direction::Down,
        };
        under_one
            .move_item(MoveSource::Workspace(30), below_first)
            .unwrap();
        assert_eq!(rect(&under_one, 31), r(0.0, 0.5, 0.5, 0.5));
        assert_eq!(rect(&under_one, 21), r(0.5, 0.0, 0.5, 1.0));
    }

    #[test]
    fn splits_collapse_into_tabs_and_break_out_again() {
        let mut state = three();
        let beside = MoveTarget::Split {
            pane: 12,
            direction: Direction::Right,
        };
        state.move_item(MoveSource::Workspace(20), beside).unwrap();
        state.notifications.push(Notification {
            id: 1,
            workspace: 10,
            surface: 21,
            title: String::new(),
            subtitle: None,
            body: String::new(),
            unread: true,
            time: 0,
        });
        state
            .move_item(MoveSource::Surface(21), MoveTarget::Tab { pane: 12 })
            .unwrap();
        let root = &state.workspace(10).unwrap().root;
        assert!(matches!(root, Node::Pane(p) if p.surfaces.len() == 2 && p.active == 1));

        let out = MoveTarget::NewWorkspace { group: None };
        state.move_item(MoveSource::Surface(21), out).unwrap();
        let at = state.locate(21).unwrap();
        assert_ne!(at.workspace, 10);
        assert_eq!(state.notifications[0].workspace, at.workspace);
        assert_eq!(state.surfaces().count(), 3);
    }

    #[test]
    fn pointless_and_impossible_moves_change_nothing() {
        let mut state = three();
        let before = serde_json::to_string(&state).unwrap();
        let down = Direction::Down;
        for (source, target) in [
            (MoveSource::Surface(11), MoveTarget::Tab { pane: 12 }),
            (
                MoveSource::Surface(11),
                MoveTarget::Split {
                    pane: 12,
                    direction: down,
                },
            ),
            (
                MoveSource::Workspace(10),
                MoveTarget::Edge {
                    workspace: 10,
                    direction: down,
                },
            ),
            (
                MoveSource::Surface(11),
                MoveTarget::NewWorkspace { group: None },
            ),
            (MoveSource::Surface(11), MoveTarget::Tab { pane: 999 }),
            (MoveSource::Surface(999), MoveTarget::Tab { pane: 12 }),
        ] {
            assert!(state.move_item(source, target).is_err(), "{target:?}");
        }
        assert_eq!(serde_json::to_string(&state).unwrap(), before);
    }

    #[test]
    fn group_settings_are_checked_and_tidied() {
        let settings = |cwd: &str, command: &str, color: &str| GroupSettings {
            cwd: Some(cwd.into()),
            command: Some(command.into()),
            color: Some(color.into()),
        };
        assert_eq!(settings("", "  ", "").validated(), Ok(Default::default()));
        let home = settings("~", " ls ", "#a0B1c2").validated().unwrap();
        assert_eq!(home.cwd, Some(crate::paths::home()));
        assert_eq!(home.command.as_deref(), Some("ls"));
        assert!(settings("relative", "", "").validated().is_err());
        assert!(settings("/no/such/place", "", "").validated().is_err());
        assert!(settings("", "", "red").validated().is_err());
    }

    #[test]
    fn groups_saved_without_settings_still_load() {
        let group: Group = serde_json::from_str(r#"{"id":1,"name":"old"}"#).unwrap();
        assert_eq!(group.settings, GroupSettings::default());
    }
}

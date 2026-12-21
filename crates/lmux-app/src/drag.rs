//! Dragging terminals and workspaces to rearrange them, with a preview of
//! where they will land.

use std::collections::HashMap;

use gpui::{
    AnyElement, Bounds, Context, Pixels, Point, SharedString, Window, canvas, div, point,
    prelude::*, px, size,
};
use lmux_core::model::{Direction, Id, MoveSource, MoveTarget};
use lmux_core::protocol::Command;

use crate::app::LmuxApp;
use crate::theme::{Theme, ThemeAccess, color};

/// How close to the outer border a drop spans every pane.
const EDGE: f32 = 22.0;
/// The height of a pane's tab bar, which accepts tabs.
const TAB_BAR: f32 = 32.0;

/// A sidebar entry being dragged.
#[derive(Clone)]
pub struct DraggedWorkspace {
    pub id: Id,
    pub label: SharedString,
}

/// A tab being dragged.
#[derive(Clone)]
pub struct DraggedTab {
    pub surface: Id,
    pub label: SharedString,
}

/// What follows the pointer.
fn chip(colors: Theme, label: SharedString) -> impl IntoElement {
    div()
        .px_2()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(color(colors.accent))
        .bg(color(colors.selected))
        .text_color(color(colors.text))
        .text_size(px(13.))
        .child(label)
}

impl Render for DraggedWorkspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        chip(cx.theme(), self.label.clone())
    }
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        chip(cx.theme(), self.label.clone())
    }
}

#[derive(Default)]
pub struct Zones {
    /// The whole terminal area.
    pub area: Bounds<Pixels>,
    pub panes: HashMap<Id, Bounds<Pixels>>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Drop {
    pub source: MoveSource,
    pub target: MoveTarget,
    /// The space that would be taken.
    pub preview: Bounds<Pixels>,
}

/// The part of `bounds` on the `direction` side.
fn half(bounds: Bounds<Pixels>, direction: Direction) -> Bounds<Pixels> {
    let Bounds { origin, size: full } = bounds;
    let narrow = size(full.width * 0.5, full.height);
    let short = size(full.width, full.height * 0.5);
    match direction {
        Direction::Left => Bounds::new(origin, narrow),
        Direction::Right => Bounds::new(origin + point(narrow.width, px(0.)), narrow),
        Direction::Up => Bounds::new(origin, short),
        Direction::Down => Bounds::new(origin + point(px(0.), short.height), short),
    }
}

/// The drop that `position` points at, among the panes of `workspace`.
fn zone_at(
    position: Point<Pixels>,
    workspace: Id,
    area: Bounds<Pixels>,
    panes: &[(Id, Bounds<Pixels>)],
) -> Option<(MoveTarget, Bounds<Pixels>)> {
    if !area.contains(&position) {
        return None;
    }
    let distances = |b: Bounds<Pixels>| {
        [
            (Direction::Left, position.x - b.origin.x),
            (Direction::Right, b.origin.x + b.size.width - position.x),
            (Direction::Up, position.y - b.origin.y),
            (Direction::Down, b.origin.y + b.size.height - position.y),
        ]
    };
    // The outer border comes first, but only means something with several panes.
    if panes.len() > 1 {
        let (direction, distance) = distances(area)
            .into_iter()
            .min_by(|a, b| f32::from(a.1).total_cmp(&f32::from(b.1)))?;
        if distance < px(EDGE) {
            let target = MoveTarget::Edge {
                workspace,
                direction,
            };
            return Some((target, half(area, direction)));
        }
    }
    let &(pane, bounds) = panes.iter().find(|(_, b)| b.contains(&position))?;
    let x = f32::from(position.x - bounds.origin.x) / f32::from(bounds.size.width);
    let y = f32::from(position.y - bounds.origin.y) / f32::from(bounds.size.height);
    let middle = (0.3..=0.7).contains(&x) && (0.3..=0.7).contains(&y);
    if middle || position.y - bounds.origin.y < px(TAB_BAR) {
        return Some((MoveTarget::Tab { pane }, bounds));
    }
    let direction = [
        (Direction::Left, x),
        (Direction::Right, 1.0 - x),
        (Direction::Up, y),
        (Direction::Down, 1.0 - y),
    ]
    .into_iter()
    .min_by(|a, b| a.1.total_cmp(&b.1))?
    .0;
    Some((
        MoveTarget::Split { pane, direction },
        half(bounds, direction),
    ))
}

fn describe(target: MoveTarget) -> &'static str {
    match target {
        MoveTarget::Tab { .. } => "Add as tab",
        MoveTarget::Split { direction, .. } => match direction {
            Direction::Left => "Left of this pane",
            Direction::Right => "Right of this pane",
            Direction::Up => "Above this pane",
            Direction::Down => "Below this pane",
        },
        MoveTarget::Edge { direction, .. } => match direction {
            Direction::Left => "Left of everything",
            Direction::Right => "Right of everything",
            Direction::Up => "Above everything",
            Direction::Down => "Below everything",
        },
        MoveTarget::NewWorkspace { .. } => "New entry",
    }
}

impl LmuxApp {
    /// Tracks a drag, offering only drops that would do something.
    pub fn drag_over_panes(
        &mut self,
        source: MoveSource,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let found = self.state.active().and_then(|ws| {
            let zones = self.zones.borrow();
            // Bounds of panes no longer shown linger in the map.
            let panes: Vec<_> = ws
                .root
                .panes()
                .iter()
                .filter_map(|p| Some((p.id, *zones.panes.get(&p.id)?)))
                .collect();
            zone_at(position, ws.id, zones.area, &panes)
        });
        let drop = found
            .filter(|&(target, _)| self.state.clone().move_item(source, target).is_ok())
            .map(|(target, preview)| Drop {
                source,
                target,
                preview,
            });
        if self.drop != drop {
            self.drop = drop;
            cx.notify();
        }
    }

    pub fn apply_move(
        &mut self,
        source: MoveSource,
        target: MoveTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The daemon assigns ids, so wait for its state rather than guessing.
        if self.state.clone().move_item(source, target).is_ok() {
            self.send(Command::Move { source, target });
        }
        self.drop = None;
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn finish_drop(&mut self, source: MoveSource, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(drop) = self.drop.take().filter(|d| d.source == source) {
            self.apply_move(source, drop.target, window, cx);
        }
    }

    /// Wraps the terminal area so things can be dropped on it.
    pub fn drop_area(&mut self, body: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let zones = self.zones.clone();
        let preview = self.drop.filter(|_| cx.has_active_drag()).map(|drop| {
            let origin = drop.preview.origin - self.zones.borrow().area.origin;
            div()
                .absolute()
                .left(origin.x)
                .top(origin.y)
                .w(drop.preview.size.width)
                .h(drop.preview.size.height)
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_2()
                .border_color(color(colors.accent))
                .bg(color(colors.accent).opacity(0.22))
                .child(chip(colors, describe(drop.target).into()))
        });
        div()
            .id("terminal-area")
            .relative()
            .flex_1()
            .min_h_0()
            .on_drop(cx.listener(|this, dragged: &DraggedTab, window, cx| {
                this.finish_drop(MoveSource::Surface(dragged.surface), window, cx)
            }))
            .on_drop(cx.listener(|this, dragged: &DraggedWorkspace, window, cx| {
                this.finish_drop(MoveSource::Workspace(dragged.id), window, cx)
            }))
            .child(
                canvas(
                    move |area, _, _| zones.borrow_mut().area = area,
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(body)
            .children(preview)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn zones_cover_tabs_pane_sides_and_outer_edges() {
        let area = bounds(0., 0., 800., 600.);
        let panes = [
            (1, bounds(0., 0., 400., 600.)),
            (2, bounds(400., 0., 400., 600.)),
        ];
        let at = |x: f32, y: f32| zone_at(point(px(x), px(y)), 9, area, &panes).map(|z| z.0);
        let split = |pane, direction| Some(MoveTarget::Split { pane, direction });
        assert_eq!(at(200., 300.), Some(MoveTarget::Tab { pane: 1 }));
        assert_eq!(
            at(600., 10.),
            Some(MoveTarget::Edge {
                workspace: 9,
                direction: Direction::Up
            })
        );
        assert_eq!(at(600., 28.), Some(MoveTarget::Tab { pane: 2 }));
        assert_eq!(at(200., 520.), split(1, Direction::Down));
        assert_eq!(at(420., 300.), split(2, Direction::Left));
        assert_eq!(
            at(200., 590.),
            Some(MoveTarget::Edge {
                workspace: 9,
                direction: Direction::Down
            })
        );
        assert_eq!(at(900., 300.), None);
        // With one pane the border belongs to the pane.
        let one = [(1, area)];
        let zone = zone_at(point(px(400.), px(595.)), 9, area, &one).unwrap();
        assert_eq!(Some(zone.0), split(1, Direction::Down));
        assert_eq!(zone.1, bounds(0., 300., 800., 300.));
    }
}

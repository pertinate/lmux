//! The active workspace: split panes, their tab bars and terminals.

use gpui::{
    AnyElement, Context, MouseButton, MouseDownEvent, MouseMoveEvent, SharedString, Window, canvas,
    div, prelude::*, px, relative,
};
use lmux_core::model::{Axis, Direction, Id, Node, Pane};
use lmux_core::protocol::{Command, Spawn};

use crate::app::{LmuxApp, SplitDrag};
use crate::drag::DraggedTab;
use crate::theme::{ThemeAccess, color};

const DIVIDER: f32 = 5.0;

/// A small clickable label used in tab bars and headers.
pub fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    cx: &impl ThemeAccess,
) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme();
    div()
        .id(id)
        .px_1p5()
        .rounded_sm()
        .cursor_pointer()
        .text_color(color(colors.muted))
        .hover(|s| s.bg(color(colors.selected)).text_color(color(colors.text)))
        .child(label)
}

impl LmuxApp {
    pub fn render_main(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let body = match self.state.active() {
            Some(ws) => {
                let focused = ws.focused_pane;
                let single = matches!(ws.root, Node::Pane(_));
                self.render_node(&ws.root.clone(), focused, single, cx)
            }
            None => self.render_empty(cx),
        };
        let banner = (!self.connected()).then(|| {
            div()
                .flex()
                .gap_3()
                .items_center()
                .justify_center()
                .p_2()
                .bg(color(colors.panel))
                .child("Disconnected from the lmux daemon.")
                .child(
                    button("reconnect", "Reconnect", cx)
                        .text_color(color(colors.accent))
                        .on_click(cx.listener(|this, _, window, cx| this.reconnect(window, cx))),
                )
        });
        let outdated = (self.outdated && self.connected()).then(|| {
            div()
                .flex()
                .gap_3()
                .items_center()
                .justify_center()
                .p_2()
                .bg(color(colors.panel))
                .text_color(color(colors.warning))
                .child("The lmux daemon is from an older build; some features will fail.")
                .child(
                    button("restart-daemon", "Restart it\u{2026}", cx)
                        .text_color(color(colors.accent))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.confirm_restart(window, cx)),
                        ),
                )
        });
        let error = self.error.clone().map(|message| {
            div()
                .id("error")
                .flex()
                .justify_between()
                .gap_3()
                .px_3()
                .py_1()
                .bg(color(colors.panel))
                .text_color(color(colors.danger))
                .child(SharedString::from(message))
                .child(
                    button("dismiss-error", "\u{00d7}", cx).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.error = None;
                            cx.notify();
                        },
                    )),
                )
        });
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .children(banner)
            .children(outdated)
            .children(self.render_update_banner(cx))
            .children(error)
            .child(self.drop_area(body, cx))
            .into_any_element()
    }

    fn render_empty(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .items_center()
            .justify_center()
            .text_color(color(colors.muted))
            .child("No workspaces open")
            .child(
                button("empty-new", "New workspace  (Ctrl+Shift+N)", cx)
                    .text_color(color(colors.accent))
                    .on_click(cx.listener(|this, _, _, _| this.new_workspace(None))),
            )
            .into_any_element()
    }

    fn render_node(
        &mut self,
        node: &Node,
        focused: Id,
        single: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme();
        match node {
            Node::Pane(pane) => self.render_pane(pane, pane.id == focused, single, cx),
            Node::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                let split = *id;
                let horizontal = *axis == Axis::Horizontal;
                let first = self.render_node(first, focused, single, cx);
                let second = self.render_node(second, focused, single, cx);
                let bounds = self.split_bounds.clone();
                let first_box = div().flex_none().overflow_hidden().child(first);
                let first_box = if horizontal {
                    first_box.h_full().w(relative(*ratio))
                } else {
                    first_box.w_full().h(relative(*ratio))
                };
                let divider = div()
                    .id(("divider", split as usize))
                    .flex_none()
                    .bg(color(colors.border))
                    .hover(|s| s.bg(color(colors.accent)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.drag = Some(SplitDrag { split });
                            cx.stop_propagation();
                        }),
                    );
                let divider = if horizontal {
                    divider.h_full().w(px(DIVIDER)).cursor_col_resize()
                } else {
                    divider.w_full().h(px(DIVIDER)).cursor_row_resize()
                };
                div()
                    .size_full()
                    .relative()
                    .flex()
                    .when(!horizontal, |d| d.flex_col())
                    .child(
                        canvas(
                            move |area, _, _| {
                                bounds.borrow_mut().insert(split, area);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(first_box)
                    .child(divider)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(second),
                    )
                    .into_any_element()
            }
        }
    }

    pub fn drag_split(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let split = drag.split;
        let Some(area) = self.split_bounds.borrow().get(&split).copied() else {
            return;
        };
        let Some(ws) = self.state.active() else {
            return;
        };
        let (id, root) = (ws.id, ws.root.clone());
        let Some(axis) = split_axis(&root, split) else {
            return;
        };
        let ratio = match axis {
            Axis::Horizontal => {
                f32::from(event.position.x - area.origin.x) / f32::from(area.size.width)
            }
            Axis::Vertical => {
                f32::from(event.position.y - area.origin.y) / f32::from(area.size.height)
            }
        };
        if ratio.is_finite()
            && let Some(ws) = self.state.workspace_mut(id)
            && ws.root.set_ratio(split, ratio)
        {
            self.send(Command::SetRatio { split, ratio });
            cx.notify();
        }
    }

    fn render_pane(
        &mut self,
        pane: &Pane,
        focused: bool,
        single: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme();
        let pane_id = pane.id;
        let active = pane.active_surface().map(|s| s.id);
        let unread = |surface: Id| {
            self.state
                .notifications
                .iter()
                .any(|n| n.unread && n.surface == surface)
        };
        let ringing = pane.surfaces.iter().any(|s| unread(s.id));
        let tabs: Vec<_> = pane
            .surfaces
            .iter()
            .map(|s| {
                let id = s.id;
                let selected = Some(id) == active;
                div()
                    .id(("tab", id as usize))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1p5()
                    .h_full()
                    .max_w(px(220.))
                    .px_2()
                    .cursor_pointer()
                    .on_drag(
                        DraggedTab {
                            surface: id,
                            label: s.label().into(),
                        },
                        |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                    )
                    .border_b_2()
                    .border_color(color(if selected && focused {
                        colors.accent
                    } else if selected {
                        colors.muted
                    } else {
                        colors.chrome
                    }))
                    .when(!selected, |d| d.text_color(color(colors.muted)))
                    .hover(|s| s.bg(color(colors.hover)))
                    .when(unread(id), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .size(px(7.))
                                .rounded_full()
                                .bg(color(colors.accent)),
                        )
                    })
                    .child(div().truncate().child(SharedString::from(s.label())))
                    .child(button(("close-tab", id as usize), "\u{00d7}", cx).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.send(Command::CloseSurface { surface: id });
                            cx.stop_propagation();
                        }),
                    ))
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            this.focus_surface(id, window, cx);
                            if event.click_count() == 2 {
                                this.prompt_rename_surface(id, window, cx);
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.open_tab_menu(id, event.position, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, _| {
                            this.send(Command::CloseSurface { surface: id })
                        }),
                    )
            })
            .collect();
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(30.))
            .bg(color(colors.chrome))
            .child(
                div()
                    .id(("tabs", pane_id as usize))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap_1()
                    .px_1()
                    .child(
                        button(("new-tab", pane_id as usize), "+", cx).on_click(cx.listener(
                            move |this, _, _, _| {
                                this.send(Command::NewSurface {
                                    workspace: None,
                                    pane: Some(pane_id),
                                    spawn: Spawn::default(),
                                })
                            },
                        )),
                    )
                    .child(
                        button(("split-right", pane_id as usize), "\u{25eb}", cx).on_click(
                            cx.listener(move |this, _, _, _| this.split(active, Direction::Right)),
                        ),
                    )
                    .child(
                        button(("split-down", pane_id as usize), "\u{2b13}", cx).on_click(
                            cx.listener(move |this, _, _, _| this.split(active, Direction::Down)),
                        ),
                    ),
            );
        // The ring marks a pane that wants attention.
        let ring = if ringing {
            colors.accent
        } else if focused && !single {
            colors.selected
        } else {
            colors.chrome
        };
        let zones = self.zones.clone();
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .border_2()
            .border_color(color(ring))
            .child(
                canvas(
                    move |area, _, _| {
                        zones.borrow_mut().panes.insert(pane_id, area);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .children(active.and_then(|id| self.terminal(id))),
            )
            .into_any_element()
    }
}

fn split_axis(node: &Node, split: Id) -> Option<Axis> {
    match node {
        Node::Pane(_) => None,
        Node::Split {
            id,
            axis,
            first,
            second,
            ..
        } => {
            if *id == split {
                Some(*axis)
            } else {
                split_axis(first, split).or_else(|| split_axis(second, split))
            }
        }
    }
}

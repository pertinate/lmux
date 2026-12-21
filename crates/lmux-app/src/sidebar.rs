//! The vertical list of groups and workspaces.

use std::path::Path;

use gpui::{
    AnyElement, Context, MouseButton, MouseDownEvent, SharedString, div, prelude::*, px, relative,
};
use lmux_core::model::{Group, Id, MoveSource, MoveTarget, Workspace, short_dir};
use lmux_core::protocol::Command;

use crate::app::LmuxApp;
use crate::drag::{DraggedTab, DraggedWorkspace};
use crate::panes::button;
use crate::theme::{Theme, ThemeAccess, color, parse_color};

fn badge(count: usize, colors: Theme) -> AnyElement {
    div()
        .flex_none()
        .px_1p5()
        .rounded_full()
        .bg(color(colors.accent))
        .text_color(color(colors.chrome))
        .text_size(px(11.))
        .child(SharedString::from(count.to_string()))
        .into_any_element()
}

/// A path with the home directory shortened to `~`.
fn tilde(path: &Path) -> String {
    match path.strip_prefix(lmux_core::paths::home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn detail(text: String, tint: u32) -> gpui::Div {
    div()
        .truncate()
        .text_size(px(11.))
        .text_color(color(tint))
        .child(SharedString::from(text))
}

impl LmuxApp {
    pub fn render_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let unread = self.state.notifications.iter().filter(|n| n.unread).count();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .px_2()
            .h(px(34.))
            .border_b_1()
            .border_color(color(colors.border))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        button("new-workspace", "+ Workspace", cx)
                            .on_click(cx.listener(|this, _, _, _| this.new_workspace(None))),
                    )
                    .child(button("new-group", "+ Group", cx).on_click(
                        cx.listener(|this, _, window, cx| this.prompt_new_group(None, window, cx)),
                    )),
            )
            .child(
                div()
                    .id("bell")
                    .flex()
                    .gap_1()
                    .items_center()
                    .child(button("bell-button", "\u{1f514}", cx))
                    .when(unread > 0, |d| d.child(badge(unread, colors)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.notifications_open = !this.notifications_open;
                        cx.notify();
                    })),
            );

        let mut rows: Vec<AnyElement> = Vec::new();
        let state = self.state.clone();
        for group in &state.groups {
            let members: Vec<&Workspace> = state
                .workspaces
                .iter()
                .filter(|w| w.group == Some(group.id))
                .collect();
            let unread = state
                .notifications
                .iter()
                .filter(|n| n.unread && members.iter().any(|w| w.id == n.workspace))
                .count();
            rows.push(self.render_group(group, members.len(), unread, cx));
            if !group.collapsed {
                for ws in members {
                    rows.push(self.render_workspace(ws, true, cx));
                }
            }
        }
        let loose: Vec<&Workspace> = state
            .workspaces
            .iter()
            .filter(|w| w.group.is_none_or(|g| state.group(g).is_none()))
            .collect();
        // Always present, as the way to open a terminal outside any group.
        rows.push(
            div()
                .id("ungrouped")
                .flex()
                .items_center()
                .justify_between()
                .px_2()
                .pt_2()
                .pb_1()
                .text_size(px(11.))
                .text_color(color(colors.muted))
                .drag_over::<DraggedWorkspace>(move |s, _, _, _| s.bg(color(colors.selected)))
                .on_drop(cx.listener(|this, dragged: &DraggedWorkspace, _, _| {
                    this.move_workspace(dragged.id, None, None)
                }))
                .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(color(colors.selected)))
                .on_drop(cx.listener(|this, dragged: &DraggedTab, window, cx| {
                    let target = MoveTarget::NewWorkspace { group: None };
                    this.apply_move(MoveSource::Surface(dragged.surface), target, window, cx)
                }))
                .child("UNGROUPED")
                .child(
                    button("ungrouped-add", "+", cx)
                        .text_size(px(13.))
                        .on_click(cx.listener(|this, _, _, _| this.new_workspace(None))),
                )
                .into_any_element(),
        );
        for ws in loose {
            rows.push(self.render_workspace(ws, false, cx));
        }

        let log = state.active().filter(|w| !w.logs.is_empty()).map(|ws| {
            let recent = ws.logs.iter().rev().take(4).rev();
            div()
                .flex_none()
                .flex()
                .flex_col()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(color(colors.border))
                .children(recent.map(|entry| {
                    let tint = match entry.level.as_str() {
                        "error" => colors.danger,
                        "warning" => colors.warning,
                        "success" => colors.ok,
                        _ => colors.muted,
                    };
                    detail(entry.message.clone(), tint)
                }))
        });

        div()
            .flex_none()
            .w(px(250.))
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(color(colors.border))
            .child(header)
            .child(
                div()
                    .id("workspaces")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .py_1()
                    .children(rows),
            )
            .children(log)
            .child(self.render_footer(cx))
            .into_any_element()
    }

    fn move_workspace(&self, workspace: Id, group: Option<Id>, before: Option<Id>) {
        self.send(Command::MoveWorkspace {
            workspace,
            group,
            before,
        });
    }

    fn render_group(
        &mut self,
        group: &Group,
        count: usize,
        unread: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme();
        let id = group.id;
        let collapsed = group.collapsed;
        let tint = group.settings.color.as_deref().and_then(parse_color);
        let directory = group.settings.cwd.as_ref().map(|d| tilde(d));
        let header = div()
            .id(("group-header", id as usize))
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .w(px(10.))
                    .text_color(color(colors.muted))
                    .child(if collapsed { "\u{25b8}" } else { "\u{25be}" }),
            )
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .font_weight(gpui::FontWeight::BOLD)
                    .when_some(tint, |d, tint| d.text_color(color(tint)))
                    .child(SharedString::from(group.name.clone())),
            )
            .when(collapsed && unread > 0, |d| d.child(badge(unread, colors)))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(color(colors.muted))
                    .child(SharedString::from(count.to_string())),
            )
            .child(
                button(("group-add", id as usize), "+", cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.new_workspace(Some(id));
                        if collapsed {
                            this.send(Command::SetGroupCollapsed {
                                group: id,
                                collapsed: false,
                            });
                        }
                        cx.stop_propagation();
                    },
                )),
            );
        div()
            .id(("group", id as usize))
            .flex()
            .flex_col()
            .px_2()
            .py_1()
            .cursor_pointer()
            .hover(|s| s.bg(color(colors.hover)))
            .drag_over::<DraggedWorkspace>(move |s, _, _, _| s.bg(color(colors.selected)))
            .on_drop(cx.listener(move |this, dragged: &DraggedWorkspace, _, _| {
                this.move_workspace(dragged.id, Some(id), None)
            }))
            .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(color(colors.selected)))
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                let target = MoveTarget::NewWorkspace { group: Some(id) };
                this.apply_move(MoveSource::Surface(dragged.surface), target, window, cx)
            }))
            .child(header)
            .children(directory.map(|d| detail(d, colors.muted).pl(px(16.))))
            .on_click(cx.listener(move |this, _, _, _| {
                this.send(Command::SetGroupCollapsed {
                    group: id,
                    collapsed: !collapsed,
                })
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.open_group_menu(id, event.position, cx)
                }),
            )
            .into_any_element()
    }

    fn render_workspace(
        &mut self,
        ws: &Workspace,
        indented: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme();
        let id = ws.id;
        let group = ws.group;
        let selected = self.state.active().is_some_and(|a| a.id == id);
        let tint = group
            .and_then(|g| self.state.group(g))
            .and_then(|g| g.settings.color.as_deref())
            .and_then(parse_color);
        let label = SharedString::from(self.state.workspace_label(ws));
        let unread = self
            .state
            .notifications
            .iter()
            .filter(|n| n.unread && n.workspace == id)
            .count();
        let latest = self
            .state
            .notifications
            .iter()
            .rev()
            .find(|n| n.unread && n.workspace == id)
            .map(|n| {
                if n.body.is_empty() {
                    n.title.clone()
                } else {
                    n.body.clone()
                }
            });
        let cwd = ws
            .root
            .pane(ws.focused_pane)
            .and_then(|p| p.active_surface())
            .map(|s| short_dir(&s.cwd));
        let mut context: Vec<String> = Vec::new();
        context.extend(ws.branch.clone());
        context.extend(cwd);
        context.extend((!ws.ports.is_empty()).then(|| {
            ws.ports
                .iter()
                .take(4)
                .map(|p| format!(":{p}"))
                .collect::<Vec<_>>()
                .join(" ")
        }));

        let row = div()
            .id(("workspace", id as usize))
            .flex()
            .flex_col()
            .gap_0p5()
            .mx_1()
            .px_2()
            .py_1()
            .when(indented, |d| d.ml_4())
            .rounded_md()
            .cursor_pointer()
            .border_l_2()
            .border_color(color(match (selected, tint) {
                (_, Some(tint)) => tint,
                (true, None) => colors.accent,
                (false, None) => colors.chrome,
            }))
            .when(selected, |d| d.bg(color(colors.selected)))
            .when(!selected, |d| d.hover(|s| s.bg(color(colors.hover))))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                    .when(unread > 0, |d| d.child(badge(unread, colors))),
            )
            .child(detail(context.join(" \u{00b7} "), colors.muted))
            .children(latest.map(|text| detail(text, colors.accent)))
            .children(ws.status.iter().map(|(key, entry)| {
                let tint = entry
                    .color
                    .as_deref()
                    .and_then(parse_color)
                    .unwrap_or(colors.warning);
                detail(format!("{key}: {}", entry.value), tint)
            }))
            .children(ws.progress.as_ref().map(|progress| {
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .children(
                        progress
                            .label
                            .clone()
                            .map(|label| detail(label, colors.muted)),
                    )
                    .child(
                        div()
                            .h(px(3.))
                            .w_full()
                            .rounded_full()
                            .bg(color(colors.border))
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(color(colors.accent))
                                    .w(relative(progress.value)),
                            ),
                    )
            }));
        row.on_click(
            cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                this.select_workspace(id, window, cx);
                if event.click_count() == 2 {
                    this.prompt_rename_workspace(id, window, cx);
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.open_workspace_menu(id, event.position, cx)
            }),
        )
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _, window, cx| this.close_workspace(id, window, cx)),
        )
        .on_drag(DraggedWorkspace { id, label }, |dragged, _, _, cx| {
            cx.new(|_| dragged.clone())
        })
        .drag_over::<DraggedWorkspace>(move |s, _, _, _| s.bg(color(colors.selected)))
        .on_drop(cx.listener(move |this, dragged: &DraggedWorkspace, _, _| {
            if dragged.id != id {
                this.move_workspace(dragged.id, group, Some(id))
            }
        }))
        // A tab dropped on an entry joins it.
        .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(color(colors.selected)))
        .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
            let pane = this.state.workspace(id).map(|w| w.focused_pane);
            if let Some(pane) = pane {
                let source = MoveSource::Surface(dragged.surface);
                this.apply_move(source, MoveTarget::Tab { pane }, window, cx)
            }
        }))
        .into_any_element()
    }
}

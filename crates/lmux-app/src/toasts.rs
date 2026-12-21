//! Pop-ups announcing notifications as they arrive.

use std::time::Duration;

use gpui::{AnyElement, Context, SharedString, Task, Window, deferred, div, prelude::*, px};
use lmux_core::model::Id;

use crate::app::LmuxApp;
use crate::panes::button;
use crate::theme::{Settings, ThemeAccess, color};

/// More than this and the oldest make way.
const MOST: usize = 3;

pub struct Toast {
    notification: Id,
    /// Dismisses it; absent while nobody can be looking, or if toasts are
    /// kept until dismissed.
    expiry: Option<Task<()>>,
}

#[derive(Default)]
pub struct Toasts {
    shown: Vec<Toast>,
    /// The newest notification already accounted for.
    seen: Id,
}

impl LmuxApp {
    /// Raises toasts for notifications that arrived with the latest state. Those
    /// already there when connecting are old news.
    pub fn announce(&mut self, first: bool, window: &mut Window, cx: &mut Context<Self>) {
        let notifications = &self.state.notifications;
        if !first {
            let new = notifications.iter().filter(|n| n.id > self.toasts.seen);
            self.toasts.shown.extend(new.map(|n| Toast {
                notification: n.id,
                expiry: None,
            }));
        }
        // A new connection may count from anywhere. Otherwise ids only grow,
        // and clearing the list leaves the mark where it was.
        let newest = notifications.iter().map(|n| n.id).max();
        if first || newest.is_some() {
            self.toasts.seen = newest.unwrap_or_default();
        }
        self.toasts
            .shown
            .retain(|t| notifications.iter().any(|n| n.id == t.notification));
        let excess = self.toasts.shown.len().saturating_sub(MOST);
        self.toasts.shown.drain(..excess);
        self.time_toasts(window, cx);
    }

    /// Toasts wait while the window is in the background, so that they are
    /// still there on return, and count down once it is in front.
    pub fn time_toasts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        let seconds = cx.global::<Settings>().config.notification_seconds;
        for toast in &mut self.toasts.shown {
            if !active || seconds == 0 {
                toast.expiry = None;
            } else if toast.expiry.is_none() {
                let id = toast.notification;
                toast.expiry = Some(cx.spawn(async move |this, cx| {
                    let shown_for = Duration::from_secs(seconds);
                    cx.background_executor().timer(shown_for).await;
                    this.update(cx, |this, cx| this.dismiss_toast(id, cx)).ok();
                }));
            }
        }
    }

    /// Starts the countdowns over.
    pub fn restart_toast_timers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for toast in &mut self.toasts.shown {
            toast.expiry = None;
        }
        self.time_toasts(window, cx);
    }

    fn dismiss_toast(&mut self, notification: Id, cx: &mut Context<Self>) {
        self.toasts.shown.retain(|t| t.notification != notification);
        cx.notify();
    }

    pub fn render_toasts(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.theme();
        let cards: Vec<_> = self
            .toasts
            .shown
            .iter()
            .filter_map(|toast| {
                let id = toast.notification;
                let n = self.state.notifications.iter().find(|n| n.id == id)?;
                let surface = n.surface;
                let workspace = self
                    .state
                    .workspace(n.workspace)
                    .map(|w| self.state.workspace_label(w))
                    .unwrap_or_default();
                let card = div()
                    .id(("toast", id as usize))
                    .occlude()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .w(px(300.))
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .bg(color(colors.panel))
                    .border_1()
                    .border_color(color(colors.accent))
                    .rounded_md()
                    .shadow_lg()
                    .hover(|s| s.bg(color(colors.selected)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(color(colors.accent))
                                    .child(SharedString::from(n.title.clone())),
                            )
                            .child(button("toast-close", "\u{00d7}", cx).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.dismiss_toast(id, cx);
                                },
                            ))),
                    )
                    .children(
                        n.subtitle
                            .clone()
                            .map(|s| div().child(SharedString::from(s))),
                    )
                    .when(!n.body.is_empty(), |d| {
                        d.child(
                            div()
                                .line_clamp(3)
                                .child(SharedString::from(n.body.clone())),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(color(colors.muted))
                            .child(SharedString::from(workspace)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dismiss_toast(id, cx);
                        this.focus_surface(surface, window, cx);
                    }));
                Some(card)
            })
            .collect();
        (!cards.is_empty()).then(|| {
            deferred(
                div()
                    .absolute()
                    .right_4()
                    .bottom_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(cards),
            )
            .into_any_element()
        })
    }
}

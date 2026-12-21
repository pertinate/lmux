//! Checking for updates, the banner offering one, and the line under the
//! sidebar.

use std::time::Duration;

use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

use crate::app::LmuxApp;
use crate::panes::button;
use crate::settings_ui::Section;
use crate::theme::{Settings, ThemeAccess, color};
use crate::update::{self, Release};

/// How often a long-running app looks again.
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Default)]
pub enum UpdateStatus {
    #[default]
    Quiet,
    Checking,
    UpToDate,
    Available(Release),
    Installing(Release),
    Failed(SharedString),
}

impl LmuxApp {
    /// Looks for updates now and then, in release builds, while allowed to.
    pub fn watch_for_updates(&mut self, cx: &mut Context<Self>) {
        if !lmux_core::IS_RELEASE {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let checked = this.update(cx, |this, cx| {
                    if cx.global::<Settings>().check_for_updates {
                        this.check_for_updates(false, cx);
                    }
                });
                if checked.is_err() {
                    return;
                }
                cx.background_executor().timer(INTERVAL).await;
            }
        })
        .detach();
    }

    /// `asked` says the user wants to hear the outcome either way.
    pub fn check_for_updates(&mut self, asked: bool, cx: &mut Context<Self>) {
        if matches!(
            self.update,
            UpdateStatus::Checking | UpdateStatus::Installing(_)
        ) {
            return;
        }
        if asked {
            self.update = UpdateStatus::Checking;
            cx.notify();
        }
        let check = cx
            .background_executor()
            .spawn(async { update::check(lmux_core::VERSION) });
        cx.spawn(async move |this, cx| {
            let result = check.await;
            this.update(cx, |this, cx| {
                // An install may have begun meanwhile.
                if matches!(this.update, UpdateStatus::Installing(_)) {
                    return;
                }
                match result {
                    Ok(Some(release)) => this.update = UpdateStatus::Available(release),
                    Ok(None) if asked => this.update = UpdateStatus::UpToDate,
                    Err(err) if asked => {
                        this.update = UpdateStatus::Failed(format!("{err:#}").into())
                    }
                    Ok(None) => {}
                    // Offline is normal; say nothing unless asked.
                    Err(err) => eprintln!("lmux-app: checking for updates: {err:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn install_update(&mut self, release: Release, cx: &mut Context<Self>) {
        let (Some(package), Some(installation)) = (release.package.clone(), update::installation())
        else {
            // Installed some other way: leave it to the user.
            cx.open_url(&release.page);
            return;
        };
        self.update = UpdateStatus::Installing(release);
        cx.notify();
        let install = cx.background_executor().spawn(async move {
            update::apply(&package, &installation)?;
            update::relaunch(&installation)
        });
        cx.spawn(async move |this, cx| {
            let result = install.await;
            this.update(cx, |this, cx| match result {
                Ok(()) => cx.quit(),
                Err(err) => {
                    this.update = UpdateStatus::Failed(format!("Update failed: {err:#}").into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn render_update_banner(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.theme();
        let banner = div()
            .flex()
            .gap_3()
            .items_center()
            .justify_center()
            .p_2()
            .bg(color(colors.panel));
        let dismiss =
            button("update-dismiss", "Later", cx).on_click(cx.listener(|this, _, _, cx| {
                this.update = UpdateStatus::Quiet;
                cx.notify();
            }));
        let banner = match &self.update {
            UpdateStatus::Quiet | UpdateStatus::Checking | UpdateStatus::UpToDate => return None,
            UpdateStatus::Available(release) => {
                let installable = release.package.is_some() && update::installation().is_some();
                let (page, chosen) = (release.page.clone(), release.clone());
                banner
                    .child(SharedString::from(format!(
                        "lmux {} is available.{}",
                        release.version,
                        if installable {
                            " Your terminals keep running."
                        } else {
                            ""
                        }
                    )))
                    .child(
                        button(
                            "update-install",
                            if installable {
                                "Update and restart"
                            } else {
                                "Download"
                            },
                            cx,
                        )
                        .text_color(color(colors.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.install_update(chosen.clone(), cx)
                        })),
                    )
                    .child(
                        button("update-notes", "Release notes", cx)
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&page))),
                    )
                    .child(dismiss)
            }
            UpdateStatus::Installing(release) => banner.child(SharedString::from(format!(
                "Downloading lmux {}\u{2026}",
                release.version
            ))),
            UpdateStatus::Failed(message) => banner
                .text_color(color(colors.danger))
                .child(message.clone())
                .child(dismiss),
        };
        Some(banner.into_any_element())
    }

    pub fn render_footer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let note = match &self.update {
            UpdateStatus::Available(_) => Some("update"),
            UpdateStatus::Installing(_) => Some("updating\u{2026}"),
            _ => None,
        };
        let development = if lmux_core::IS_RELEASE { "" } else { " (dev)" };
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(color(colors.border))
            .text_size(px(11.))
            .text_color(color(colors.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(format!(
                        "lmux {}{development}",
                        lmux_core::VERSION
                    ))),
            )
            .children(note.map(|note| {
                button("update-note", note, cx)
                    .text_color(color(colors.accent))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings(Section::Updates, window, cx)
                    }))
            }))
            .child(
                button("settings", "Settings", cx)
                    .text_size(px(12.))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings(Section::Appearance, window, cx)
                    })),
            )
            .into_any_element()
    }
}

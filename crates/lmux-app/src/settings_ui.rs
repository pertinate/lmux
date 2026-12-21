//! The settings dialog: sections down the left, their settings on the right.
//! Changes are saved to the config file as they are made.

use gpui::{
    AnyElement, Context, ElementId, FocusHandle, KeyDownEvent, MouseButton, SharedString, Window,
    deferred, div, prelude::*, px,
};
use lmux_core::config::{Config, Value};
use lmux_core::paths::themes_dir;
use lmux_core::protocol::Command;
use lmux_core::theme::{self as colours, Theme};

use crate::app::LmuxApp;
use crate::overlay::Field;
use crate::panes::button;
use crate::theme::{Settings, ThemeAccess, color};
use crate::update;
use crate::updates_ui::UpdateStatus;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Appearance,
    Terminal,
    Notifications,
    Updates,
}

impl Section {
    const ALL: [Self; 4] = [
        Self::Appearance,
        Self::Terminal,
        Self::Notifications,
        Self::Updates,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Terminal => "Terminal",
            Self::Notifications => "Notifications",
            Self::Updates => "Updates",
        }
    }
}

/// A setting typed as text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Text {
    Font,
    Shell,
}

impl Text {
    fn key(self) -> &'static str {
        match self {
            Self::Font => "font_family",
            Self::Shell => "shell",
        }
    }

    fn value(self, config: &Config) -> &str {
        match self {
            Self::Font => &config.font_family,
            Self::Shell => &config.shell,
        }
    }
}

/// A numeric setting, changed in steps.
#[derive(Clone, Copy)]
enum Number {
    FontSize,
    Scrollback,
    History,
    NotificationSeconds,
}

impl Number {
    fn key(self) -> &'static str {
        match self {
            Self::FontSize => "font_size",
            Self::Scrollback => "scrollback_lines",
            Self::History => "history_megabytes",
            Self::NotificationSeconds => "notification_seconds",
        }
    }

    fn get(self, config: &Config) -> f64 {
        match self {
            Self::FontSize => config.font_size.into(),
            Self::Scrollback => config.scrollback_lines as f64,
            Self::History => config.history_megabytes as f64,
            Self::NotificationSeconds => config.notification_seconds as f64,
        }
    }

    /// The value `steps` away, within bounds.
    fn stepped(self, config: &Config, steps: f64) -> Value {
        let (step, least, most) = match self {
            Self::FontSize => (1.0, 6.0, 72.0),
            Self::Scrollback => (1000.0, 0.0, 100_000.0),
            Self::History => (1.0, 1.0, 64.0),
            Self::NotificationSeconds => (1.0, 0.0, 120.0),
        };
        let value = (self.get(config) + steps * step).clamp(least, most);
        match self {
            Self::FontSize => value.into(),
            Self::Scrollback | Self::History | Self::NotificationSeconds => (value as i64).into(),
        }
    }

    /// The value as shown between the buttons.
    fn label(self, config: &Config) -> String {
        match self {
            Self::NotificationSeconds if config.notification_seconds == 0 => "Never".into(),
            Self::NotificationSeconds => format!("{}s", config.notification_seconds),
            _ => self.get(config).to_string(),
        }
    }
}

#[derive(Clone, Copy)]
enum Switch {
    SystemNotifications,
    OscNotifications,
    OscCwd,
    OscProgress,
    ProgramStatus,
    UpdateChecks,
}

pub struct SettingsDialog {
    section: Section,
    /// The text setting being typed into.
    editing: Option<(Text, Field)>,
    error: Option<SharedString>,
    focus: FocusHandle,
}

/// The built-in theme, then the ones written as files beside the config.
fn themes() -> Vec<(SharedString, Theme)> {
    let dir = themes_dir();
    let mut themes = colours::available(&dir)
        .into_iter()
        .filter_map(|name| {
            colours::read(&dir, &name)
                .ok()
                .map(|theme| (SharedString::from(name), theme))
        })
        .collect::<Vec<_>>();
    // The built-in one, unless a file of its name stands in for it.
    if !themes.iter().any(|(name, _)| name == colours::DEFAULT) {
        themes.insert(0, (colours::DEFAULT.into(), Theme::default()));
    }
    themes
}

/// A labelled row with its control at the right.
fn row(
    label: &'static str,
    hint: &'static str,
    control: impl IntoElement,
    cx: &impl ThemeAccess,
) -> gpui::Div {
    let colors = cx.theme();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(label)
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(color(colors.muted))
                        .child(hint),
                ),
        )
        .child(div().flex_none().child(control))
}

impl LmuxApp {
    pub fn open_settings(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() {
            return;
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.menu = None;
        self.settings = Some(SettingsDialog {
            section,
            editing: None,
            error: None,
            focus,
        });
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_text(window, cx);
        // Stay open to show why something could not be saved.
        if self.settings.as_ref().is_some_and(|s| s.error.is_none()) {
            self.discard_settings(window, cx);
        }
    }

    fn discard_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = None;
        self.restore_focus(window, cx);
        cx.notify();
    }

    /// Saves one setting and puts it into effect.
    fn change_setting(
        &mut self,
        key: &str,
        value: Option<Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = Config::store(key, value);
        if let Some(dialog) = &mut self.settings {
            dialog.error = result
                .as_ref()
                .err()
                .map(|err| format!("Not saved: {err:#}").into());
        }
        if result.is_ok() {
            let config = Config::load();
            let zoomed = {
                let current = cx.global::<Settings>();
                // Zooming is temporary; leave it be unless the size changed.
                (config.font_size == current.config.font_size).then_some(current.font_size)
            };
            let fonts = cx.text_system().all_font_names();
            let mut settings = Settings::new(&config, &fonts);
            if let Some(size) = zoomed {
                settings.font_size = size;
            }
            cx.set_global(settings);
            self.restart_toast_timers(window, cx);
            self.send(Command::ReloadConfig);
            // Every terminal draws with these.
            cx.refresh_windows();
        }
        cx.notify();
    }

    /// Saves the text setting being edited, if it differs.
    fn commit_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((which, field)) = self.settings.as_mut().and_then(|s| s.editing.take()) else {
            return;
        };
        let text = field.text.trim().to_string();
        if text != which.value(&cx.global::<Settings>().config) {
            // Empty means the default, which needs no entry.
            let value = (!text.is_empty()).then(|| text.into());
            self.change_setting(which.key(), value, window, cx);
        }
    }

    fn settings_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let Some(dialog) = &mut self.settings else {
            return;
        };
        match (event.keystroke.key.as_str(), &mut dialog.editing) {
            ("escape", Some(_)) => dialog.editing = None,
            ("escape", None) => return self.discard_settings(window, cx),
            ("enter" | "tab", _) => self.commit_text(window, cx),
            (_, Some((_, field))) => field.key(event, cx),
            (_, None) => {}
        }
        cx.notify();
    }

    fn text_setting(
        &self,
        which: Text,
        placeholder: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme();
        let editing = self
            .settings
            .as_ref()
            .and_then(|s| s.editing.as_ref())
            .filter(|(current, _)| *current == which)
            .map(|(_, field)| field);
        let saved = which.value(&cx.global::<Settings>().config).to_string();
        let (text, selected) = match editing {
            Some(field) => (format!("{}\u{258f}", field.text), field.selected),
            None => (saved, false),
        };
        let empty = text.is_empty();
        div()
            .id(which.key())
            .w(px(220.))
            .min_h(px(30.))
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(color(if editing.is_some() {
                colors.accent
            } else {
                colors.border
            }))
            .bg(color(colors.chrome))
            .cursor_text()
            .when(empty, |d| d.text_color(color(colors.muted)))
            .child(
                div()
                    .when(selected, |d| d.bg(color(colors.selected)))
                    .child(if empty { placeholder } else { text.into() }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                let current = this.settings.as_ref().and_then(|s| s.editing.as_ref());
                if current.is_some_and(|(current, _)| *current == which) {
                    return;
                }
                this.commit_text(window, cx);
                let text = which.value(&cx.global::<Settings>().config).to_string();
                if let Some(dialog) = &mut this.settings {
                    let field = Field {
                        label: None,
                        text,
                        selected: false,
                    };
                    dialog.editing = Some((which, field));
                }
                cx.notify();
            }))
            .into_any_element()
    }

    fn number_setting(&self, which: Number, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let value = which.label(&cx.global::<Settings>().config);
        let step = |suffix: &'static str, label: &'static str, steps: f64| {
            let id: ElementId = SharedString::from(format!("{}-{suffix}", which.key())).into();
            button(id, label, cx)
                .px_2()
                .border_1()
                .border_color(color(colors.border))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.commit_text(window, cx);
                    let value = which.stepped(&cx.global::<Settings>().config, steps);
                    this.change_setting(which.key(), Some(value), window, cx);
                }))
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(step("less", "\u{2212}", -1.0))
            .child(
                div()
                    .w(px(60.))
                    .flex()
                    .justify_center()
                    .child(SharedString::from(value)),
            )
            .child(step("more", "+", 1.0))
            .into_any_element()
    }

    fn switch_setting(&self, which: Switch, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let config = &cx.global::<Settings>().config;
        let (key, on) = match which {
            Switch::SystemNotifications => ("desktop_notifications", config.desktop_notifications),
            Switch::OscNotifications => ("osc_notifications", config.osc_notifications),
            Switch::OscCwd => ("osc_cwd", config.osc_cwd),
            Switch::OscProgress => ("osc_progress", config.osc_progress),
            Switch::ProgramStatus => ("program_status", config.program_status),
            Switch::UpdateChecks => ("check_for_updates", config.check_for_updates),
        };
        div()
            .id(key)
            .flex()
            .w(px(38.))
            .h(px(20.))
            .p(px(2.))
            .rounded_full()
            .cursor_pointer()
            .bg(color(if on { colors.accent } else { colors.border }))
            .when(on, |d| d.justify_end())
            .child(div().size(px(16.)).rounded_full().bg(color(colors.text)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.commit_text(window, cx);
                this.change_setting(key, Some((!on).into()), window, cx);
                if matches!(which, Switch::UpdateChecks) && !on && lmux_core::IS_RELEASE {
                    this.check_for_updates(false, cx);
                }
            }))
            .into_any_element()
    }

    fn update_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let status = match &self.update {
            UpdateStatus::Quiet => String::new(),
            UpdateStatus::Checking => "Checking\u{2026}".into(),
            UpdateStatus::UpToDate => "You are up to date.".into(),
            UpdateStatus::Available(release) => format!("lmux {} is available.", release.version),
            UpdateStatus::Installing(release) => {
                format!("Downloading lmux {}\u{2026}", release.version)
            }
            UpdateStatus::Failed(message) => message.to_string(),
        };
        let failed = matches!(self.update, UpdateStatus::Failed(_));
        let install = match &self.update {
            UpdateStatus::Available(release) => {
                let installable = release.package.is_some() && update::installation().is_some();
                let chosen = release.clone();
                let label = if installable {
                    "Update and restart"
                } else {
                    "Download"
                };
                Some(
                    button("settings-install", label, cx)
                        .text_color(color(colors.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.install_update(chosen.clone(), cx)
                        })),
                )
            }
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("settings-check", "Check now", cx)
                            .border_1()
                            .border_color(color(colors.border))
                            .on_click(
                                cx.listener(|this, _, _, cx| this.check_for_updates(true, cx)),
                            ),
                    )
                    .children(install),
            )
            .child(
                div()
                    .when(failed, |d| d.text_color(color(colors.danger)))
                    .child(SharedString::from(status)),
            )
            .into_any_element()
    }

    /// The themes to choose between, each shown by a few of its colours.
    fn theme_setting(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let chosen = cx.global::<Settings>().config.theme.clone();
        let problem = cx.global::<Settings>().theme_error.clone();
        let choices = themes().into_iter().map(|(name, theme)| {
            // The built-in theme is the config's empty value.
            let builtin = name == colours::DEFAULT;
            let picked = if builtin {
                chosen.is_empty()
            } else {
                chosen == name
            };
            let swatches = theme
                .preview()
                .into_iter()
                .map(|tint| div().size(px(14.)).rounded_sm().bg(color(tint)));
            div()
                .id(name.clone())
                .flex()
                .flex_col()
                .gap_1()
                .px_2()
                .py_1p5()
                .rounded_sm()
                .border_1()
                .border_color(color(if picked { colors.accent } else { colors.border }))
                .cursor_pointer()
                .child(div().flex().gap_1().children(swatches))
                .child(div().text_size(px(11.)).child(name.clone()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.commit_text(window, cx);
                    let value = (!builtin).then(|| Value::from(name.to_string()));
                    this.change_setting("theme", value, window, cx);
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child("Theme")
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(color(colors.muted))
                    .child("The colours of the interface and of terminals."),
            )
            .child(
                div()
                    .id("theme-list")
                    .overflow_y_scroll()
                    .max_h(px(120.))
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(choices),
            )
            .children(problem.map(|problem| {
                div()
                    .text_size(px(11.))
                    .text_color(color(colors.danger))
                    .child(problem)
            }))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(color(colors.muted))
                    .child(SharedString::from(format!(
                        "Themes are the files in {}",
                        themes_dir().display()
                    ))),
            )
            .into_any_element()
    }

    fn settings_rows(&self, section: Section, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match section {
            Section::Appearance => {
                let font = cx.global::<Settings>().font_family.clone();
                vec![
                    self.theme_setting(cx).into_any_element(),
                    row(
                        "Font",
                        "A monospace font family. Empty uses the system's.",
                        self.text_setting(Text::Font, font, cx), cx)
                    .into_any_element(),
                    row(
                        "Font size",
                        "Zoom shortcuts change it until you quit.",
                        self.number_setting(Number::FontSize, cx), cx)
                    .into_any_element(),
                ]
            }
            Section::Terminal => vec![
                row(
                    "Shell",
                    "Used by new terminals.",
                    self.text_setting(Text::Shell, "System default".into(), cx), cx)
                .into_any_element(),
                row(
                    "Scrollback lines",
                    "For terminals opened from now on.",
                    self.number_setting(Number::Scrollback, cx), cx)
                .into_any_element(),
                row(
                    "Saved history (MB)",
                    "Output kept per new terminal across restarts.",
                    self.number_setting(Number::History, cx), cx)
                .into_any_element(),
            ],
            Section::Notifications => vec![
                row(
                    "Pop-up duration",
                    "How long notifications stay on screen in lmux. Never keeps them until dismissed.",
                    self.number_setting(Number::NotificationSeconds, cx), cx)
                .into_any_element(),
                row(
                    "System notifications",
                    "For terminals you are not viewing. `lmux notify --system` always sends one.",
                    self.switch_setting(Switch::SystemNotifications, cx), cx)
                .into_any_element(),
                row(
                    "Escape-sequence notifications",
                    "Pop-ups from programs using OSC 9, 777 or 99.",
                    self.switch_setting(Switch::OscNotifications, cx), cx)
                .into_any_element(),
                row(
                    "Working directory (OSC 7)",
                    "Follow the directory the shell reports, for new splits and the sidebar.",
                    self.switch_setting(Switch::OscCwd, cx), cx)
                .into_any_element(),
                row(
                    "Progress bars (OSC 9;4)",
                    "Show progress that programs report in the workspace.",
                    self.switch_setting(Switch::OscProgress, cx), cx)
                .into_any_element(),
                row(
                    "Program status (OSC 7501)",
                    "Lets programs report working, blocked, done or failed in the sidebar and notifications.",
                    self.switch_setting(Switch::ProgramStatus, cx), cx)
                .into_any_element(),
            ],
            Section::Updates => {
                let development = if lmux_core::IS_RELEASE {
                    ""
                } else {
                    " (development build)"
                };
                vec![
                    div()
                        .child(SharedString::from(format!(
                            "lmux {}{development}",
                            lmux_core::VERSION
                        )))
                        .into_any_element(),
                    self.update_controls(cx),
                    row(
                        "Check automatically",
                        "Release builds ask GitHub now and then.",
                        self.switch_setting(Switch::UpdateChecks, cx), cx)
                    .into_any_element(),
                ]
            }
        }
    }

    pub fn render_settings(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.theme();
        let dialog = self.settings.as_ref()?;
        let (section, error, focus) = (dialog.section, dialog.error.clone(), dialog.focus.clone());
        let tabs = Section::ALL.into_iter().map(|tab| {
            div()
                .id(tab.name())
                .px_3()
                .py_1p5()
                .rounded_sm()
                .cursor_pointer()
                .when(tab == section, |d| d.bg(color(colors.selected)))
                .when(tab != section, |d| {
                    d.text_color(color(colors.muted))
                        .hover(|s| s.bg(color(colors.hover)))
                })
                .child(tab.name())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.commit_text(window, cx);
                    if let Some(dialog) = &mut this.settings {
                        dialog.section = tab;
                    }
                    cx.notify();
                }))
        });
        let navigation = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_0p5()
            .w(px(160.))
            .p_2()
            .bg(color(colors.chrome))
            .border_r_1()
            .border_color(color(colors.border))
            .child(div().px_3().pt_1().pb_2().child("Settings"))
            .children(tabs.collect::<Vec<_>>());
        let content = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .p_4()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(section.name()),
                    )
                    .child(button("settings-close", "\u{00d7}", cx).on_click(
                        cx.listener(|this, _, window, cx| this.close_settings(window, cx)),
                    )),
            )
            .children(self.settings_rows(section, cx))
            .children(error.map(|error| div().text_color(color(colors.danger)).child(error)))
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(color(colors.muted))
                    .child(SharedString::from(format!(
                        "Saved to {}",
                        lmux_core::paths::config_file().display()
                    ))),
            );
        let panel = div()
            .occlude()
            .track_focus(&focus)
            .key_context("Settings")
            .on_key_down(cx.listener(Self::settings_key))
            .flex()
            .w(px(660.))
            .max_w_full()
            .h(px(400.))
            .overflow_hidden()
            .bg(color(colors.panel))
            .border_1()
            .border_color(color(colors.border))
            .rounded_lg()
            .shadow_lg()
            .child(navigation)
            .child(content);
        let backdrop = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(gpui::black().opacity(0.4))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if let Some(dialog) = &this.settings {
                        window.focus(&dialog.focus.clone(), cx);
                        window.prevent_default();
                    }
                }),
            )
            .child(panel);
        Some(deferred(backdrop).with_priority(2).into_any_element())
    }
}

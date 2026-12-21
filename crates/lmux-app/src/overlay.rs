//! Context menus, text prompts and the notification panel.

use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, ClipboardItem, Context, FocusHandle, KeyDownEvent, MouseButton, PathPromptOptions,
    Pixels, Point, SharedString, Window, anchored, deferred, div, prelude::*, px,
};
use lmux_core::model::{GroupSettings, Id};
use lmux_core::protocol::{Command, Spawn};

use crate::app::LmuxApp;
use crate::panes::button;
use crate::theme::{ThemeAccess, color};

type Choose = Rc<dyn Fn(&mut LmuxApp, &mut Window, &mut Context<LmuxApp>)>;
/// What a dialog was left holding.
struct Answers {
    /// One per field, trimmed.
    fields: Vec<String>,
    color: Option<String>,
}

/// An error keeps the dialog open and is shown in it.
type Submit = Rc<dyn Fn(&mut LmuxApp, Answers) -> Result<(), String>>;

/// Choices offered for a group's colour.
const SWATCHES: [u32; 6] = [0x6ea8fe, 0x8fcf7a, 0xe5c06e, 0xe5646e, 0xc58af9, 0x5fc9c4];

pub struct Menu {
    position: Point<Pixels>,
    items: Vec<(SharedString, Choose)>,
}

pub struct Field {
    pub label: Option<SharedString>,
    pub text: String,
    /// All of the text is selected, so the first thing typed replaces it.
    pub selected: bool,
}

impl Field {
    /// Puts a directory in the field in place of whatever was there.
    fn fill(&mut self, text: String) {
        self.text = text;
        self.selected = false;
    }

    /// Applies a key press: typing, deleting and the clipboard.
    pub fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<LmuxApp>) {
        let key = &event.keystroke;
        // Ctrl, or also Cmd on macOS.
        let control = key.modifiers.control || key.modifiers.secondary(cx);
        match key.key.as_str() {
            "a" if control => {
                self.selected = !self.text.is_empty();
                return;
            }
            // Copying leaves the selection in place.
            "c" if control => {
                if self.selected {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.text.clone()));
                }
                return;
            }
            // The cursor is always at the end; these just drop the selection.
            "left" | "right" | "home" | "end" => {
                self.selected = false;
                return;
            }
            // A modifier on its own must not drop the selection.
            "shift" | "control" | "alt" | "platform" | "function" => return,
            _ => {}
        }
        let replace = std::mem::take(&mut self.selected);
        let text = &mut self.text;
        let typed = match key.key.as_str() {
            "backspace" | "delete" if replace => {
                text.clear();
                None
            }
            "backspace" if control => {
                text.clear();
                None
            }
            "backspace" => {
                text.pop();
                None
            }
            "u" if control => {
                text.clear();
                None
            }
            "x" if control => {
                if replace {
                    let cut = std::mem::take(text);
                    cx.write_to_clipboard(ClipboardItem::new_string(cut));
                }
                None
            }
            "v" if control => cx.read_from_clipboard().and_then(|item| item.text()),
            _ if control || key.modifiers.alt => None,
            _ => key.key_char.clone(),
        };
        if let Some(typed) = typed {
            if replace {
                text.clear();
            }
            text.extend(typed.chars().filter(|c| !c.is_control()));
        }
    }
}

/// A modal dialog: a confirmation when it has no fields.
pub struct Prompt {
    title: SharedString,
    fields: Vec<Field>,
    /// The field being typed into.
    active: usize,
    /// Present when the dialog offers colours; the inner value is the choice.
    color: Option<Option<String>>,
    /// This field holds a directory: offer a picker and the focused
    /// terminal's directory.
    directory_field: Option<usize>,
    error: Option<SharedString>,
    focus: FocusHandle,
    submit: Submit,
}

fn item(
    label: impl Into<SharedString>,
    choose: impl Fn(&mut LmuxApp, &mut Window, &mut Context<LmuxApp>) + 'static,
) -> (SharedString, Choose) {
    (label.into(), Rc::new(choose))
}

fn age(time: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match now.saturating_sub(time) {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

impl LmuxApp {
    /// Asks for one line of text, or just for confirmation when `text` is `None`.
    fn open_prompt(
        &mut self,
        title: impl Into<SharedString>,
        text: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        submit: impl Fn(&mut LmuxApp, String) + 'static,
    ) {
        let fields = text
            .map(|text| Field {
                label: None,
                selected: !text.is_empty(),
                text,
            })
            .into_iter()
            .collect();
        let prompt = Prompt {
            title: title.into(),
            fields,
            active: 0,
            color: None,
            directory_field: None,
            error: None,
            focus: cx.focus_handle(),
            submit: Rc::new(move |app, answers| {
                submit(app, answers.fields.into_iter().next().unwrap_or_default());
                Ok(())
            }),
        };
        self.show_prompt(prompt, window, cx);
    }

    fn show_prompt(&mut self, prompt: Prompt, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&prompt.focus, cx);
        self.menu = None;
        self.prompt = Some(prompt);
        cx.notify();
    }

    pub fn open_group_settings(&mut self, group: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.state.group(group) else {
            return;
        };
        let field = |label: &'static str, text: String| Field {
            label: Some(label.into()),
            text,
            selected: false,
        };
        let settings = &current.settings;
        let cwd = settings
            .cwd
            .as_ref()
            .map(|c| c.display().to_string())
            .unwrap_or_default();
        let prompt = Prompt {
            title: "Group settings".into(),
            fields: vec![
                field("Name", current.name.clone()),
                field("Working directory", cwd),
                field(
                    "Startup command",
                    settings.command.clone().unwrap_or_default(),
                ),
            ],
            // Start on the directory, the usual reason to be here.
            active: 1,
            color: Some(settings.color.clone()),
            directory_field: Some(1),
            error: None,
            focus: cx.focus_handle(),
            submit: Rc::new(move |app, answers| {
                let [name, cwd, command] = <[String; 3]>::try_from(answers.fields)
                    .map_err(|_| "unexpected form".to_string())?;
                if name.is_empty() {
                    return Err("A group needs a name".into());
                }
                // Checked here, on the same machine, to keep the dialog open.
                let settings = GroupSettings {
                    cwd: Some(cwd.into()),
                    command: Some(command),
                    color: answers.color,
                }
                .validated()?;
                app.send(Command::RenameGroup { group, name });
                app.send(Command::SetGroupSettings { group, settings });
                Ok(())
            }),
        };
        self.show_prompt(prompt, window, cx);
    }

    /// Creates a group, optionally moving a workspace into it.
    pub fn prompt_new_group(
        &mut self,
        workspace: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prompt(
            "New group name",
            Some(String::new()),
            window,
            cx,
            move |this, name| {
                if name.is_empty() {
                    return;
                }
                // The daemon assigns the id, so remember what to move into it.
                this.pending_group = workspace.map(|w| (name.clone(), w));
                this.send(Command::NewGroup {
                    name,
                    settings: Default::default(),
                });
            },
        );
    }

    pub fn prompt_rename_workspace(
        &mut self,
        workspace: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self.state.workspace(workspace) else {
            return;
        };
        let current = self.state.workspace_label(current);
        self.open_prompt(
            "Rename workspace",
            Some(current),
            window,
            cx,
            move |this, name| {
                this.send(Command::RenameWorkspace {
                    workspace,
                    name: Some(name),
                })
            },
        );
    }

    pub fn prompt_rename_surface(
        &mut self,
        surface: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self.state.surface(surface).map(|s| s.label()) else {
            return;
        };
        self.open_prompt(
            "Rename tab",
            Some(current),
            window,
            cx,
            move |this, name| {
                this.send(Command::RenameSurface {
                    surface,
                    name: Some(name),
                })
            },
        );
    }

    /// Closes at once if that ends a single terminal, like closing a tab;
    /// otherwise asks first.
    pub fn close_workspace(&mut self, workspace: Id, window: &mut Window, cx: &mut Context<Self>) {
        let single = self.state.workspace(workspace).is_some_and(|ws| {
            let panes = ws.root.panes();
            panes.len() == 1 && panes[0].surfaces.len() == 1
        });
        if single {
            self.send(Command::CloseWorkspace { workspace });
        } else {
            self.confirm_close_workspace(workspace, window, cx);
        }
    }

    pub fn confirm_close_workspace(
        &mut self,
        workspace: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.state.workspace(workspace) else {
            return;
        };
        let count: usize = ws.root.panes().iter().map(|p| p.surfaces.len()).sum();
        let title = format!(
            "Close \u{201c}{}\u{201d} and end its {count} terminal{}?",
            self.state.workspace_label(ws),
            if count == 1 { "" } else { "s" }
        );
        self.open_prompt(title, None, window, cx, move |this, _| {
            this.send(Command::CloseWorkspace { workspace })
        });
    }

    pub fn confirm_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = "Restart the daemon? Programs running in your terminals are interrupted, \
                     as by Ctrl+C. Layout and scrollback are kept.";
        self.open_prompt(title, None, window, cx, |this, _| {
            this.restarting = true;
            this.send(Command::Shutdown);
        });
    }

    pub fn open_workspace_menu(
        &mut self,
        workspace: Id,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.state.workspace(workspace) else {
            return;
        };
        let mut items = vec![
            item("Rename\u{2026}", move |this, window, cx| {
                this.prompt_rename_workspace(workspace, window, cx)
            }),
            item("New tab", move |this, _, _| {
                this.send(Command::NewSurface {
                    workspace: Some(workspace),
                    pane: None,
                    spawn: Spawn::default(),
                })
            }),
        ];
        for group in &self.state.groups {
            if ws.group != Some(group.id) {
                let id = group.id;
                items.push(item(
                    format!("Move to {}", group.name),
                    move |this, _, _| {
                        this.send(Command::MoveWorkspace {
                            workspace,
                            group: Some(id),
                            before: None,
                        })
                    },
                ));
            }
        }
        items.push(item(
            "Move to new group\u{2026}",
            move |this, window, cx| this.prompt_new_group(Some(workspace), window, cx),
        ));
        if ws.group.is_some() {
            items.push(item("Remove from group", move |this, _, _| {
                this.send(Command::MoveWorkspace {
                    workspace,
                    group: None,
                    before: None,
                })
            }));
        }
        items.push(item("Close workspace\u{2026}", move |this, window, cx| {
            this.confirm_close_workspace(workspace, window, cx)
        }));
        self.menu = Some(Menu { position, items });
        cx.notify();
    }

    pub fn open_group_menu(&mut self, group: Id, position: Point<Pixels>, cx: &mut Context<Self>) {
        let items = vec![
            item("New workspace", move |this, _, _| {
                this.new_workspace(Some(group))
            }),
            item("Settings\u{2026}", move |this, window, cx| {
                this.open_group_settings(group, window, cx)
            }),
            item("Rename\u{2026}", move |this, window, cx| {
                let Some(name) = this.state.group(group).map(|g| g.name.clone()) else {
                    return;
                };
                this.open_prompt("Rename group", Some(name), window, cx, move |this, name| {
                    if !name.is_empty() {
                        this.send(Command::RenameGroup { group, name })
                    }
                });
            }),
            item("Delete group (keeps workspaces)", move |this, _, _| {
                this.send(Command::DeleteGroup { group })
            }),
        ];
        self.menu = Some(Menu { position, items });
        cx.notify();
    }

    pub fn open_tab_menu(&mut self, surface: Id, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(tab) = self.state.surface(surface) else {
            return;
        };
        let mut items = vec![item("Rename\u{2026}", move |this, window, cx| {
            this.prompt_rename_surface(surface, window, cx)
        })];
        if tab.name.is_some() {
            items.push(item("Use automatic name", move |this, _, _| {
                this.send(Command::RenameSurface {
                    surface,
                    name: None,
                })
            }));
        }
        items.push(item("Close tab", move |this, _, _| {
            this.send(Command::CloseSurface { surface })
        }));
        self.menu = Some(Menu { position, items });
        cx.notify();
    }

    pub fn render_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.theme();
        let menu = self.menu.as_ref()?;
        let rows: Vec<_> = menu
            .items
            .iter()
            .enumerate()
            .map(|(index, (label, choose))| {
                let choose = choose.clone();
                div()
                    .id(("menu-item", index))
                    .px_3()
                    .py_1()
                    .cursor_pointer()
                    .hover(|s| s.bg(color(colors.selected)))
                    .child(label.clone())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.menu = None;
                        choose(this, window, cx);
                        this.restore_focus(window, cx);
                        cx.notify();
                    }))
            })
            .collect();
        let list = div()
            .occlude()
            .min_w(px(180.))
            .py_1()
            .bg(color(colors.panel))
            .border_1()
            .border_color(color(colors.border))
            .rounded_md()
            .shadow_lg()
            .children(rows)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        Some(
            deferred(
                anchored()
                    .position(menu.position)
                    .snap_to_window()
                    .child(list),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn close_prompt(&mut self, accept: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut prompt) = self.prompt.take()
            && accept
        {
            let answers = Answers {
                fields: prompt
                    .fields
                    .iter()
                    .map(|f| f.text.trim().to_string())
                    .collect(),
                color: prompt.color.clone().flatten(),
            };
            if let Err(error) = (prompt.submit)(self, answers) {
                prompt.error = Some(error.into());
                self.prompt = Some(prompt);
                cx.notify();
                return;
            }
        }
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn prompt_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let key = &event.keystroke;
        match key.key.as_str() {
            "enter" => return self.close_prompt(true, window, cx),
            "escape" => return self.close_prompt(false, window, cx),
            _ => {}
        }
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        let count = prompt.fields.len();
        if key.key == "tab" && count > 0 {
            let step = if key.modifiers.shift { count - 1 } else { 1 };
            prompt.active = (prompt.active + step) % count;
            cx.notify();
            return;
        }
        let Some(field) = prompt.fields.get_mut(prompt.active) else {
            return;
        };
        field.key(event, cx);
        prompt.error = None;
        cx.notify();
    }

    fn render_field(
        &self,
        prompt: &Prompt,
        index: usize,
        field: &Field,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme();
        let active = index == prompt.active;
        let cursor = if active { "\u{258f}" } else { "" };
        let input = div()
            .id(("prompt-field", index))
            .flex_1()
            .min_w_0()
            .min_h(px(30.))
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(color(if active { colors.accent } else { colors.border }))
            .bg(color(colors.chrome))
            .cursor_text()
            .child(
                div()
                    .when(field.selected, |d| d.bg(color(colors.selected)))
                    .child(SharedString::from(format!("{}{cursor}", field.text))),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(prompt) = &mut this.prompt {
                    prompt.active = index;
                    cx.notify();
                }
            }));
        let directory = prompt.directory_field == Some(index);
        let browse = directory.then(|| {
            button("browse-directory", "Browse\u{2026}", cx)
                .flex_none()
                .on_click(cx.listener(move |this, _, _, cx| this.browse_directory(index, cx)))
        });
        let fill = directory.then(|| {
            div().flex().child(
                button("use-directory", "Use the current terminal's directory", cx)
                    .text_size(px(11.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let cwd = this
                            .state
                            .focused_surface()
                            .and_then(|id| this.state.surface(id))
                            .map(|s| s.cwd.display().to_string());
                        if let (Some(cwd), Some(prompt)) = (cwd, &mut this.prompt)
                            && let Some(field) = prompt.fields.get_mut(index)
                        {
                            field.fill(cwd);
                            prompt.active = index;
                            prompt.error = None;
                            cx.notify();
                        }
                    })),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .children(
                field
                    .label
                    .clone()
                    .map(|label| div().text_color(color(colors.muted)).child(label)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(input)
                    .children(browse),
            )
            .children(fill)
            .into_any_element()
    }

    /// Fills a field of the open dialog from the system's folder picker.
    fn browse_directory(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(prompt) = &self.prompt else {
            return;
        };
        // Identifies this dialog, which may be gone by the time one is picked.
        let dialog = prompt.focus.clone();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = match picked.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => Ok(path),
                    None => return,
                },
                // Cancelled.
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => Err(error),
            };
            this.update(cx, |this, cx| {
                let Some(prompt) = this.prompt.as_mut().filter(|p| p.focus == dialog) else {
                    return;
                };
                match result {
                    Ok(path) => {
                        if let Some(field) = prompt.fields.get_mut(index) {
                            field.fill(path.display().to_string());
                            prompt.active = index;
                            prompt.error = None;
                        }
                    }
                    Err(error) => {
                        prompt.error =
                            Some(format!("Cannot open the folder picker: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_swatches(&self, chosen: &Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let choices = std::iter::once(None).chain(SWATCHES.iter().map(|&c| Some(c)));
        let swatches = choices.enumerate().map(|(index, tint)| {
            let value = tint.map(|t| format!("#{t:06x}"));
            let picked = chosen.as_deref().map(str::to_ascii_lowercase) == value;
            div()
                .id(("swatch", index))
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded_full()
                .border_2()
                .border_color(color(if picked { colors.text } else { colors.panel }))
                .cursor_pointer()
                .map(|d| match tint {
                    Some(tint) => d.child(div().size(px(14.)).rounded_full().bg(color(tint))),
                    None => d.text_color(color(colors.muted)).child("\u{2205}"),
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(prompt) = &mut this.prompt {
                        prompt.color = Some(value.clone());
                        cx.notify();
                    }
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_color(color(colors.muted)).child("Colour"))
            .child(div().flex().gap_1().children(swatches))
            .into_any_element()
    }

    pub fn render_prompt(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.theme();
        // Taken out so that its parts can be rendered with `&self`.
        let prompt = self.prompt.take()?;
        let fields: Vec<_> = prompt
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| self.render_field(&prompt, index, field, cx))
            .collect();
        let swatches = prompt
            .color
            .as_ref()
            .map(|chosen| self.render_swatches(chosen, cx));
        let dialog = div()
            .occlude()
            .track_focus(&prompt.focus)
            .key_context("Prompt")
            .on_key_down(cx.listener(Self::prompt_key))
            .w(px(420.))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(color(colors.panel))
            .border_1()
            .border_color(color(colors.border))
            .rounded_lg()
            .shadow_lg()
            .child(prompt.title.clone())
            .children(fields)
            .children(swatches)
            .children(
                prompt
                    .error
                    .clone()
                    .map(|error| div().text_color(color(colors.danger)).child(error)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button("prompt-cancel", "Cancel (Esc)", cx).on_click(
                        cx.listener(|this, _, window, cx| this.close_prompt(false, window, cx)),
                    ))
                    .child(
                        button("prompt-accept", "OK (Enter)", cx)
                            .text_color(color(colors.accent))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_prompt(true, window, cx)
                            })),
                    ),
            );
        self.prompt = Some(prompt);
        Some(
            deferred(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_start()
                    .justify_center()
                    .pt(px(90.))
                    .bg(gpui::black().opacity(0.4))
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if let Some(prompt) = &this.prompt {
                                window.focus(&prompt.focus.clone(), cx);
                                window.prevent_default();
                            }
                        }),
                    )
                    .child(dialog),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    pub fn render_notifications(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme();
        let rows: Vec<_> = self
            .state
            .notifications
            .iter()
            .rev()
            .map(|n| {
                let surface = n.surface;
                let workspace = self
                    .state
                    .workspace(n.workspace)
                    .map(|w| self.state.workspace_label(w))
                    .unwrap_or_default();
                div()
                    .id(("notification", n.id as usize))
                    .flex()
                    .flex_col()
                    .px_3()
                    .py_1p5()
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(color(colors.border))
                    .border_l_2()
                    .when(n.unread, |d| d.bg(color(colors.hover)))
                    .hover(|s| s.bg(color(colors.selected)))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .when(n.unread, |d| d.text_color(color(colors.accent)))
                                    .child(SharedString::from(n.title.clone())),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(color(colors.muted))
                                    .child(SharedString::from(age(n.time))),
                            ),
                    )
                    .children(
                        n.subtitle
                            .clone()
                            .map(|s| div().child(SharedString::from(s))),
                    )
                    .child(div().child(SharedString::from(n.body.clone())))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(color(colors.muted))
                            .child(SharedString::from(workspace)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus_surface(surface, window, cx)
                    }))
            })
            .collect();
        let empty = rows.is_empty();
        div()
            .flex_none()
            .w(px(300.))
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(color(colors.border))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .h(px(34.))
                    .border_b_1()
                    .border_color(color(colors.border))
                    .child("Notifications")
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(button("clear-notifications", "Clear", cx).on_click(
                                cx.listener(|this, _, _, _| this.send(Command::ClearNotifications)),
                            ))
                            .child(button("close-notifications", "\u{00d7}", cx).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.notifications_open = false;
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .id("notification-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(empty, |d| {
                        d.p_3().text_color(color(colors.muted)).child("Nothing yet")
                    })
                    .children(rows),
            )
            .into_any_element()
    }
}

# lmux

A terminal multiplexer for Linux, macOS and Windows, modelled on [cmux](https://github.com/manaflow-ai/cmux)
and built with [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui).

- **Sessions persist.** Terminals belong to a background daemon, so closing the
  window leaves them running. After a daemon restart or reboot, layout, working
  directories and scrollback come back.
- **Grouping.** Collapsible groups of workspaces, each with split panes and tabs.
- **Scriptable.** The `lmux` CLI creates terminals, types into them, reads their
  screens and more.
- **Notifications.** Panes and workspaces light up when a program wants attention.

## Platforms

Linux is the primary platform. macOS and Windows builds are **experimental**:

| | macOS | Windows |
|---|---|---|
| Listening ports in the sidebar | No | No |
| Desktop notifications | Yes | No |
| Working directory tracking | Yes | Not in PowerShell |
| Save on logout | Yes | Periodic saves only |

On macOS, Cmd+C, V, N, T, W, D and zoom work in addition to the keys below.
Release builds are not notarised, so macOS blocks them until allowed under
Privacy & Security.

## Install from source (Linux)

`rustup` is needed (the toolchain is pinned in `rust-toolchain.toml`) and the
usual GPUI system libraries: Vulkan, Wayland and/or X11, xkbcommon, fontconfig.

```sh
cargo build --release
install -Dm755 -t ~/.local/bin target/release/{lmux,lmuxd,lmux-app}
install -Dm644 -t ~/.local/share/applications dist/lmux.desktop
install -Dm644 -t ~/.local/share/icons/hicolor/scalable/apps dist/lmux.svg
```

Keep the three binaries in the same directory. Then run `lmux`. The daemon
starts by itself and keeps running after the window closes, so after upgrading,
restart it: use the banner in the app, or `lmux shutdown`. This interrupts
running programs, as Ctrl+C does (see Updates); layout and scrollback are
restored.

### AppImage

Download `linuxdeploy-x86_64.AppImage` from the
[linuxdeploy releases](https://github.com/linuxdeploy/linuxdeploy/releases), make
it executable, then:

```sh
LINUXDEPLOY=~/Downloads/linuxdeploy-x86_64.AppImage sh dist/appimage.sh
```

The result is `target/appimage/lmux-<version>-x86_64.AppImage`. linuxdeploy may
fetch its output plugin while running.

Running the file opens the app, and arguments go to the CLI
(`./lmux-*.AppImage tree`). The daemon has to outlive the image's mount, so it
and the CLI are copied to `~/.local/share/lmux/bin` before it starts.

An AppImage only runs on systems whose glibc is at least as new as the build
machine's. To share it, build on the oldest distribution you want to support
(for example in an Ubuntu 24.04 container or CI runner).

## Updates

Release builds check GitHub at startup and every six hours; use **Settings** →
**Updates** to check now. **Update and restart** downloads the new
package, verifies its checksum and replaces the AppImage, macOS app or Windows
programs. Your terminals keep running. If the daemon protocol changed, the app
then offers to restart the daemon. That presses Ctrl+C in every terminal that is
running a program, twice, and waits up to five seconds for it to finish. Claude
Code, for one, exits and prints its resume command, which is saved with the
scrollback. Programs that do not quit are ended.

Copies built from source are only told about new releases. Downloads are not
signed: anyone who can publish a release in this repository can ship an update.
Turn off **Check automatically** in the settings to stop automatic checks.

## Concepts

```
group ─ workspace ─ pane (split) ─ terminal (tab)
```

Middle-click a tab or sidebar entry to close it. The `+` on a group or on
"Ungrouped" opens a terminal there. Right-click a workspace or group for its menu. Drag workspaces onto a group, onto
another workspace (to reorder), or onto "Ungrouped". Double-click a workspace or
tab to rename it. Drag dividers to resize.

Name a tab by double-clicking it, pressing F2 or from its right-click menu, or
with `--name` when creating it and `lmux rename NAME -s ID` afterwards. An empty
name restores the automatic title.

## Rearranging terminals

Drag a tab, or a sidebar entry, over the terminal area. A highlight shows where
it will land:

| Drop on | Result |
|---|---|
| The middle of a pane | Joins it as a tab |
| One side of a pane | Splits that pane only |
| The outer edge of the whole area | Spans all panes, e.g. below two side by side |

To drag a sidebar entry onto another, select the destination first. Dragging a
tab onto "Ungrouped" or a group header gives it an entry of its own; onto an
entry, it joins that entry. Programs keep running throughout. The CLI
equivalent:

```sh
lmux move-terminal -s 5 --to 2 --side down          # under terminal 2
lmux move-terminal -s 5 --to 2 --side down --full   # under its whole layout
lmux move-terminal -s 5 --to 2                      # a tab beside it
lmux move-terminal -s 5 --detach                    # its own sidebar entry
```

## Group settings

Right-click a group and choose **Settings…** (**Browse…** picks the working
directory), or use the CLI:

```sh
lmux new-group api --cwd ~/code/api --color '#8fcf7a'
lmux set-group api --command 'source .venv/bin/activate'
lmux set-group api              # show the settings
lmux set-group api --cwd ''     # clear one
```

New workspaces, tabs and splits in the group start in its working directory and
run its startup command. `--cwd` and `--command` on an individual terminal take
precedence. Terminals that are already open are not changed, and the startup
command is not re-run when sessions are restored.

Each terminal has a scrollbar once it has output to scroll back through. Drag
its thumb, or press elsewhere on the bar to jump there.

## Keys

| Keys | Action |
|---|---|
| Ctrl+Shift+N / G | New workspace / group |
| Ctrl+Shift+R / Q | Rename / close workspace |
| Ctrl+PageUp / PageDown | Previous / next workspace |
| Ctrl+Alt+1…9 | Go to workspace |
| Ctrl+Shift+T / W | New / close tab |
| Ctrl+Tab, Ctrl+Shift+Tab | Next / previous tab |
| F2 | Rename tab |
| Ctrl+Shift+D / E | Split right / down |
| Ctrl+Alt+arrows | Focus pane |
| Ctrl+Shift+B / I | Toggle sidebar / notifications |
| Ctrl+Shift+U | Jump to latest unread |
| Ctrl+Shift+C / V | Copy / paste |
| Shift+PageUp / PageDown / Home / End | Scroll |
| Ctrl+Shift+K | Clear scrollback |
| Ctrl+= / - / 0 | Font size |

Ctrl+click opens a link. Shift bypasses a program's mouse capture. F2 and the
Ctrl shortcuts above are not passed to programs in the terminal.

## CLI

```sh
# Create things. Each prints the new id.
id=$(lmux new-terminal --command 'npm run dev' --background)  # ungrouped
lmux new-terminal --group work --name server                   # in a group
lmux new-tab --workspace api                                   # tab in a workspace
lmux new-split right --command htop
lmux new-workspace api --group work --cwd ~/code/api

# Drive a terminal.
lmux send -s "$id" 'echo hello' --enter
lmux send-key -s "$id" ctrl+c
lmux read-screen -s "$id" --lines 20
lmux focus "$id"
lmux close -s "$id"

# Organise.
lmux tree                       # add --json for scripts
lmux move-workspace api --group backend
lmux rename-workspace 'API server' -w api

# Report from scripts and agents.
lmux notify --title Build --body 'finished'
lmux set-status tests passing --color '#8fcf7a'
lmux set-progress 0.4 --label compiling
lmux log 'deployed' --level success
```

`read-screen` prints the other terminal's contents where you run it; nothing is
typed there.

Inside an lmux terminal, commands default to that terminal and its workspace
(`LMUX_SURFACE_ID`, `LMUX_WORKSPACE_ID`); elsewhere, to whatever is focused. Pass
`-s` when you mean another terminal. `lmux help` lists everything.

Programs can also notify with the OSC 9, 777 or 99 escape sequences.

lmux understands OSC 7501, the program status protocol, so build runners and
coding agents can say what they are doing, even over SSH:

```sh
printf '\e]7501;state=working:app=build:progress=40\e\\'
printf '\e]7501;state=blocked:kind=permission:msg=%s\e\\' "$(printf 'Approve deploy' | base64)"
printf '\e]7501;state=done:app=build\e\\'
```

Each record shows in the workspace's status list (and progress bar, with
`progress=0-100`). A new `blocked`, `done` or `error` raises a notification.
`working` and `blocked` records end at the next shell prompt (OSC 133;A), and
`state=clear` removes records. Queries (`OSC 7501 ; ?`) are answered. Turn it
all off under **Settings** → **Notifications** (`program_status = false`); lmux
then ignores the reports and does not answer queries.

Also understood: OSC 7 (the shell's working directory, for local paths), OSC 9;4
(progress), OSC 0/2 (titles), OSC 8 (hyperlinks) and OSC 52 (copy to clipboard).

Every notification pops up inside lmux. The pop-up waits while the window is in
the background, and the window title counts what is unread. Set how long pop-ups
stay under **Settings** → **Notifications** (8 seconds by default). A system
notification is raised too if you are not viewing that terminal (turn this off
with `desktop_notifications`). To raise one regardless:

```sh
lmux notify --system --title Build --body 'finished'
```

System notifications use `notify-send` on Linux and are not available on Windows.

### Restoring programs

Running programs cannot survive a daemon restart, but a terminal can be told what
to run when it is restored:

```sh
lmux set-resume 'claude --continue'
lmux set-resume --clear
```

### Claude Code notifications

In `~/.claude/settings.json`:

```json
{
  "hooks": {
    "Notification": [
      { "hooks": [{ "type": "command", "command": "lmux notify -t 'Claude Code' -b 'Needs your attention'" }] }
    ],
    "Stop": [
      { "hooks": [{ "type": "command", "command": "lmux notify -t 'Claude Code' -b 'Finished'" }] }
    ]
  }
}
```

## Configuration

**Settings**, at the bottom of the sidebar (Ctrl+,), covers everything below and
applies changes at once; terminal settings affect terminals opened from then on.
It saves to `~/.config/lmux/config.toml`, all optional:

```toml
font_family = "JetBrainsMono Nerd Font"  # default: the system's monospace
theme = "nord"               # default: the built-in theme, "default"
font_size = 14.0
scrollback_lines = 10000
history_megabytes = 4         # raw output saved per terminal
shell = "/usr/bin/zsh"        # default: $SHELL
desktop_notifications = true  # uses notify-send
notification_seconds = 8      # pop-ups inside lmux; 0 keeps them until dismissed
osc_notifications = true      # OSC 9, 777 and 99 pop-ups
osc_cwd = true                # OSC 7 working directory
osc_progress = true           # OSC 9;4 progress bars
program_status = true         # act on OSC 7501 status reports from programs
check_for_updates = true      # release builds ask GitHub for new versions
```

Icons your font lacks, as used by many prompts, come from any installed Nerd
Font.

If you edit the file by hand, restart lmux and its daemon to apply it.

## Themes

The theme picker in **Settings → Appearance** lists the built-in theme and every
file in `~/.config/lmux/themes`. A theme file names the colours it wants; the
rest keep the built-in values:

```toml
# ~/.config/lmux/themes/nord.toml
foreground = "#d8dee9"
background = "#2e3440"
cursor = "#d08770"
selection = "#434c5e"

# The window itself.
chrome = "#2e3440"
panel = "#3b4252"
border = "#4c566a"
text = "#d8dee9"
muted = "#616e88"
accent = "#88c0d0"

# Last, as a TOML table runs to the end of the file: the sixteen colours
# programs pick from, black through bright_white.
[ansi]
black = "#3b4252"
red = "#bf616a"
green = "#a3be8c"
yellow = "#ebcb8b"
blue = "#8fbcbb"
magenta = "#b48ead"
cyan = "#88c0d0"
white = "#e5e9f0"
```

Colours are `#rrggbb`, or a number such as `0x88c0d0`. `chrome`, `panel`,
`hover`, `selected`, `border`, `text`, `muted`, `accent`, `warning`, `danger`
and `ok` colour the interface; `foreground`, `background`, `cursor`,
`selection` and `[ansi]` colour the terminals. A file that does not parse, such
as one with keys written after `[ansi]`, is reported in the settings dialog and
lmux carries on with the built-in theme.

Terminals opened after a theme change use it; those already open keep theirs.

## Files and security

| Path | Contents |
|---|---|
| `$XDG_RUNTIME_DIR/lmux/lmux.sock` | Control socket |
| `~/.config/lmux/themes/` | Your themes, one file each |
| `~/.local/share/lmux/state.json` | Layout |
| `~/.local/share/lmux/sessions/` | Terminal output |
| `~/.local/share/lmux/lmuxd.log` | Daemon errors |

macOS uses `/tmp/lmux-<uid>/lmux.sock` for the socket. Windows keeps the socket
and data in `%LOCALAPPDATA%\lmux` and the config in `%APPDATA%\lmux`.

Anything running as your user can control lmux through the socket; other users
cannot. Saved output is **unencrypted** and includes anything printed to the
terminal, secrets too. `lmux clear-history` erases a terminal's copy, and closing
a terminal deletes it. `LMUX_SOCKET_PATH`, `LMUX_DATA_DIR` and `LMUX_CONFIG`
override the locations.

## Architecture

| Crate | Role |
|---|---|
| `lmux-core` | Session model, protocol, client |
| `lmux-daemon` | `lmuxd`: PTYs, headless emulators, persistence |
| `lmux-cli` | `lmux` |
| `lmux-app` | The GPUI window |

The socket speaks newline-delimited JSON, so other tools can use it directly:

```json
{"id":1,"method":"send_text","params":{"surface":3,"text":"ls\n"}}
```

See `crates/lmux-core/src/protocol.rs` for all methods. Run the tests with
`cargo test`; they start isolated daemons with real shells.

GPUI is pinned to a Zed commit in `Cargo.toml`.

## Releasing

CI checks every pull request on Linux, macOS and Windows. **Every merge into
`main` publishes a release** (documentation-only changes excepted) with an
AppImage, a macOS app (Apple silicon), a Windows zip and checksums. Versions are
`<major>.<minor>.<build number>`, with the first two taken from `Cargo.toml`,
and tagged `release-<version>`. Nothing needs to be run by hand.

If a change alters the daemon protocol, raise `VERSION` in
`crates/lmux-core/src/protocol.rs`, so updated apps ask to restart older daemons.

## Not (yet) ported from cmux

In-app browser, SSH workspaces, command palette, search in scrollback, pull
request status, Ghostty theme import, automatic agent session resume, the kitty
keyboard protocol and inline images.

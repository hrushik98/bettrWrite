# bettrWrite

Select text in any Linux app, press a hotkey, and AI fixes, shortens, translates or explains it, right where it is.

![Selecting text, fixing it with a hotkey, and picking another action from the menu](docs/demo.gif)

- **Works in any app** where you can select and paste text, on X11 and Wayland.
- **Bring your own AI:** DeepSeek, OpenAI, anything with an OpenAI-compatible API, or a local model through Ollama.
- **Careful with your work:** if you switch windows or change the selection while it works, nothing is replaced and the result waits on your clipboard. What you had copied is put back afterwards.
- **Undo** brings your original text back, even in apps without an undo of their own.
- **One small Rust program.** No Electron, no Python, no browser extension.

## Install

Download the `.deb` from the [latest release](https://github.com/hrushik98/bettrWrite/releases/latest), then:

```bash
sudo apt install ./bettrwrite_*.deb
bettrwrite setup
```

Or build it with [Rust](https://rustup.rs) 1.92 or later:

```bash
git clone https://github.com/hrushik98/bettrWrite.git
cd bettrWrite
cargo install --locked --path .
~/.cargo/bin/bettrwrite setup
```

`setup` asks for your provider and API key, then starts bettrWrite now and at every login. On Wayland, see [Wayland](#wayland).

**Coming from the old bash version?** `setup` imports your key and shortcuts and turns the old hotkeys off. The main hotkey moves from Ctrl+E to Ctrl+Alt+E, because Ctrl+E clashed with other apps.

## Use

Select some text, then press:

| Hotkey | What it does |
|---|---|
| **Ctrl+Alt+E** | Fix grammar and spelling |
| **Ctrl+Alt+Q** | Quick fix: faster, but misses more |
| **Ctrl+Alt+Space** | Menu with all actions, or type your own instruction |
| **Ctrl+Alt+Z** | Undo the last replacement (within 10 minutes) |

The menu also has *shorten*, *make formal*, *translate* and *explain*. Keep the text selected until it is replaced.

**In terminals**, the result is pasted at the cursor, because terminals can't replace selected text. Results with line breaks are only copied to your clipboard, since pasting them could run commands.

## Settings

Everything is in `~/.config/bettrwrite/config.toml`, with comments. Changes apply to the next key press. After changing a hotkey, run `bettrwrite setup --yes`.

```toml
[general]
provider = "deepseek"
# Tried in order when that one can't be reached. Your text is sent to them too.
fallback = ["ollama"]
mode = "careful"        # or "fast"
preview = true          # show the changes and ask before replacing
dictionary = ["bettrWrite", "Cynchrony"]   # never change these

# Add your own action
[[actions]]
id = "friendly"
name = "Make it friendlier"
prompt = "Rewrite the text so it sounds warm and friendly. Keep it about as long."
hotkey = "ctrl+alt+g"
```

An action can also set its own `provider`, `mode` and `preview`, or `output = "show"` to read the answer in a window.

## Wayland

Wayland doesn't let apps listen for hotkeys, so you add them in your desktop's settings. The commands are `bettrwrite run fix`, `bettrwrite menu` and `bettrwrite undo`.

Install `wl-clipboard`, plus `wtype` on Sway and Hyprland or `ydotool` on GNOME and KDE.

<details>
<summary><b>GNOME</b></summary>

Settings → Keyboard → View and Customize Shortcuts → Custom Shortcuts. Add one shortcut per command. Then [allow ydotool to press keys](#ydotool).
</details>

<details>
<summary><b>KDE Plasma</b></summary>

System Settings → Keyboard → Shortcuts → Add New → Command or Script. Add one per command and assign the keys. Then [allow ydotool to press keys](#ydotool).
</details>

<details>
<summary><b>Sway</b></summary>

In `~/.config/sway/config`:

```
bindsym Ctrl+Alt+e exec bettrwrite run fix
bindsym Ctrl+Alt+space exec bettrwrite menu
bindsym Ctrl+Alt+z exec bettrwrite undo
```
</details>

<details>
<summary><b>Hyprland</b></summary>

In `~/.config/hypr/hyprland.lua` (0.55 or later):

```lua
hl.bind("CTRL + ALT + E", hl.dsp.exec_cmd("bettrwrite run fix"))
hl.bind("CTRL + ALT + SPACE", hl.dsp.exec_cmd("bettrwrite menu"))
hl.bind("CTRL + ALT + Z", hl.dsp.exec_cmd("bettrwrite undo"))
```

In `hyprland.conf` for older versions: `bind = CTRL ALT, E, exec, bettrwrite run fix`
</details>

#### ydotool

GNOME and KDE only accept key presses from a virtual keyboard device. This gives your user access to it, which also means any program you run can press keys:

```bash
echo 'KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"' | sudo tee /etc/udev/rules.d/60-uinput.rules
```

Restart afterwards. With ydotool 1.0 or later, also run `systemctl --user enable --now ydotool`.

**Tested on:** X11 with XFCE, Sway, and GNOME's compositor. KDE and Hyprland should work but haven't been tested. GNOME and KDE don't reveal the active window, so there bettrWrite only notices when the selection changes, not when you switch windows.

## Privacy

The text you select is sent to the provider you chose, and to those in `fallback` if you add any. For text that must stay on your computer, use Ollama. API keys are stored in `config.toml`, which only your user can read. The last replaced text is kept in memory-backed storage for undo, until you log out.

## If something doesn't work

- Errors appear as a notification and in `~/.local/state/bettrwrite/error.log`.
- `bettrwrite setup --check --yes` tests your provider and key.
- "The hotkey ... doesn't work" means another program uses it. Pick another one in `config.toml`.

## Uninstall

```bash
bettrwrite uninstall           # add --purge to delete your settings too
sudo apt remove bettrwrite
```

## Develop

```bash
cargo test
```

The desktop tests run on private virtual displays and need `xvfb xfwm4 zenity xclip xdotool dbus-daemon`, plus `sway wl-clipboard wtype` for Wayland. Missing tools mean skipped tests.

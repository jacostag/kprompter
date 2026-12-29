# Keybindings & Remote Control

## Overlay Shortcuts

| Shortcut | Action |
| --- | --- |
| `Space` | Play / Pause |
| `Left` / `Right` | Rewind / Forward 3 lines |
| `PageUp` / `PageDown` | Rewind / Forward 6 lines |
| `Up` / `Down` | Adjust manual scroll speed (±10 WPM) |
| `[` / `]` | Jump to Previous / Next Markdown heading |
| `1`–`9` | Jump directly to Markdown heading 1–9 |
| `R` / `Home` | Restart from top with countdown |
| `C` | Toggle click-through mode |
| `S` | Open Settings |
| `Esc` | Hide overlay |
| `Ctrl+Q` | Quit Kprompter |

## System Tray

| Action | Behavior |
| --- | --- |
| **Left-click** | Show / Hide overlay |
| **Middle-click** | Open Settings |

## Command-Line Flags

| Flag | Description |
| --- | --- |
| `kprompter <script.md>` | Open a Markdown script file (`-` reads from stdin) |
| `--settings` (alias `--setup`) | Open the Settings window on launch |
| `--voice` | Start with Voice Sync enabled (when a speech model is installed) |
| `--shell <layer\|toplevel>` | Override Wayland shell mode |
| `--wpm <40..320>` | Override manual scroll speed |
| `--webcam <off\|underlay\|pip\|detached>` | Override webcam mode |

## Remote Control CLI (`kprompter ctl`)

Bind any of these in **KDE System Settings → Keyboard → Shortcuts**, a Stream Deck, or foot-pedal scripts. They talk to the running Kprompter instance over D-Bus.

| Command | Action |
| --- | --- |
| `kprompter ctl play` | Start or resume playback |
| `kprompter ctl pause` | Pause playback |
| `kprompter ctl toggle-play` | Toggle Play / Pause |
| `kprompter ctl reset` | Reset to the top of the script |
| `kprompter ctl toggle-clickthrough` | Toggle pointer click-through mode |
| `kprompter ctl toggle-overlay` | Show / Hide the overlay |
| `kprompter ctl toggle-webcam` | Toggle webcam visibility/mode |
| `kprompter ctl webcam <off\|underlay\|pip\|detached>` | Set webcam mode |
| `kprompter ctl speed <delta>` | Adjust manual WPM by a signed value (e.g. `10` or `-10`) |
| `kprompter ctl jump-heading <index>` | Jump to a 1-based Markdown heading |
| `kprompter ctl next-heading` | Jump to the next heading |
| `kprompter ctl prev-heading` | Jump to the previous heading |
| `kprompter ctl load <path>` | Load a Markdown script file |
| `kprompter ctl status` | Print current runtime status |

## Speech Model Commands (`kprompter models`)

| Command | Action |
| --- | --- |
| `kprompter models list` | List available models and install status |
| `kprompter models download <id> [--url <https://...>] [--arch <arch>] [--sha256 <hex>]` | Download and verify a built-in, custom, or overridden model (e.g. `silero-vad`, `zipformer-en-int8`, `tinyasr-en-es-it-pt`) |
| `kprompter models verify [id]` | Verify SHA-256 checksums for one or all installed models |
| `kprompter models remove <id>` | Remove an installed model from the local cache |

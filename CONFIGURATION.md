# Configuration

Kprompter saves settings in a plain TOML file:

- **Config file:** `~/.config/kprompter/config.toml` (or `$XDG_CONFIG_HOME/kprompter/config.toml`)
- **Speech models:** `~/.local/share/kprompter/models` (or `$XDG_DATA_HOME/kprompter/models`)

If the file is missing, Kprompter uses defaults. If the file has a syntax error, Kprompter falls back to defaults and prints a warning instead of crashing.

## Top-Level Options

| Key | Default | Values / Notes |
| --- | --- | --- |
| `shell_mode` | `"layer_shell"` | `"layer_shell"` or `"xdg_toplevel"` |
| `overlay_interactive_default` | `true` | Start accepting pointer clicks instead of click-through |
| `pinned_output` | *(unset)* | Optional Wayland monitor name |
| `theme` | `"dark_translucent"` | `"dark_translucent"`, `"light"`, `"chroma_green"`, `"chroma_blue"` |
| `background_opacity` | `0.80` | `0.0` to `1.0` |
| `reading_line_ratio` | `0.28` | Vertical position of the reading guide (`0.0` top – `1.0` bottom) |
| `frosted_blur` | `true` | Enables KDE Plasma 6 KWin frosted blur behind the overlay |
| `blockquotes_are_cues` | `false` | Treat Markdown blockquotes as stage cues |
| `mirror_horizontal` | `false` | Flip script horizontally (for beamsplitter glass) |
| `mirror_vertical` | `false` | Flip script vertically |
| `eyeline_guide` | `false` | Show subtle reading guide |
| `reading_max_width_px` | `0` | `0` uses the full overlay width |
| `text_color`, `heading_color`, `subheading_color`, `bold_color`, `italic_color`, `bold_italic_color` | *(unset)* | Optional `[R, G, B]` overrides (`0`–`255`) |

## Sections

### `[geometry]`
| Key | Default |
| --- | --- |
| `width` | `820` |
| `height` | `300` |
| `top_margin` | `8` |
| `horizontal_offset` | `0` |

### `[font]`
| Key | Default |
| --- | --- |
| `family` | `"Sans"` |
| `base_size_px` | `34.0` |
| `line_height` | `1.45` |
| `padding_x` | `32.0` |

### `[playback]`
| Key | Default | Notes |
| --- | --- | --- |
| `manual_wpm` | `140` | Clamped to `40`–`320` on CLI overrides |
| `countdown_enabled` | `true` | Show red countdown on start/restart |
| `countdown_after_pause` | `false` | Also show countdown when resuming from a pause |
| `countdown_seconds` | `3` | Countdown duration |
| `countdown_flash` | `true` | Flash on countdown end |
| `show_progress_eta` | `true` | Show script progress / ETA |

### `[audio]`
| Key | Default |
| --- | --- |
| `source_node` | *(unset — system default mic)* |
| `muted` | `false` |

### `[speech]`
| Key | Default | Values / Notes |
| --- | --- | --- |
| `active_model` | `"zipformer-en-int8"` | Installed model ID from `kprompter models list` |
| `language` | `"english"` | `"english"`, `"spanish"`, `"multilingual"` |
| `asr_threads` | `2` | CPU threads for offline speech recognition |
| `vad_silence_ms` | `300` | Silence duration before Voice Sync pauses |
| `hotwords_enabled` | `true` | Bias recognition toward words in your script |
| `custom_models` | `[]` | Array of `{ id, display_name, url, architecture, language, sha256 }` entries to add custom models or override built-in HTTPS URLs (`architecture`: `"online_transducer"`, `"offline_transducer"`, `"offline_whisper"`, `"offline_moonshine"`, `"tinyasr"`) |

### `[webcam]`
| Key | Default | Values / Notes |
| --- | --- | --- |
| `mode` | `"off"` | `"off"`, `"underlay"`, `"pip"`, `"detached"` |
| `source_node` | *(unset — system default camera)* | PipeWire camera node |
| `width` / `height` / `fps` | `1280` / `720` / `30` | Requested capture format |
| `mirror_self_view` | `true` | Mirror the preview horizontally |
| `dim_opacity` | `0.40` | Background dimming for **Underlay** mode |
| `blur_strength` | `0.25` | Soft blur for **Underlay** mode |
| `pip_side` | `"right"` | `"left"` or `"right"` |
| `pip_scale` | `0.30` | Width ratio for **Docked PiP** mode |

### `[shortcuts]`
| Key | Default |
| --- | --- |
| `enabled` | `true` |

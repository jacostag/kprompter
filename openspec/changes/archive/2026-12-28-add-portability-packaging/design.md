# Design

## Context

Kprompter's release workflow (`.github/workflows/release.yml`) currently runs `test` -> `build-tarball` -> `package-deb` / `package-rpm` (via `nfpm.yaml`) / `package-arch-bin` (inline heredoc `PKGBUILD`), plus `package-arch-source` (inline heredoc `PKGBUILD`), converging on `release`. Runtime relies on host Wayland (`zwlr_layer_shell_v1`), PipeWire, `libxkbcommon`, Vulkan (`libvulkan1`), D-Bus (`zbus` + `ksni` tray), and XDG portals (`ashpd`). `sherpa-onnx` v2.0.4 is statically linked at build time. See `proposal.md` for motivation and scope boundaries.

## Goals / Non-Goals

**Goals:**
- Reuse `pkg-tarball` across AppImage, Flatpak, and Snap to avoid 3x redundant Rust release builds.
- Keep packaging templates committed in the repository (`packaging/` and `flake.nix`) as the single source of truth for CI.
- Gate `Publish GitHub Release` on every new job so `SHA256SUMS.txt` stays atomic and complete.

**Non-Goals:**
- External registry authentication, bots, or store publishing.
- Multi-architecture (`aarch64`) builds.
- Runtime Rust code changes or modifying existing `.deb`, `.rpm`, or `.tar.gz` layouts.

## Decisions

### 1. Reuse `pkg-tarball` for AppImage, Flatpak, and Snap
- **Rationale**: Matches `nfpm.yaml`'s existing pattern, cuts CI wall-clock time drastically (Kprompter uses `opt-level = "z"`, `lto = "fat"`, `codegen-units = 1`), and keeps one stripped binary verified by `file` + `readelf`.
- **Alternative considered**: Building from source inside Flatpak/Snap sandboxes — rejected for now due to cargo vendoring + offline `sherpa-onnx` pinning overhead and multi-minute duplicate builds.

### 2. Thin AppImage (`appimagetool` only)
- **Rationale**: Bundling `libvulkan`, `libwayland-client`, or `libpipewire` via `linuxdeploy` causes driver/ABI mismatches on modern Linux desktops. A thin `AppDir` (`AppRun`, `usr/bin/kprompter`, `.desktop`, `hicolor` icons) built with `appimagetool` keeps the image small and uses host drivers cleanly.
- **Template location**: `packaging/appimage/AppRun` (execs `usr/bin/kprompter "$@"`).

### 3. Flatpak bundle on `org.freedesktop.Platform//24.08` with Flatpak-only `metainfo.xml`
- **Rationale**: `org.freedesktop.Platform//24.08` ships glibc 2.40 (>= `ubuntu-latest` glibc 2.39), matching `pkg-tarball` cleanly without needing GTK/Qt runtimes.
- **Files**: `packaging/flatpak/org.kprompter.Kprompter.yml` and `packaging/flatpak/org.kprompter.Kprompter.metainfo.xml` (kept Flatpak-only per user decision).
- **Finish-args**: `--socket=wayland`, `--share=network`, `--device=dri`, `--filesystem=xdg-run/pipewire-0:ro`, `--talk-name=org.kde.StatusNotifierWatcher`, `--own-name=org.kprompter.Kprompter`.
- **CI output**: `flatpak-builder --repo=repo` followed by `flatpak build-bundle repo out/kprompter-${VERSION}-x86_64.flatpak org.kprompter.Kprompter`.

### 4. Snap with `strict` confinement and `dump` plugin
- **Rationale**: Matches standard Snap UX and surfaces permission gaps early while avoiding a duplicate Rust build.
- **File**: `packaging/snap/snapcraft.yaml` (using `base: core24`, `confinement: strict`, `grade: stable`, `plugin: dump` sourcing `kprompter-${VERSION}-linux-x86_64`).
- **Plugs**: `wayland`, `network`, `audio-record`, `camera`, `home`, `desktop`, `opengl`.

### 5. Nix flake (`x86_64-linux` only) with pinned `sherpa-onnx`
- **Rationale**: Nix users expect reproducible source builds via `rustPlatform.buildRustPackage` + `cargoLock.lockFile = ./Cargo.lock`.
- **Offline sandbox handling**: Fetch `sherpa-onnx-v2.0.4-linux-x64-static-lib.tar.bz2` with `pkgs.fetchurl` and pinned `hash`, copy into a writable directory during `preBuild`, and export `SHERPA_ONNX_ARCHIVE_DIR`.
- **Outputs**: `packages.x86_64-linux.{default,kprompter}`, `apps.x86_64-linux.default`, `devShells.x86_64-linux.default`.
- **CI job**: `check-nix` installs Nix via `DeterminateSystems/nix-installer-action` and runs `nix flake check` and `nix build`.

### 6. Extract AUR `PKGBUILD` + `.SRCINFO` templates
- **Rationale**: Removes duplicated inline heredocs from `release.yml` while keeping CI validation intact.
- **Files**: `packaging/aur/kprompter-bin/{PKGBUILD,.SRCINFO}` and `packaging/aur/kprompter/{PKGBUILD,.SRCINFO}`.
- **Version expansion**: CI copies the template to `/tmp/arch-{bin,src}/` and substitutes `${VERSION}` explicitly (same convention as `nfpm.yaml`).

## Risks / Trade-offs

- **glibc coupling for `pkg-tarball` wrappers** -> `ubuntu-latest` builds against glibc 2.39; older distros (e.g., Debian 12 glibc 2.36) may fail to run the thin AppImage. Mitigation: Flatpak (`24.08` runtime) and Nix (source build) remain unaffected; document the glibc baseline in README when shipping.
- **Snap `strict` confinement on Wayland layer-shell / PipeWire / `ksni` tray** -> Local `--dangerous` installs may need manual `snap connect` calls or hit compositor-specific AppArmor denials. Mitigation: Verify `.snap` builds cleanly in CI and document manual interface connections; revisit `classic` only if runtime testing proves `strict` unusable.
- **`sherpa-onnx` version drift** -> Upgrading `sherpa-onnx` in `release.yml` requires updating the URL and `hash` in `flake.nix`. Mitigation: Note the shared version explicitly in a comment in both files.
- **CI wall-clock time** -> `check-nix` and `package-snap` add build minutes per push to `main`. Mitigation: `package-appimage`, `package-flatpak`, `package-snap`, and `check-nix` run in parallel alongside existing package jobs.
- **Action linting / YAML quoting** -> Explicit `sed` `${VERSION}` expansion can break if templates use `${VERSION}` inside shell scripts. Mitigation: Use distinct placeholder (`__VERSION__` or `${VERSION}` matching `nfpm.yaml` convention) carefully and validate workflows with `actionlint` if installed.

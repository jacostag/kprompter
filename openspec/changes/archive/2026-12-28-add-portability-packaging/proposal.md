# Proposal

## Why

Kprompter currently ships Linux release packages only for `.tar.gz`, `.deb`, `.rpm`, and Arch (`.pkg.tar.zst`). Users on immutable/atomic desktops, NixOS, universal-package workflows, and AUR expect portable package formats and verified templates. Adding GitHub-hosted builds and repo-hosted templates for **AppImage**, **Flatpak**, **Snap**, **Nix**, and **AUR** expands reach without taking on external store-publishing infrastructure or duplicating the slow Rust release build across formats.

## What Changes

- Add a **thin AppImage** build job (`package-appimage`) using `appimagetool` on the existing stripped `pkg-tarball` artifact (relying on host PipeWire, Wayland, `libxkbcommon`, and Vulkan drivers).
- Add a **Flatpak** build job (`package-flatpak`) producing a `.flatpak` bundle from `pkg-tarball` targeting `org.freedesktop.Platform//24.08`, with a Flatpak-only AppStream file (`packaging/flatpak/org.kprompter.Kprompter.metainfo.xml`).
- Add a **Snap** build job (`package-snap`) producing a `.snap` package from `pkg-tarball` via `snapcraft` with `strict` confinement and explicit plugs (`wayland`, `network`, `audio-record`, `camera`, `home`, `desktop`, `opengl`).
- Add a **Nix flake** (`flake.nix`, `x86_64-linux` only) exposing `packages.default`, `apps.default`, and `devShells.default`, building from source with a `pkgs.fetchurl`-pinned `sherpa-onnx` static archive (`SHERPA_ONNX_ARCHIVE_DIR`) and verified via `nix flake check` and `nix build` in CI.
- Extract the inline Arch heredocs from `.github/workflows/release.yml` into repo-hosted AUR templates under `packaging/aur/kprompter-bin/` and `packaging/aur/kprompter/` (`PKGBUILD` + `.SRCINFO`), so CI serves as the single source of truth.
- Gate the `release` (`Publish GitHub Release`) job in `.github/workflows/release.yml` on all new portability jobs so every release publishes a single `SHA256SUMS.txt` covering all artifacts.

### Explicitly Out of Scope
- Automated pushes/PRs to external registries (AUR, Flathub, Snap Store, `nixpkgs`).
- `aarch64` / `arm64` builds (`x86_64` only).
- Bundling PipeWire, Wayland, `libxkbcommon`, or Vulkan shared libraries inside AppImage (`linuxdeploy`).
- Adding `metainfo.xml` to existing `.deb`, `.rpm`, `.tar.gz`, or Arch packages.
- Building Flatpak or Snap from source inside their sandboxes.

## Capabilities

### New Capabilities
- `linux-portability-packaging`: Automated GitHub-hosted artifact builds (AppImage, Flatpak, Snap), CI-verified Nix flake (`x86_64-linux`), and repo-hosted AUR `PKGBUILD`/`.SRCINFO` templates integrated into the release pipeline.

### Modified Capabilities
- None.

## Impact

- `.github/workflows/release.yml`: Adds `package-appimage`, `package-flatpak`, `package-snap`, and `check-nix`; updates `package-arch-bin` and `package-arch-source` to consume `packaging/aur/` templates; updates `release.needs` and `SHA256SUMS.txt`.
- New packaging files: `flake.nix`, `packaging/appimage/`, `packaging/flatpak/` (manifest + `metainfo.xml`), `packaging/snap/snapcraft.yaml`, `packaging/aur/kprompter-bin/`, and `packaging/aur/kprompter/`.
- Existing runtime Rust code (`src/`), `Cargo.toml`, `nfpm.yaml`, tarball, `.deb`, and `.rpm` layouts remain untouched.

# linux-portability-packaging Specification

## Purpose

Provides automated, reproducible Linux portability artifacts (AppImage, Flatpak, Snap), a CI-verified Nix flake, and repo-hosted AUR templates as part of Kprompter's GitHub Actions release pipeline.

## Requirements

### Requirement: Thin AppImage artifact built from release tarball
The release pipeline SHALL produce an `x86_64` `.AppImage` artifact by wrapping the stripped binary, desktop entry, and hicolor icons from `pkg-tarball` without bundling host PipeWire, Wayland, `libxkbcommon`, or Vulkan shared libraries.

#### Scenario: Release build produces AppImage
- **WHEN** the release workflow runs after `build-tarball` succeeds
- **THEN** `package-appimage` emits `kprompter-${VERSION}-x86_64.AppImage` derived from the stripped `pkg-tarball` binary and uploads it for inclusion in the GitHub Release

#### Scenario: Version substitution fails loudly on missing version
- **WHEN** the tarball directory matching `${VERSION}` is absent or the binary is not stripped
- **THEN** `package-appimage` fails before uploading any artifact

### Requirement: Flatpak bundle with Flatpak-only AppStream metadata
The release pipeline SHALL produce an `x86_64` `.flatpak` bundle from `pkg-tarball` targeting `org.freedesktop.Platform//24.08`, including a Flatpak-only AppStream `metainfo.xml` and permissions for Wayland, network, DRI/Vulkan, PipeWire/camera, StatusNotifierWatcher, and D-Bus IPC.

#### Scenario: Release build produces Flatpak bundle
- **WHEN** the release workflow runs after `build-tarball` succeeds
- **THEN** `package-flatpak` emits `kprompter-${VERSION}-x86_64.flatpak` containing `org.kprompter.Kprompter.metainfo.xml` and uploads it for inclusion in the GitHub Release

#### Scenario: Existing packages remain unchanged
- **WHEN** `.deb`, `.rpm`, `.tar.gz`, and Arch packages are built
- **THEN** they do not include the Flatpak-only `metainfo.xml` file

### Requirement: Strict Snap artifact built from release tarball
The release pipeline SHALL produce an `x86_64` `.snap` artifact from `pkg-tarball` using `strict` confinement and explicit plugs for `wayland`, `network`, `audio-record`, `camera`, `home`, `desktop`, and `opengl`.

#### Scenario: Release build produces strict Snap package
- **WHEN** the release workflow runs after `build-tarball` succeeds
- **THEN** `package-snap` emits `kprompter_${VERSION}_amd64.snap` configured with `confinement: strict` and uploads it for inclusion in the GitHub Release

### Requirement: Nix flake verified from source in CI
The repository SHALL provide a `flake.nix` (`x86_64-linux` only) exposing `packages.default`, `apps.default`, and `devShells.default`, building Kprompter from source with a pinned `sherpa-onnx` archive fetched declaratively, and CI SHALL verify it with `nix flake check` and `nix build`.

#### Scenario: CI validates Nix flake
- **WHEN** the release workflow executes `check-nix`
- **THEN** both `nix flake check` and `nix build` succeed without network access inside the Nix build sandbox

#### Scenario: Unsupported architecture is not advertised
- **WHEN** the flake outputs are inspected
- **THEN** only `x86_64-linux` outputs are exposed (`aarch64-linux` is out of scope)

### Requirement: AUR templates as single source of truth
The repository SHALL maintain `packaging/aur/kprompter-bin/` and `packaging/aur/kprompter/` (`PKGBUILD` and `.SRCINFO` templates), and the existing `package-arch-bin` and `package-arch-source` CI jobs SHALL build from those templates after explicit `${VERSION}` substitution rather than inline heredocs.

#### Scenario: Arch CI jobs consume repo templates
- **WHEN** `package-arch-bin` and `package-arch-source` run in the release workflow
- **THEN** they substitute `${VERSION}` into the corresponding `packaging/aur/*/PKGBUILD` template and verify the resulting stripped `.pkg.tar.zst` package with `ldd`

### Requirement: Unified release gating and checksums
The `Publish GitHub Release` job SHALL wait for all portability build and verification jobs and include every uploaded artifact (`.AppImage`, `.flatpak`, `.snap`, alongside existing packages) in a single `SHA256SUMS.txt`.

#### Scenario: Any portability job fails
- **WHEN** `package-appimage`, `package-flatpak`, `package-snap`, or `check-nix` fails
- **THEN** the `release` job does not run and no partial GitHub Release is published

#### Scenario: All jobs succeed
- **WHEN** all build and verification jobs pass
- **THEN** the GitHub Release contains `.AppImage`, `.flatpak`, `.snap`, existing packages, and a `SHA256SUMS.txt` entry for every asset

### Requirement: No external registry publishing
The release workflow SHALL NOT push or open pull requests to AUR, Flathub, Snap Store, or `nixpkgs`.

#### Scenario: Release workflow completes
- **WHEN** the `release` job finishes successfully
- **THEN** the only external publication target is the repository's own GitHub Release and `latest` git tag

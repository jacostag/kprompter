# Tasks

## 1. AUR Templates (Single Source of Truth)

- [x] 1.1 Create `packaging/aur/kprompter-bin/PKGBUILD` and `.SRCINFO` templates extracted from `.github/workflows/release.yml` using explicit `${VERSION}` placeholders; verify shell/PKGBUILD syntax with `bash -n` and `sed` substitution test.
- [x] 1.2 Create `packaging/aur/kprompter/PKGBUILD` and `.SRCINFO` templates extracted from `.github/workflows/release.yml` using explicit `${VERSION}` placeholders; verify shell/PKGBUILD syntax with `bash -n` and `sed` substitution test.
- [x] 1.3 Update `package-arch-bin` and `package-arch-source` in `.github/workflows/release.yml` to check out `packaging/aur/` and substitute `${VERSION}` into the templates instead of inline heredocs.

## 2. Thin AppImage Packaging

- [x] 2.1 Add `packaging/appimage/AppRun` (executable script launching `usr/bin/kprompter "$@"`) and verify syntax with `bash -n`.
- [x] 2.2 Add `package-appimage` job to `.github/workflows/release.yml` reusing `pkg-tarball`, verifying the stripped binary with `file` and `readelf`, building `kprompter-${VERSION}-x86_64.AppImage` via `appimagetool` (no bundled PipeWire/Wayland/Vulkan `.so`s), and uploading `pkg-appimage`.

## 3. Flatpak Bundle & Flatpak-Only AppStream Metadata

- [x] 3.1 Add `packaging/flatpak/org.kprompter.Kprompter.metainfo.xml` (Flatpak-only; leave `nfpm.yaml`/tarball/arch untouched) and verify XML well-formedness (`appstreamcli validate` if available or XML parser check).
- [x] 3.2 Add `packaging/flatpak/org.kprompter.Kprompter.yml` targeting `org.freedesktop.Platform//24.08` with required Wayland, network, DRI, PipeWire, StatusNotifierWatcher, and D-Bus finish-args, using `${VERSION}` placeholders; verify YAML syntax.
- [x] 3.3 Add `package-flatpak` job to `.github/workflows/release.yml` reusing `pkg-tarball`, expanding `${VERSION}`, building and exporting `kprompter-${VERSION}-x86_64.flatpak` via `flatpak-builder` + `flatpak build-bundle`, and uploading `pkg-flatpak`.

## 4. Strict Snap Packaging

- [x] 4.1 Add `packaging/snap/snapcraft.yaml` using `base: core24`, `confinement: strict`, `plugin: dump` over `kprompter-${VERSION}-linux-x86_64`, and explicit plugs (`wayland`, `network`, `audio-record`, `camera`, `home`, `desktop`, `opengl`); verify YAML syntax.
- [x] 4.2 Add `package-snap` job to `.github/workflows/release.yml` reusing `pkg-tarball`, expanding `${VERSION}`, packing `kprompter_${VERSION}_amd64.snap` via `snapcraft`, and uploading `pkg-snap`.

## 5. Nix Flake (Source Build)

- [x] 5.1 Add `flake.nix` (`x86_64-linux` only) exposing `packages.{default,kprompter}`, `apps.default`, and `devShells.default`, using `rustPlatform.buildRustPackage` with `cargoLock.lockFile = ./Cargo.lock` and a `pkgs.fetchurl`-pinned `sherpa-onnx` v2.0.4 archive passed via `SHERPA_ONNX_ARCHIVE_DIR`; add a comment noting the shared `sherpa-onnx` version with `release.yml`.
- [x] 5.2 Add `check-nix` job to `.github/workflows/release.yml` using `DeterminateSystems/nix-installer-action` and running `nix flake check` and `nix build`.

## 6. Release Gating, Validation & Docs

- [x] 6.1 Update `release.needs` in `.github/workflows/release.yml` to include `package-appimage`, `package-flatpak`, `package-snap`, and `check-nix`, and confirm `SHA256SUMS.txt` covers every artifact with no external registry publishing steps.
- [x] 6.2 Validate `.github/workflows/release.yml` YAML syntax (and `actionlint` if installed) and check `sed` `${VERSION}` substitution across all templates.
- [x] 6.3 Push/trigger CI and verify `package-appimage`, `package-flatpak`, `package-snap`, `package-arch-bin`, `package-arch-source`, and `check-nix` all pass (documenting any manual `snap connect` steps in `README.md` if needed for strict local `--dangerous` installs).

## Workflow follow-up

- Archive the change with `openspec-archive-change` after CI verification passes.
- Verify the archived spec under `openspec/specs/linux-portability-packaging/spec.md`.

{
  description = "Native Wayland voice-synced teleprompter overlay for podcasts and video";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
      # Keep in sync with SHERPA_ONNX_ARCHIVE_DIR fetch in .github/workflows/release.yml
      sherpaOnnxArchive = pkgs.fetchurl {
        url = "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-linux-x64-static-lib.tar.bz2";
        hash = "sha256-JrLcx9B4hb89BmLGVr1vi90k+D2tAk/q1osVcaugUu0=";
      };
      runtimeLibs = with pkgs; [
        pipewire
        wayland
        libxkbcommon
        vulkan-loader
        zstd
        stdenv.cc.cc.lib
      ];
      kprompter = pkgs.rustPlatform.buildRustPackage {
        pname = cargoToml.package.name;
        version = cargoToml.package.version;
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;

        nativeBuildInputs = with pkgs; [
          pkg-config
          cmake
          clang
          autoPatchelfHook
        ];

        buildInputs = runtimeLibs;
        runtimeDependencies = runtimeLibs;

        LIBCLANG_PATH = "${pkgs.libclang.lib}/lib";

        preBuild = ''
          unset AWS_LC_SYS_USE_SYSTEM
          export AWS_LC_SYS_STATIC=1
          mkdir -p "$TMPDIR/sherpa-archive"
          cp "${sherpaOnnxArchive}" "$TMPDIR/sherpa-archive/sherpa-onnx-v2.0.4-linux-x64-static-lib.tar.bz2"
          export SHERPA_ONNX_ARCHIVE_DIR="$TMPDIR/sherpa-archive"
        '';

        # shortcut: pure Nix sandbox has no fontconfig/system fonts for glyphon layout tests; `test` job runs cargo test --locked
        doCheck = false;

        postInstall = ''
          install -Dm644 assets/org.kprompter.Kprompter.desktop "$out/share/applications/org.kprompter.Kprompter.desktop"
          install -Dm644 assets/icons/hicolor/scalable/apps/org.kprompter.Kprompter.svg "$out/share/icons/hicolor/scalable/apps/org.kprompter.Kprompter.svg"
          install -Dm644 assets/icons/hicolor/48x48/apps/org.kprompter.Kprompter.png "$out/share/icons/hicolor/48x48/apps/org.kprompter.Kprompter.png"
          install -Dm644 assets/icons/hicolor/128x128/apps/org.kprompter.Kprompter.png "$out/share/icons/hicolor/128x128/apps/org.kprompter.Kprompter.png"
          install -Dm644 assets/icons/hicolor/256x256/apps/org.kprompter.Kprompter.png "$out/share/icons/hicolor/256x256/apps/org.kprompter.Kprompter.png"
          install -Dm644 LICENSE "$out/share/licenses/kprompter/LICENSE"
        '';

        meta = {
          description = cargoToml.package.description;
          homepage = cargoToml.package.repository;
          license = pkgs.lib.licenses.gpl3Plus;
          platforms = [ system ];
          mainProgram = "kprompter";
        };
      };
    in
    {
      packages.${system} = {
        inherit kprompter;
        default = kprompter;
      };

      apps.${system}.default = {
        type = "app";
        program = "${kprompter}/bin/kprompter";
      };

      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ kprompter ];
        packages = with pkgs; [
          rustc
          cargo
          rustfmt
          clippy
        ];
        LIBCLANG_PATH = "${pkgs.libclang.lib}/lib";
      };
    };
}

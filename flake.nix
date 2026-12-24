{
  description = "tabula — chromeless Wayland note taker built on GPUI";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
      version = cargoToml.workspace.package.version;
    in {
      packages = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          runtimeLibs = pkgs.lib.makeLibraryPath [
            pkgs.libxkbcommon
            pkgs.wayland
            pkgs.fontconfig
            pkgs.libglvnd
            pkgs.vulkan-loader
          ];
          tabula = pkgs.rustPlatform.buildRustPackage {
            pname = "tabula";
            inherit version;

            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./crates
                ./plugins
              ];
            };

            cargoLock.lockFile = ./Cargo.lock;
            cargoBuildFlags = [ "-p" "tabula" ];

            doCheck = true;
            TABULA_NO_KEYRING = "1";
            FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = []; };
            RUST_FONTCONFIG_DLOPEN = "1";

            nativeBuildInputs = [
              pkgs.addDriverRunpath
              pkgs.patchelf
              pkgs.pkg-config
            ];
            buildInputs = with pkgs; [
              libxkbcommon
              wayland
              oniguruma
              freetype
              sqlite
            ];

            postInstall = ''
              install -Dm644 crates/tabula/assets/icons/tabula.svg $out/share/icons/hicolor/scalable/apps/tabula.svg
              mkdir -p $out/share/noctalia/plugins/tabula
              cp -r plugins/noctalia/tabula/. $out/share/noctalia/plugins/tabula/
              install -Dm644 /dev/stdin $out/share/applications/tabula.desktop <<EOF
              [Desktop Entry]
              Name=Tabula
              Comment=Chromeless, keyboard-first Wayland note taker
              Exec=$out/bin/tabula %f
              Icon=tabula
              Terminal=false
              Type=Application
              Categories=Utility;TextEditor;
              StartupWMClass=tabula
              EOF
            '';

            postFixup = ''
              patchelf --add-rpath "${runtimeLibs}" $out/bin/tabula
              addDriverRunpath $out/bin/tabula
            '';

            meta = {
              description = "Chromeless, keyboard-first Wayland note taker built on GPUI";
              license = pkgs.lib.licenses.mit;
              mainProgram = "tabula";
              platforms = [ "x86_64-linux" ];
            };
          };
          noctalia-plugin = pkgs.stdenvNoCC.mkDerivation {
            pname = "tabula-noctalia-plugin";
            inherit version;
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = ./plugins/noctalia/tabula;
            };
            dontBuild = true;
            installPhase = ''
              mkdir -p $out/share/noctalia/plugins/tabula
              cp -r plugins/noctalia/tabula/. $out/share/noctalia/plugins/tabula/
            '';
          };
        in {
          inherit tabula noctalia-plugin;
          default = tabula;
        });

      apps = forAllSystems (system:
        let pkgs = nixpkgs.legacyPackages.${system}; in {
          default = {
            type = "app";
            program = pkgs.lib.getExe self.packages.${system}.tabula;
            meta.description = "Chromeless, keyboard-first Wayland note taker built on GPUI";
          };
        });

      checks = forAllSystems (system: {
        default = self.packages.${system}.tabula;
      });

      overlays.default = final: _prev: {
        tabula = self.packages.${final.stdenv.hostPlatform.system}.tabula;
      };

      devShells = forAllSystems (system:
        let pkgs = nixpkgs.legacyPackages.${system}; in {
          default = pkgs.mkShell {
            # GPUI links against libxkbcommon/wayland; fontconfig is dlopened by zed-font-kit.
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              clippy
              libxkbcommon
              wayland
              fontconfig
              pkg-config
              oniguruma
              freetype
              sqlite
              wl-clipboard
            ];
            # GPUI's Wayland backend and blade/Vulkan loader need runtime libraries;
            # NixOS+NVIDIA drivers live in /run/opengl-driver.
            shellHook = ''
              export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [ pkgs.libxkbcommon pkgs.wayland pkgs.fontconfig pkgs.libglvnd pkgs.vulkan-loader ]}:/run/opengl-driver/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
              export XDG_DATA_DIRS="/run/opengl-driver/share''${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}"
              # gpui's fontconfig backend (zed-font-kit → yeslogic-fontconfig-sys)
              # builds as pure dlopen, like Zed's own build: no pkg-config,
              # no headers needed at build time.
              export RUST_FONTCONFIG_DLOPEN=1
            '';
          };
        });
    };
}

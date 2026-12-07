{
  description = "palobar - GNOME Shell-like desktop shell for niri using Rust and GTK4";

  inputs.nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";

  outputs = {nixpkgs, ...}: let
    system = "x86_64-linux";
    pkgs = nixpkgs.legacyPackages.${system};
    gnomeSettings = pkgs.gnome-settings-daemon;
    shortcutSchemas = "${gnomeSettings.gsettings-schemas or (pkgs.lib.getLib gnomeSettings)}/share/gsettings-schemas/${gnomeSettings.name}";
    runtimeTools = with pkgs; [
      niri
      networkmanager
      wireplumber
      systemd
      coreutils
      wl-clipboard
      cliphist
      cups
    ];

    portalDescriptor = pkgs.writeTextDir "share/xdg-desktop-portal/portals/palobar.portal" ''
      [portal]
      DBusName=io.Palobar.ShortcutPortal
      Interfaces=org.freedesktop.impl.portal.GlobalShortcuts;
    '';

    palobar = pkgs.rustPlatform.buildRustPackage {
      pname = "palobar";
      version = pkgs.lib.removeSuffix "\n" (builtins.readFile ./VERSION);
      src = pkgs.lib.fileset.toSource {
        root = ./.;
        fileset = pkgs.lib.fileset.unions [
          ./VERSION
          ./kdl.lang
          ./assets/palobar-prefs.png
          ./Cargo.toml
          ./Cargo.lock
          ./Makefile
          ./src
        ];
      };
      cargoLock.lockFile = ./Cargo.lock;

      nativeBuildInputs = [pkgs.pkg-config pkgs.wrapGAppsHook4];
      buildInputs = [pkgs.gtk4 pkgs.gtk4-layer-shell pkgs.gtksourceview5 pkgs.gsettings-desktop-schemas pkgs.libxkbcommon.out];

      preFixup = ''
        gappsWrapperArgs+=(
          --prefix XDG_DATA_DIRS : "${shortcutSchemas}"
          --set PALOBAR_GTKSOURCE_LANGUAGE_DIR "$out/share/palobar/language-specs"
          --suffix PATH : "${pkgs.lib.makeBinPath runtimeTools}"
          --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath [pkgs.pam pkgs.polkit]}"
        )
      '';

      postInstall = ''
        install -Dm644 "${portalDescriptor}/share/xdg-desktop-portal/portals/palobar.portal" \
          "$out/share/xdg-desktop-portal/portals/palobar.portal"
        make -f "$NIX_BUILD_TOP/$sourceRoot/Makefile" install-desktop BINDIR="$out/bin" DATADIR="$out/share"
        install -Dm644 "$NIX_BUILD_TOP/$sourceRoot/kdl.lang" "$out/share/palobar/language-specs/kdl.lang"
        install -Dm644 "$NIX_BUILD_TOP/$sourceRoot/assets/palobar-prefs.png" "$out/share/icons/hicolor/128x128/apps/io.Astal.palobar-prefs.png"
      '';

      meta.mainProgram = "palobar";
      meta.priority = 4;
    };
    rustShell = pkgs.mkShell {
      packages = [
        pkgs.cargo
        pkgs.rustc
        pkgs.rustfmt
        pkgs.pkg-config
        pkgs.gtk4
        pkgs.gtk4-layer-shell
        pkgs.gtksourceview5
        pkgs.libxkbcommon.out
        pkgs.gsettings-desktop-schemas
      ];
      shellHook = ''
        export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [pkgs.pam pkgs.polkit]}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
        export PATH="$PATH:${pkgs.lib.makeBinPath runtimeTools}"
      '';
    };

  in {
    packages.${system} = {
      default = palobar;
      inherit palobar;
    };

    nixosModules.default = { config, lib, ... }: let
      cfg = config.programs.palobar;
    in {
      options.programs.palobar = {
        enable = lib.mkEnableOption "the Palobar system package";
        portal.enable = lib.mkOption {
          type = lib.types.bool;
          default = cfg.enable;
          defaultText = lib.literalExpression "config.programs.palobar.enable";
          description = "Register the Palobar Global Shortcuts backend and select it by default under Niri.";
        };
      };

      config = lib.mkMerge [
        (lib.mkIf cfg.enable {
          environment.systemPackages = [palobar];
        })
        (lib.mkIf cfg.portal.enable {
          xdg.portal.enable = lib.mkDefault true;
          xdg.portal.extraPortals = [portalDescriptor];
          xdg.portal.config.niri."org.freedesktop.impl.portal.GlobalShortcuts" = lib.mkDefault ["palobar"];
        })
      ];
    };

    devShells.${system} = {
      default = rustShell;
      rust = rustShell;
    };
  };
}

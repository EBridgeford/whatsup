{
  description = "whatsup: WhatsApp accounts, calendars and change feeds over a local store, with a CLI, a control CLI and an MCP surface";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs =
    {
      self,
      nixpkgs,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-darwin"
      ];

      packagesFor =
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          inherit (pkgs) lib;
          version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

          whatsup = pkgs.rustPlatform.buildRustPackage {
            pname = "whatsup";
            inherit version;

            # Only tracked sources; target/ and .orch/ never reach the store.
            src = lib.cleanSourceWith {
              src = self;
              filter =
                path: _type:
                !(builtins.elem (baseNameOf path) [
                  "target"
                  ".orch"
                  ".git"
                ]);
            };

            cargoLock = {
              lockFile = ./Cargo.lock;
              outputHashes = {
                "tear-pbt-0.1.0" = "sha256-abnKVsG1EVkbiXMrmYTry2eQc5MUlFkOU/jcfrZ5YwU=";
                "tear-pbt-core-0.1.0" = "sha256-abnKVsG1EVkbiXMrmYTry2eQc5MUlFkOU/jcfrZ5YwU=";
                "tear-pbt-macros-0.1.0" = "sha256-abnKVsG1EVkbiXMrmYTry2eQc5MUlFkOU/jcfrZ5YwU=";
              };
            };

            # The cargo setup hook forces AWS_LC_SYS_USE_SYSTEM=1, so the
            # rustls/aws-lc-sys provider from ureq links the system aws-lc.
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.aws-lc ];

            # rusqlite asks for the bundled SQLite, so ignore the hook's pkg-config switch.
            preBuild = ''
              unset LIBSQLITE3_SYS_USE_PKG_CONFIG
            '';

            # Printed by --version once the option_env! lands.
            env.WHATSUP_REV = self.shortRev or self.dirtyShortRev or "unknown";

            # The test suite is the cargo gate, not the package build.
            doCheck = false;

            meta = {
              description = "WhatsApp accounts, calendars and change feeds over a local store";
              mainProgram = "whatsup";
              license = lib.licenses.mit;
            };
          };
        in
        {
          whatsup = whatsup;
          default = whatsup;
        };
    in
    {
      packages = nixpkgs.lib.genAttrs systems packagesFor;
    };
}

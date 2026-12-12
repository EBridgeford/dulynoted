# NixOS module: the public path to dulynoted, one system unit running the
# OpenTunnel client in the foreground and forwarding
# https://<route>.<id>.opentunnel.xyz to the loopback HTTP service.
#
# The tunnel is blind (TLS terminates here with a key the relay never holds),
# but the URL is public and the tunnel does not authenticate visitors, so
# `dulynoted serve` enforces its own device tokens on every request.
#
# Creating the tunnel is one non-declarative command (`dulynoted-tunnel setup`):
# only the relay can issue an identity, `serve` never does, and a profile with no
# route never attaches. Everything else (route name, environment, unit) is
# declared here.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.dulynoted-tunnel;

  stateDir = "/var/lib/dulynoted-tunnel";

  # $XDG_RUNTIME_DIR for both the unit and the wrapper. It is deliberately not a
  # systemd user manager's runtime dir (no systemd/private in it), which is what
  # makes `route add` reload this system unit instead of stopping it and
  # installing a competing systemd --user unit.
  runtimeDir = "/run/dulynoted-tunnel";

  # Shared by the unit (Environment=) and the wrapper (export), so both read and
  # write the same identity and route file. If they disagree, the second
  # environment creates a second tunnel and the URL it prints is not the live one.
  opentunnelEnv = {
    HOME = stateDir;
    XDG_DATA_HOME = "${stateDir}/data";
    XDG_CONFIG_HOME = "${stateDir}/config";
    XDG_STATE_HOME = "${stateDir}/state";
    XDG_RUNTIME_DIR = runtimeDir;
  };

  # Right-hand side of the seeded route line, in the shape the client writes:
  # a plain target, or an inline table once the route carries options.
  routeValue =
    if cfg.proxyProtocol == null then
      "\"${cfg.localTarget}\""
    else
      "{ target = \"${cfg.localTarget}\", proxy_protocol = \"${cfg.proxyProtocol}\" }";

  # Fixes the random 16-hex route name before the tunnel exists. `route add`
  # reuses the route already pointing at the same target, so provisioning cannot
  # invent a second name. The name is the unguessable part of a public URL and
  # never appears in certificate transparency logs; it lives under StateDirectory,
  # never in the store.
  seedRoute = pkgs.writeShellScript "dulynoted-tunnel-seed" ''
    set -eu
    umask 077
    cfg="''${XDG_CONFIG_HOME:?XDG_CONFIG_HOME is not set}/opentunnel/${cfg.profile}.toml"
    if [ -e "$cfg" ]; then exit 0; fi
    ${pkgs.coreutils}/bin/mkdir -p "$(${pkgs.coreutils}/bin/dirname "$cfg")"
    name=$(${pkgs.coreutils}/bin/od -An -tx1 -N8 /dev/urandom | ${pkgs.coreutils}/bin/tr -d ' \n')
    printf '[routes]\n%s = %s\n' "$name" ${lib.escapeShellArg routeValue} > "$cfg"
    ${pkgs.coreutils}/bin/chmod 0600 "$cfg"
  '';

  # Everything the wrapper does once it is allowed to run. The guards that need a
  # real system (the user, the unit state) stay in the wrapper below, so this part
  # is a plain script with no systemd dependency and the gate can exercise it with
  # its own XDG_* environment.
  #
  # The binary is baked in when the script is built and never read from the
  # environment: the shipped wrapper always runs the pinned package, and the gate
  # builds the same script against a stub path instead.
  mkCtl =
    opentunnelBin:
    pkgs.writeShellScript "dulynoted-tunnel-ctl" ''
      set -eu
      opentunnel=${lib.escapeShellArg opentunnelBin}
      profile=${lib.escapeShellArg cfg.profile}
      localTarget=${lib.escapeShellArg cfg.localTarget}
      proxyProtocol=${lib.escapeShellArg (if cfg.proxyProtocol == null then "" else cfg.proxyProtocol)}

      usage() {
        echo "usage: dulynoted-tunnel setup|url|status|<opentunnel arguments>" >&2
        exit 2
      }

      # `route list` prints "<route>.<hostname>  →  <target>" per route; without a
      # tunnel the left side is the bare route name, which has no dot.
      printUrl() {
        line=$(
          "$opentunnel" --profile "$profile" route list |
            ${pkgs.gnugrep}/bin/grep -F -- "→  $localTarget" |
            ${pkgs.coreutils}/bin/head -n 1
        ) || true
        if [ -z "$line" ]; then
          echo "dulynoted-tunnel: no route for $localTarget in profile $profile; run: dulynoted-tunnel setup" >&2
          exit 1
        fi
        public=''${line%%[[:space:]]*}
        case "$public" in
          *.*) printf 'https://%s\n' "$public" ;;
          *)
            echo "dulynoted-tunnel: profile $profile has no tunnel yet; run: dulynoted-tunnel setup" >&2
            exit 1
            ;;
        esac
      }

      case "''${1-}" in
        setup)
          if [ "$#" -ne 1 ]; then usage; fi
          # Idempotent: with the seeded route already pointing at localTarget this
          # changes nothing, and the client prints the public URL either way.
          if [ -n "$proxyProtocol" ]; then
            "$opentunnel" --profile "$profile" route add "$localTarget" --proxy-protocol "$proxyProtocol"
          else
            "$opentunnel" --profile "$profile" route add "$localTarget"
          fi
          printUrl
          ;;
        url) printUrl ;;
        status) exec "$opentunnel" --profile "$profile" status ;;
        help|--help|-h)
          echo "usage: dulynoted-tunnel setup|url|status|<opentunnel arguments>"
          echo "  setup    create the tunnel if needed and print its public URL"
          echo "  url      print only that URL"
          echo "  status   show the tunnel, its routes and its connection"
          echo "  anything else is passed to: opentunnel --profile $profile <arguments>"
          ;;
        *) exec "$opentunnel" --profile "$profile" "$@" ;;
      esac
  '';

  tunnelCtl = mkCtl "${cfg.package}/bin/opentunnel";

  wrapper = pkgs.writeShellScriptBin "dulynoted-tunnel" ''
    set -eu
    unit=dulynoted-tunnel.service
    if [ "$(${pkgs.coreutils}/bin/id -un)" != ${lib.escapeShellArg cfg.user} ]; then
      echo "dulynoted-tunnel: run this as ${cfg.user}, the user the unit runs as" >&2
      exit 1
    fi
    if ! ${pkgs.systemd}/bin/systemctl is-active --quiet "$unit"; then
      echo "dulynoted-tunnel: $unit is not active; start it first (systemctl start $unit)" >&2
      exit 1
    fi
    export HOME=${lib.escapeShellArg opentunnelEnv.HOME}
    export XDG_DATA_HOME=${lib.escapeShellArg opentunnelEnv.XDG_DATA_HOME}
    export XDG_CONFIG_HOME=${lib.escapeShellArg opentunnelEnv.XDG_CONFIG_HOME}
    export XDG_STATE_HOME=${lib.escapeShellArg opentunnelEnv.XDG_STATE_HOME}
    export XDG_RUNTIME_DIR=${lib.escapeShellArg opentunnelEnv.XDG_RUNTIME_DIR}
    # A reachable user bus would make `route add` take its stop-and-install branch,
    # which would kill this unit and compete with it for the route.
    unset DBUS_SESSION_BUS_ADDRESS
    exec ${tunnelCtl} "$@"
  '';
in
{
  options.services.dulynoted-tunnel = {
    enable = lib.mkEnableOption "the OpenTunnel client that publishes dulynoted";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ./opentunnel.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ./opentunnel.nix { }";
      description = "The opentunnel package (client and per-profile service).";
    };

    user = lib.mkOption {
      type = lib.types.str;
      example = "alice";
      description = ''
        The user the tunnel runs as, and the user `dulynoted-tunnel` has to be run
        as. Use the same login user as the dulynoted service: provisioning then
        needs no privilege escalation, and the tunnel only ever reaches the local
        API over loopback.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = cfg.user;
      defaultText = lib.literalExpression "config.services.dulynoted-tunnel.user";
      description = "The group the tunnel runs as.";
    };

    profile = lib.mkOption {
      type = lib.types.str;
      default = "dulynoted";
      description = "opentunnel profile name; one profile is one tunnel.";
    };

    localTarget = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8788";
      description = ''
        The loopback address the route forwards to, as `opentunnel route add`
        normalizes it. Seeded as the profile's only route on first start so the
        public URL is fixed before the tunnel exists.
      '';
    };

    proxyProtocol = lib.mkOption {
      type = lib.types.nullOr (
        lib.types.enum [
          "v1"
          "v2"
        ]
      );
      default = "v2";
      description = ''
        PROXY protocol version sent ahead of each visitor connection so the API
        sees the visitor's address instead of loopback, or null to send none.
        This and the service's own `--proxy-protocol` flag go together: with the
        header set here, `dulynoted serve` must be started with --proxy-protocol
        (its module does), and without it here, that flag must be absent. A target
        that does not expect the header misreads its first bytes.
      '';
    };

    # The control script as a function of the opentunnel binary it runs. The
    # shipped wrapper pins `package`; the gate builds a second script from this
    # same function with a stub path, so no environment variable ever selects the
    # program a shipped tool executes.
    mkCtl = lib.mkOption {
      type = lib.types.raw;
      internal = true;
      readOnly = true;
      description = "Builds the `dulynoted-tunnel` control script for a given opentunnel binary path.";
    };

    extraArgs = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Extra global arguments before `serve` (e.g. --api, --ca-cert).";
      example = [
        "--api"
        "https://opentunnel.xyz"
      ];
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ wrapper ];

    services.dulynoted-tunnel.mkCtl = mkCtl;

    systemd.services.dulynoted-tunnel = {
      description = "OpenTunnel client for dulynoted (public HTTPS route)";
      wantedBy = [ "multi-user.target" ];
      wants = [
        "network-online.target"
        "dulynoted.service"
      ];
      after = [
        "network-online.target"
        "dulynoted.service"
      ];

      # At the client's default level (info) every connection event is logged
      # with the route name and the visitor's address, and this unit's stderr is
      # the journal, which outlives the 0700 state directory's protection.
      # Warnings and errors still reach it. The wrapper shares `opentunnelEnv`
      # but not this, and needs no RUST_LOG: every command but `serve` already
      # defaults to warn.
      environment = opentunnelEnv // {
        RUST_LOG = "warn";
      };

      serviceConfig = {
        Type = "simple";
        User = cfg.user;
        Group = cfg.group;

        ExecStartPre = seedRoute;

        ExecStart =
          let
            quote = arg: "\"${lib.replaceStrings [ "\\" "\"" ] [ "\\\\" "\\\"" ] arg}\"";
          in
          lib.concatMapStringsSep " " quote (
            [
              "${cfg.package}/bin/opentunnel"
              "--profile"
              cfg.profile
            ]
            ++ cfg.extraArgs
            ++ [ "serve" ]
          );

        StateDirectory = "dulynoted-tunnel";
        StateDirectoryMode = "0700";
        RuntimeDirectory = "dulynoted-tunnel";
        RuntimeDirectoryMode = "0700";
        UMask = "0077";

        Restart = "always";
        RestartSec = 5;

        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        RestrictNamespaces = true;
        LockPersonality = true;
        RestrictSUIDSGID = true;
        # A crash must not dump the tunnel key, certificate or visitor traffic
        # into systemd-coredump, which lives outside the 0700 state directory.
        LimitCORE = 0;
        ProtectClock = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        KeyringMode = "private";
        RemoveIPC = true;
      };
    };
  };
}

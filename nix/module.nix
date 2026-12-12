# NixOS module: the notes service the page and the MCP server talk to, plus the
# iroh daemon that replicates the store to the other machines. The tunnel that
# publishes the loopback API lives in tunnel-module.nix; this file turns it on
# with one switch but never depends on it.
#
# Every process that opens the database - the HTTP service, the sync daemon,
# the MCP server OpenCode starts and the user's own shell - has to be the same
# uid. SQLite is shared by file, and a second owner splits the store in two, so
# there is no dynamic user here on purpose.
{
  config,
  options,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.dulynoted;

  dbPath = "${cfg.dataDir}/notes.db";

  # The tunnel module is a separate file and a machine without a public URL does
  # not import it. Look at its options only when they are declared, so this
  # module evaluates on its own.
  tunnelDeclared = options.services ? dulynoted-tunnel;
  tunnelCfg = if tunnelDeclared then config.services.dulynoted-tunnel else null;
  tunnelEnabled = tunnelDeclared && tunnelCfg.enable;

  # The UDP port of sync.bind, for the firewall rule. 0 means "no port found",
  # which the assertion below turns into a clear message.
  syncPortMatch = builtins.match ".*:([0-9]+)" cfg.sync.bind;
  syncPort = if syncPortMatch == null then 0 else lib.toInt (builtins.head syncPortMatch);

  # Shared by both units: a read-only system, only the data dir writable, no new
  # privileges, only IP and unix sockets, no executable memory.
  harden = {
    NoNewPrivileges = true;
    ProtectSystem = "strict";
    ProtectHome = true;
    PrivateTmp = true;
    PrivateDevices = true;
    ProtectKernelTunables = true;
    ProtectKernelModules = true;
    ProtectControlGroups = true;
    RestrictAddressFamilies = [
      "AF_INET"
      "AF_INET6"
      "AF_UNIX"
    ];
    RestrictNamespaces = true;
    LockPersonality = true;
    MemoryDenyWriteExecute = true;
    RestrictRealtime = true;
    RestrictSUIDSGID = true;
    SystemCallArchitectures = "native";
    # A crash must not dump note plaintext, cookies or an in-flight credential
    # into systemd-coredump, which lives outside the 0600 database.
    LimitCORE = 0;
    ProtectClock = true;
    ProtectHostname = true;
    ProtectKernelLogs = true;
    KeyringMode = "private";
    RemoveIPC = true;
    CapabilityBoundingSet = [ ];
    UMask = "0077";
    ReadWritePaths = [ cfg.dataDir ];
    Restart = "always";
    RestartSec = 5;
  };
in
{
  options.services.dulynoted = {
    enable = lib.mkEnableOption "dulynoted, the notes store, its HTTP API and page";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ./package.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ./package.nix { }";
      description = ''
        The dulynoted package. It provides both binaries: `dulynoted` (CLI,
        serve, mcp) and `dulynoted-sync`. The module does not run this package
        as it is: `finalPackage` is this one built with the database path
        compiled in.
      '';
    };

    finalPackage = lib.mkOption {
      type = lib.types.package;
      readOnly = true;
      default = cfg.package.override { defaultDb = dbPath; };
      defaultText = lib.literalExpression "config.services.dulynoted.package.override { defaultDb = \"\${config.services.dulynoted.dataDir}/notes.db\"; }";
      description = ''
        The one dulynoted build this module installs and runs: `package` with
        its default database set to `${dbPath}` at compile time.
        Every dulynoted on the machine is this build, so the units, the user's
        shell and anything else that runs it (an MCP registration, for one)
        open the same file with no `--db` and no environment variable. Read
        only: a second build with another path is what let a shell write a
        second store.
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      example = "alice";
      description = ''
        The login user this service and the sync daemon run as. It must already
        exist. Every process that opens the notes database has to share this one
        uid: the service, the sync daemon, the `dulynoted mcp` server that the
        user's OpenCode starts, and the user's own shell. Otherwise the SQLite
        file and its WAL sidecars end up with more than one owner.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = config.users.users.${cfg.user}.group or "nogroup";
      defaultText = lib.literalExpression "config.users.users.${config.services.dulynoted.user}.group";
      description = "The group the units run as: the user's primary group by default.";
    };

    dataDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/dulynoted";
      description = ''
        Directory holding notes.db and the sync key. tmpfiles creates it 0700 for
        `user`, and it is the only writable path of both units. Keep it outside
        /home: the units cannot see /home at all.
      '';
    };

    node = lib.mkOption {
      type = lib.types.str;
      default = config.networking.hostName;
      defaultText = lib.literalExpression "config.networking.hostName";
      description = ''
        This machine's name inside the store: stamped on every change and used
        as the tie-breaker when two writes share a wall-clock millisecond. The
        store records it when it creates the database, so a later change needs a
        fresh database.
      '';
    };

    bind = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8788";
      description = ''
        Listen address of the HTTP API and page. Loopback only: the public path
        is the tunnel, which forwards here, and the unit allows no traffic to any
        other address.
      '';
    };

    proxyProtocol = lib.mkOption {
      type = lib.types.bool;
      default = tunnelEnabled && tunnelCfg.proxyProtocol != null;
      defaultText = lib.literalExpression "services.dulynoted-tunnel.enable && services.dulynoted-tunnel.proxyProtocol != null";
      description = ''
        Read a PROXY protocol header ahead of every connection. It follows the
        tunnel's own `proxyProtocol`: the tunnel must send the header exactly
        when the service expects it, or the service misreads the first bytes of
        every visitor connection.
      '';
    };

    tunnel.enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Publish the loopback API through the OpenTunnel client: enables
        `services.dulynoted-tunnel` with this module's user, group and bind
        address. It needs the tunnel module, which the flake's module imports
        next to this one.
      '';
    };

    sync = {
      enable = lib.mkEnableOption "the dulynoted-sync iroh replication daemon";

      peers = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [
          "<64-hex endpoint id>@192.0.2.10:47810"
        ];
        description = ''
          Peers to replicate with, each `<endpoint-id>` or
          `<endpoint-id>@<host:port>`. The other machine prints its own id with
          `dulynoted-sync id`. List every peer on both machines: each side dials
          only its own list and accepts only the ids on it.
        '';
      };

      bind = lib.mkOption {
        type = lib.types.str;
        default = "0.0.0.0:47810";
        description = ''
          UDP address the iroh endpoint binds. Peers on the local network need a
          non-loopback address here; set `openFirewall` to let them in.
        '';
      };

      discovery = lib.mkOption {
        type = lib.types.enum [
          "local"
          "off"
        ];
        default = "local";
        description = ''
          `local` finds peers over mDNS on the local network (service name
          `dulynoted`); `off` mounts no discovery and reaches only peers that
          carry an explicit `@host:port`.
        '';
      };

      intervalSecs = lib.mkOption {
        type = lib.types.ints.positive;
        default = 60;
        description = "Seconds between sync rounds, and between re-dials of a peer that is down.";
      };

      openFirewall = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = ''
          Open the UDP port of `sync.bind`, plus 5353/udp when discovery is
          `local` (mDNS needs it).
        '';
      };
    };
  };

  config = lib.mkMerge (
    [
      (lib.mkIf cfg.enable {
      assertions = [
        {
          assertion = lib.hasPrefix "127." cfg.bind || lib.hasPrefix "[::1]:" cfg.bind;
          message = ''
            services.dulynoted.bind must be a loopback address (127.0.0.1:PORT or [::1]:PORT); the public path is the tunnel, which forwards to this port.
          '';
        }
        {
          assertion = cfg.sync.enable -> syncPort > 0;
          message = "services.dulynoted.sync.bind must name a concrete UDP port (not 0).";
        }
        {
          assertion = config.users.users ? ${cfg.user};
          message = ''
            services.dulynoted.user must name an existing user; "${cfg.user}" does not exist (create it, or set the option to the login user).
          '';
        }
        {
          assertion = cfg.tunnel.enable -> tunnelDeclared;
          message = ''
            services.dulynoted.tunnel.enable needs the dulynoted-tunnel module; import it (the flake's nixosModules.default does) or leave the tunnel off.
          '';
        }
        {
          assertion = !tunnelEnabled || cfg.proxyProtocol == (tunnelCfg.proxyProtocol != null);
          message = ''
            services.dulynoted.proxyProtocol must be true exactly when services.dulynoted-tunnel.proxyProtocol is "v1" or "v2": a tunnel that sends the header to a service that does not read it (or the other way round) breaks every visitor connection.
          '';
        }
        {
          # True by construction: finalPackage is cfg.package.override { defaultDb = dbPath; }.
          # It is here so an edit cannot quietly stop passing the path through - a
          # package that ignores the argument, or a definition of finalPackage that
          # replaces the default - and leave every binary in the system resolving a
          # per-user database while the units serve another file.
          assertion = (cfg.finalPackage.defaultDb or null) == dbPath;
          message = ''
            services.dulynoted.finalPackage does not carry the database path: its defaultDb is not ${dbPath}. Every dulynoted on the machine has to be the build whose built-in default is the file the units serve.
          '';
        }
      ];

      # Nothing in a session environment names the database. Every dulynoted on
      # this machine - this entry, and both units below - is finalPackage, whose
      # compiled-in default is dbPath, so the user's shell and an MCP server that
      # passes no --db open the file the units serve. A variable export could only
      # repeat that value to the processes that happened to inherit it; a session
      # started before the last switch would still fall back to a per-user path.
      environment.systemPackages = [ cfg.finalPackage ];

      systemd.tmpfiles.rules = [
        "d ${cfg.dataDir} 0700 ${cfg.user} ${cfg.group} -"
      ];

      networking.firewall.allowedUDPPorts = lib.mkIf (cfg.sync.enable && cfg.sync.openFirewall) (
        [ syncPort ] ++ lib.optional (cfg.sync.discovery == "local") 5353
      );

      systemd.services.dulynoted = {
        description = "dulynoted: notes store, HTTP API and page";
        wantedBy = [ "multi-user.target" ];
        after = [ "network.target" ];

        serviceConfig = harden // {
          Type = "simple";
          User = cfg.user;
          Group = cfg.group;
          ExecStart = lib.escapeShellArgs (
            [
              (lib.getExe' cfg.finalPackage "dulynoted")
              "--db"
              dbPath
              "--node"
              cfg.node
              "serve"
              "--bind"
              cfg.bind
            ]
            ++ lib.optional cfg.proxyProtocol "--proxy-protocol"
          );

          # The API answers on loopback only; the tunnel reaches it from this
          # same host, so nothing else may connect.
          IPAddressDeny = "any";
          IPAddressAllow = "localhost";

          # Only this unit can hide other processes: it never looks at them.
          # The sync daemon needs the interface list for mDNS, so it stays out.
          ProtectProc = "invisible";
          ProcSubset = "pid";
        };
      };

      systemd.services.dulynoted-sync = lib.mkIf cfg.sync.enable {
        description = "dulynoted-sync: iroh replication of the notes store";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        # Ordering only. Both processes open the same SQLite file, but a sync
        # daemon that fails or restarts must never take the API down with it, so
        # there is no Requires, BindsTo or PartOf in either direction.
        #
        # `dulynoted.service` creates the database on its first start and `run`
        # only opens one that exists, so on the very first boot this unit can
        # lose the race by a millisecond, exit 1 and be started again 5 s later
        # (Restart=always in `harden`). That is the intended shape: a failed
        # start recovers by itself, at most two or three starts fall inside
        # systemd's default limit window, and the alternative - waiting for the
        # file with ExecStartPre or ConditionPathExists - would either skip
        # replication forever on a machine whose service never creates a store
        # or hide that failure from `systemctl status`.
        after = [
          "network-online.target"
          "dulynoted.service"
        ];

        serviceConfig = harden // {
          Type = "simple";
          User = cfg.user;
          Group = cfg.group;
          ExecStart = lib.escapeShellArgs (
            [
              (lib.getExe' cfg.finalPackage "dulynoted-sync")
              "run"
              "--db"
              dbPath
              "--node"
              cfg.node
            ]
            ++ lib.concatMap (peer: [
              "--peer"
              peer
            ]) cfg.sync.peers
            ++ [
              "--bind"
              cfg.sync.bind
              "--discovery"
              cfg.sync.discovery
              "--interval-secs"
              (toString cfg.sync.intervalSecs)
            ]
          );
        };
      };
    })

    ]
    # The tunnel options only exist once the tunnel module is imported: a
    # definition for an undeclared option is an evaluation error even under
    # mkIf, so the whole attrset is conditional on the declaration. The values
    # stay behind mkIf so nothing is set while the switch is off.
    ++ lib.optional tunnelDeclared {
      services.dulynoted-tunnel = lib.mkIf (cfg.enable && cfg.tunnel.enable) {
        enable = lib.mkDefault true;
        user = lib.mkDefault cfg.user;
        group = lib.mkDefault cfg.group;
        localTarget = lib.mkDefault cfg.bind;
      };
    }
  );
}
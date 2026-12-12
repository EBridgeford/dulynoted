# Evaluated by scripts/nix-check.sh: the flake's NixOS module in minimal systems,
# exposing the generated units, the firewall rules and the assertion results.
# Nothing here builds a system.
#
# --argstr variant: "full" (service + tunnel + sync), "service" (service only),
# "bare" (the module without the tunnel module), "datadir" (a data directory
# other than the default) and the three that must fail: "nonloopback",
# "unknown-user" and "mismatch".
{ variant ? "full" }:

let
  flake = builtins.getFlake (toString ../..);
  inherit (flake.inputs.nixpkgs) lib;

  peerA = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
  peerB = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

  base = {
    networking.hostName = "evalhost";
    system.stateVersion = "26.11";

    # Enough of a machine for nixpkgs' own assertions to hold; nothing here is
    # built or booted.
    fileSystems."/" = {
      device = "/dev/vda1";
      fsType = "ext4";
    };
    boot.loader.grub.devices = [ "/dev/vda" ];

    users.groups.tester = { };
    users.users.tester = {
      isNormalUser = true;
      group = "tester";
      description = "gate user";
    };

    services.dulynoted.enable = true;
  };

  withUser = user: { services.dulynoted.user = user; };

  withTunnelAndSync = {
    services.dulynoted = {
      tunnel.enable = true;
      sync = {
        enable = true;
        peers = [
          peerA
          "${peerB}@192.168.1.5:47810"
        ];
        openFirewall = true;
      };
    };
  };

  variants = {
    full = [
      flake.nixosModules.default
      base
      (withUser "tester")
      withTunnelAndSync
    ];
    service = [
      flake.nixosModules.default
      base
      (withUser "tester")
      { services.dulynoted.proxyProtocol = false; }
    ];
    # The module on its own, with no tunnel module imported at all: the
    # defensive read of services.dulynoted-tunnel has to hold.
    bare = [
      ../module.nix
      base
      (withUser "tester")
      { services.dulynoted.sync.enable = true; }
    ];
    nonloopback = [
      flake.nixosModules.default
      base
      (withUser "tester")
      { services.dulynoted.bind = "0.0.0.0:8788"; }
    ];
    unknown-user = [
      flake.nixosModules.default
      base
      { services.dulynoted.user = "nosuchuser"; }
    ];
    mismatch = [
      flake.nixosModules.default
      base
      (withUser "tester")
      withTunnelAndSync
      { services.dulynoted.proxyProtocol = false; }
    ];
    # The same deployment in another data directory: the package the module
    # builds and runs has to follow it, or a machine that moved its store would
    # still install a binary pointing at the old path.
    datadir = [
      flake.nixosModules.default
      base
      (withUser "tester")
      { services.dulynoted.dataDir = "/srv/notes"; }
    ];
  };

  system = lib.nixosSystem {
    system = "x86_64-linux";
    modules = variants.${variant} or (throw "unknown variant ${variant}");
  };

  cfg = system.config;
  svc = cfg.systemd.services.dulynoted;
  syncSvc = cfg.systemd.services.dulynoted-sync or null;
  tunnelCfg = cfg.services.dulynoted-tunnel or null;

  hardening = s: {
    noNewPrivileges = s.serviceConfig.NoNewPrivileges;
    protectSystem = s.serviceConfig.ProtectSystem;
    protectHome = s.serviceConfig.ProtectHome;
    privateTmp = s.serviceConfig.PrivateTmp;
    privateDevices = s.serviceConfig.PrivateDevices;
    protectKernelTunables = s.serviceConfig.ProtectKernelTunables;
    protectKernelModules = s.serviceConfig.ProtectKernelModules;
    protectControlGroups = s.serviceConfig.ProtectControlGroups;
    restrictAddressFamilies = s.serviceConfig.RestrictAddressFamilies;
    restrictNamespaces = s.serviceConfig.RestrictNamespaces;
    lockPersonality = s.serviceConfig.LockPersonality;
    memoryDenyWriteExecute = s.serviceConfig.MemoryDenyWriteExecute;
    restrictRealtime = s.serviceConfig.RestrictRealtime;
    restrictSUIDSGID = s.serviceConfig.RestrictSUIDSGID;
    limitCORE = s.serviceConfig.LimitCORE;
    protectClock = s.serviceConfig.ProtectClock;
    protectHostname = s.serviceConfig.ProtectHostname;
    protectKernelLogs = s.serviceConfig.ProtectKernelLogs;
    keyringMode = s.serviceConfig.KeyringMode;
    removeIPC = s.serviceConfig.RemoveIPC;
    # Only the service sets these; the sync daemon and the tunnel must not.
    protectProc = s.serviceConfig.ProtectProc or null;
    procSubset = s.serviceConfig.ProcSubset or null;
    systemCallArchitectures = s.serviceConfig.SystemCallArchitectures;
    capabilityBoundingSet = s.serviceConfig.CapabilityBoundingSet;
    umask = s.serviceConfig.UMask;
    readWritePaths = s.serviceConfig.ReadWritePaths;
    restart = s.serviceConfig.Restart;
    restartSec = s.serviceConfig.RestartSec;
    ipAddressDeny = s.serviceConfig.IPAddressDeny or null;
    ipAddressAllow = s.serviceConfig.IPAddressAllow or null;
  };

  unit = s: {
    execStart = s.serviceConfig.ExecStart;
    user = s.serviceConfig.User;
    group = s.serviceConfig.Group;
    after = s.after;
    wants = s.wants;
    wantedBy = s.wantedBy;
    requires = s.requires;
    bindsTo = s.bindsTo;
    partOf = s.partOf;
    hardening = hardening s;
  };
in
{
  package = toString cfg.services.dulynoted.package;
  # The one package the module installs and runs, and the database path it was
  # built with.
  finalPackage = toString cfg.services.dulynoted.finalPackage;
  finalPackageDefaultDb = cfg.services.dulynoted.finalPackage.defaultDb or null;
  systemPackages = map toString cfg.environment.systemPackages;
  # Every name an environment variable is exported under. A DULYNOTED_* name
  # here would be a second way to choose a database, so the check asserts there
  # is none.
  variableNames =
    builtins.attrNames cfg.environment.variables
    ++ builtins.attrNames cfg.environment.sessionVariables;
  tmpfiles = cfg.systemd.tmpfiles.rules;
  firewallUdpPorts = cfg.networking.firewall.allowedUDPPorts;
  proxyProtocol = cfg.services.dulynoted.proxyProtocol;

  service = unit svc;
  sync = if syncSvc == null then null else unit syncSvc;
  # The tunnel module has no default for user/group/localTarget, so its fields
  # are only read when the tunnel is actually on.
  tunnel =
    if tunnelCfg == null then
      null
    else if tunnelCfg.enable then
      {
        enable = true;
        user = tunnelCfg.user;
        group = tunnelCfg.group;
        localTarget = tunnelCfg.localTarget;
        proxyProtocol = tunnelCfg.proxyProtocol;
      }
    else
      {
        enable = false;
      };

  # Only the failing messages are forced: many nixpkgs assertions carry lazy
  # text (the filesystems cycle, for one) that must not be evaluated for the
  # passing variants.
  failedAssertions = map (a: a.message) (builtins.filter (a: !a.assertion) cfg.assertions);

  # The check NixOS itself applies when it realises a system: a false assertion
  # fails this evaluation with its message, so a gate variant fails for the
  # reason it is meant to.
  checked = lib.asserts.checkAssertWarn cfg.assertions cfg.warnings null;
}
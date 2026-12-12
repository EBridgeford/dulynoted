# Evaluated by scripts/tunnel-check.sh: minimal systems with the tunnel module
# enabled, exposing the generated unit fields and the derivations the gate
# builds and runs. Nothing here builds a full system.
#
# The optional `stub` argument (the gate applies it to the function) builds a
# second control script from the module's own mkCtl with that path as its
# opentunnel binary, so the gate can check the argv `setup` builds without
# putting an override into the shipped wrapper.
{ stub ? "/nonexistent/dulynoted-opentunnel-stub" }:

let
  nixpkgs = builtins.getFlake "nixpkgs";

  evalWith =
    extra:
    nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        ../tunnel-module.nix
        {
          networking.hostName = "tunnelcheck";
          users.users.tester = {
            isNormalUser = true;
            description = "gate user";
          };
          services.dulynoted-tunnel = {
            enable = true;
            user = "tester";
          }
          // extra;
        }
      ];
    };

  system = evalWith { };
  plain = evalWith { proxyProtocol = null; };

  svc = system.config.systemd.services.dulynoted-tunnel;
  plainSvc = plain.config.systemd.services.dulynoted-tunnel;

  wrapper = builtins.head (
    builtins.filter (
      package: package.name == "dulynoted-tunnel"
    ) system.config.environment.systemPackages
  );

  stubCtl = system.config.services.dulynoted-tunnel.mkCtl stub;
in
{
  execStart = svc.serviceConfig.ExecStart;
  execStartPre = toString svc.serviceConfig.ExecStartPre;
  execStartPreDrv = svc.serviceConfig.ExecStartPre.drvPath;

  environment = svc.environment;
  user = svc.serviceConfig.User;
  group = svc.serviceConfig.Group;
  stateDirectory = svc.serviceConfig.StateDirectory;
  stateDirectoryMode = svc.serviceConfig.StateDirectoryMode;
  runtimeDirectory = svc.serviceConfig.RuntimeDirectory;
  runtimeDirectoryMode = svc.serviceConfig.RuntimeDirectoryMode;
  after = svc.after;
  wants = svc.wants;

  hardening = {
    noNewPrivileges = svc.serviceConfig.NoNewPrivileges;
    protectSystem = svc.serviceConfig.ProtectSystem;
    protectHome = svc.serviceConfig.ProtectHome;
    privateTmp = svc.serviceConfig.PrivateTmp;
    privateDevices = svc.serviceConfig.PrivateDevices;
    restrictAddressFamilies = svc.serviceConfig.RestrictAddressFamilies;
    restrictNamespaces = svc.serviceConfig.RestrictNamespaces;
    lockPersonality = svc.serviceConfig.LockPersonality;
    restrictSUIDSGID = svc.serviceConfig.RestrictSUIDSGID;
    limitCORE = svc.serviceConfig.LimitCORE;
    protectClock = svc.serviceConfig.ProtectClock;
    protectHostname = svc.serviceConfig.ProtectHostname;
    protectKernelLogs = svc.serviceConfig.ProtectKernelLogs;
    keyringMode = svc.serviceConfig.KeyringMode;
    removeIPC = svc.serviceConfig.RemoveIPC;
    protectProc = svc.serviceConfig.ProtectProc or null;
    procSubset = svc.serviceConfig.ProcSubset or null;
    umask = svc.serviceConfig.UMask;
    restart = svc.serviceConfig.Restart;
  };

  wrapper = toString wrapper;
  wrapperDrv = wrapper.drvPath;

  # The same ctl script, built against the stub binary the gate provides.
  stubCtl = toString stubCtl;
  stubCtlDrv = stubCtl.drvPath;

  # The same module with proxyProtocol = null: the seeded route must be a plain
  # target string, and ExecStart must not change.
  plainExecStart = plainSvc.serviceConfig.ExecStart;
  plainExecStartPre = toString plainSvc.serviceConfig.ExecStartPre;
  plainExecStartPreDrv = plainSvc.serviceConfig.ExecStartPre.drvPath;
}

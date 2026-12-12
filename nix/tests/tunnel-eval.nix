# Evaluated by scripts/tunnel-check.sh: minimal systems with the tunnel module
# enabled, exposing the generated unit fields and the derivations the gate
# builds and runs. Nothing here builds a full system.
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
    umask = svc.serviceConfig.UMask;
    restart = svc.serviceConfig.Restart;
  };

  wrapper = toString wrapper;
  wrapperDrv = wrapper.drvPath;

  # The same module with proxyProtocol = null: the seeded route must be a plain
  # target string, and ExecStart must not change.
  plainExecStart = plainSvc.serviceConfig.ExecStart;
  plainExecStartPre = toString plainSvc.serviceConfig.ExecStartPre;
  plainExecStartPreDrv = plainSvc.serviceConfig.ExecStartPre.drvPath;
}

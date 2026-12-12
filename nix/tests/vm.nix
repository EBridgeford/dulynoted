# A real systemd run of the module in a VM: the check that would have caught the
# incident. A shell with no --db and an emptied environment must reach the
# database the units serve, because the binary it runs was built with that path;
# nothing may appear in HOME, in XDG_DATA_HOME or at a DULYNOTED_DB the
# environment names, and a code made there must redeem against the service that
# is running.
#
# The tunnel is off (no PROXY header, so a plain curl works) and the sync daemon
# has no peers with discovery off, so the VM contacts nothing outside itself.
{ pkgs, dulynoted }:

let
  # The database the module bakes into the package. The test reads it back out
  # of --version and stats, so a change of dataDir in the module has to come
  # here too.
  dbPath = "/var/lib/dulynoted/notes.db";
in
pkgs.testers.runNixOSTest {
  name = "dulynoted-one-database";

  nodes.machine =
    { ... }:
    {
      imports = [ ../module.nix ];

      users.users.alice = {
        isNormalUser = true;
        description = "the user the units run as";
      };

      services.dulynoted = {
        enable = true;
        user = "alice";
        package = dulynoted;
        sync = {
          enable = true;
          peers = [ ];
          discovery = "off";
          bind = "127.0.0.1:47810";
        };
      };

      # The test redeems a pairing code the way a phone does.
      environment.systemPackages = [ pkgs.curl ];

      virtualisation = {
        memorySize = 1024;
        cores = 2;
      };
    };

  testScript = ''
    import json
    import re

    # Every alice command runs in a non-login shell with no environment at all:
    # no HOME, no XDG_*, nothing a login shell would have exported and nothing a
    # long-lived session could have inherited.
    ALICE = "runuser -u alice -- env -i PATH=/run/current-system/sw/bin"

    # The same, with every way of naming another database the environment has.
    HOSTILE = ALICE + " HOME=/home/alice XDG_DATA_HOME=/tmp/decoy DULYNOTED_DB=/tmp/decoy/notes.db"

    machine.start()

    with subtest("a: both units reach active under real systemd"):
        machine.wait_for_unit("dulynoted.service")
        machine.wait_for_unit("dulynoted-sync.service")
        machine.succeed("systemctl is-active dulynoted.service")
        machine.succeed("systemctl is-active dulynoted-sync.service")

    with subtest("the binary carries the path, and the service holds it"):
        version = machine.succeed("dulynoted --version")
        assert "db=${dbPath}" in version, version
        machine.succeed("test -e ${dbPath}")
        machine.succeed("test -e /var/lib/dulynoted/serve.lock")
        machine.succeed("test alice = \"$(stat -c %U ${dbPath})\"")

    with subtest("b: stats with no --db and no environment names the served store"):
        stats = json.loads(machine.succeed(ALICE + " dulynoted stats --json"))
        assert stats["db"] == "${dbPath}", stats
        assert stats["dbSource"] == "built-in", stats
        assert stats["served"] is True, stats

    with subtest("c: a hostile environment changes nothing, and the code redeems"):
        paired = machine.succeed(HOSTILE + " dulynoted pair phone")
        match = re.search(r"^code (\S+)$", paired, re.MULTILINE)
        assert match, paired
        body = '{"code":"' + match.group(1) + '"}'
        status = machine.succeed(
            "curl -sS -o /tmp/pair.body -w '%{http_code}' -X POST "
            "-H 'Content-Type: application/json' --data-binary '" + body + "' "
            "http://127.0.0.1:8788/api/pair"
        )
        assert status == "200", status + " " + machine.succeed("cat /tmp/pair.body")
        answer = json.loads(machine.succeed("cat /tmp/pair.body"))
        assert answer["device"] == "phone", answer
        devices = machine.succeed(ALICE + " dulynoted device list")
        assert re.search(r"^phone ", devices, re.MULTILINE), devices

    with subtest("d: nothing was created anywhere else"):
        machine.fail("test -e /home/alice/.local/share/dulynoted")
        machine.fail("test -e /tmp/decoy")
        machine.succeed('test -z "$(find /home/alice -name notes.db)"')

    with subtest("e: sync id reads the daemon's key and mints no other identity"):
        sync_id = machine.succeed(ALICE + " dulynoted-sync id").strip()
        logged = machine.succeed(
            "journalctl -u dulynoted-sync.service -o cat | grep -oE 'id [0-9a-f]{64}' | head -n 1"
        )
        assert sync_id in logged, sync_id + " vs " + logged
        keys = machine.succeed("find /var /home /run /tmp -xdev -name sync.key").split()
        assert keys == ["/var/lib/dulynoted/sync.key"], keys

    # A refusal is one line on stderr, so the checks below read it there.
    with subtest("f: a second serve on the same database refuses"):
        refused = machine.fail(
            "timeout 30 " + ALICE + " dulynoted serve --bind 127.0.0.1:8799 2>&1"
        )
        assert "another dulynoted serve already has this database" in refused, refused

    with subtest("g: root is refused the store and leaves nothing behind"):
        refused = machine.fail("dulynoted stats 2>&1")
        assert "owned by another user" in refused, refused
        machine.succeed('test -z "$(find /var/lib/dulynoted ! -user alice)"')
        machine.succeed('systemctl is-active dulynoted.service dulynoted-sync.service')

    with subtest("h: pair refuses a database no service is holding"):
        machine.succeed("systemctl stop dulynoted.service")
        refused = machine.fail(ALICE + " dulynoted pair other 2>&1")
        assert "no dulynoted service is serving" in refused, refused
  '';
}
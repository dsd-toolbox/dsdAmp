[dsdamp](../README.md) › Headless daemon

# Headless daemon

`dsdamp-cli serve --headless` runs one player on a machine without a screen. Front ends on
other machines pair with it over [the control transport](control-remote.md). It needs no
terminal and no standard input, writes its log to standard error, and runs until SIGINT or
SIGTERM.

```sh
dsdamp-cli serve --headless --output system
```

The log starts with the addresses and the pairing code:

```text
dsdamp-cli: listen 127.0.0.1:57056
dsdamp-cli: pairing 135790
dsdamp-cli: output system output
```

| Option | Meaning |
|---|---|
| `--output`, `--device`, `--zone` | Where it plays, as for `play`. The default is the null output, which plays nothing. |
| `--bind ADDR` | The control address. The default is `127.0.0.1:57056`: this machine only. |
| `--code CODE` | A fixed six-digit code. Without it there is a new one at each start. Other users of the machine can see a command line, so prefer the generated code where that matters. |
| `--advertise NAME` | Publish the listener over mDNS. |
| `--mpd ADDR`, `--root DIR` | Also serve [the MPD subset](mpd-protocol.md), with `DIR` as its library. |

Without `--headless`, `serve` takes the same options, prints the first lines on standard
output, and also stops on `q` or at the end of standard input.

## Who can control it

Every client of the control address pairs with the code first, on the loopback interface too.
A paired client can play any file the daemon's user can read, so run it as a user that reads
the music and little else. The connection is not encrypted: anyone who can read the network
traffic sees the code and the secret. Use `--bind` with a network address on a network you
trust, or keep the loopback address and reach it through an SSH tunnel or a VPN:

```sh
ssh -N -L 57056:127.0.0.1:57056 music-box
dsdamp-cli remote --addr 127.0.0.1:57056 --code 135790
```

The MPD protocol here has no pairing. `--mpd` therefore takes a loopback address only, and
refuses any other. Every user and program on the machine can use it.

Paired clients are remembered until the daemon stops. After a restart they pair again.

## Stopping

The first SIGINT or SIGTERM closes the connections, stops the music and releases the output.
The exit status is 0. When that takes more than 5 seconds, for example because a network share
went away, the daemon exits with status 1. A second signal ends it at once. A port that is
taken, a bad address or an output that can't be opened ends it at the start with a message and
status 1.

A client that disconnects does not stop the music.

## systemd user unit

An example, not installed by any package. Save it as `~/.config/systemd/user/dsdamp.service`
and change the path of the program and the options:

```ini
[Unit]
Description=dsdamp music player
Documentation=https://github.com/dsd-toolbox/dsdamp/blob/main/docs/daemon.md
After=sound.target pipewire.service

[Service]
Type=exec
ExecStart=/usr/bin/dsdamp-cli serve --headless --output system
Restart=on-failure
RestartSec=5
TimeoutStopSec=10

# The music is read; nothing outside the runtime and temporary folders is written.
ProtectSystem=strict
ProtectHome=read-only
PrivateTmp=yes
UMask=0077

NoNewPrivileges=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
ProtectControlGroups=yes
ProtectKernelTunables=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
RestrictNamespaces=yes
RestrictSUIDSGID=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallErrorNumber=EPERM

# A paired client can fill the queue; keep that from taking the machine down.
MemoryMax=1G
TasksMax=128

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now dsdamp
journalctl --user -u dsdamp    # the address and the pairing code
loginctl enable-linger         # start at boot, without a login
```

- A user service can hide folders only where the kernel allows unprivileged user namespaces.
  If the unit fails with `status=226/NAMESPACE`, remove `ProtectSystem`, `ProtectHome`,
  `PrivateTmp`, `ProtectControlGroups` and `ProtectKernelTunables`.
- Options that drop capabilities, such as `CapabilityBoundingSet` and `ProtectKernelModules`,
  are left out: a user manager may not be allowed to apply them, and the process has no
  capabilities to drop.
- `PrivateDevices` is left out because the system output may open the sound device itself.
- `--output roon` saves its pairing under `~/.config/dsdamp`. Create that folder and add
  `ReadWritePaths=%h/.config/dsdamp`.
- `AF_NETLINK` lists the network interfaces, for `--advertise` and the network speakers.

The unit was checked with `systemd-analyze --user verify` only. It has not been run under a user
manager with a real sound device.

## What the tests stand in for

The tests start the daemon on the loopback interface with the null output, pair, play a
generated file, change settings, disconnect while it plays and stop it with SIGTERM. They do
not open a DAC, a sound server or another machine.

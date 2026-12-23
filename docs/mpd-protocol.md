[dsdamp](../README.md) › MPD protocol

# MPD protocol subset

`dsdamp-control`'s [`mpd`](../crates/dsdamp-control/src/mpd/mod.rs) module lets another app drive
the [control API](control-api.md) with a subset of the MPD text protocol. The listener does
not carry audio. Playback stays on the output this machine already opened.

## What the tests stand in for

The tests bind the loopback interface and play into the null output. That stands in for
another app on this machine, and for a DAC. It does not open a DAC. A real DAC, tracked in
[issue #7](https://github.com/dsd-toolbox/dsdAmp/issues/7), is what still has to confirm native
DSD, bit order, channel mapping and a listen on hardware.

`add` and `lsinfo` only see files under `--root`. A path with `..`, a leading `/`, a backslash
or a decoded escape that leaves that directory is rejected. This is not a renderer that pulls
a URI from another machine. An OpenHome renderer is a later piece of work.

## Listener

`dsdamp-cli mpd` listens. The default address is `127.0.0.1:6600`. The default output is the
null output, the same stand-in as the tests. `--output system` uses the system output. Neither
is a real-DAC check. The greeting is `OK MPD 0.21.0`. `commands` lists what is implemented.

The protocol has no pairing: whoever reaches the address controls the player, so leave it on the
loopback interface. [The daemon](daemon.md) serves it beside the paired transport with
`serve --mpd`, on a loopback address only. A line that starts an HTTP request closes the
connection, so a web page open on this machine can't send commands in a request body.

The command prints `listen` and, when `--root` is set, `library`. Type `q` to stop.

## Commands

One line, then `key: value` lines, then `OK` or `ACK [code@index] {command} message`. A line
longer than 4096 bytes closes the connection. A command list holds at most 64 commands.
`idle` is not part of a list. During `idle`, only `noidle` is read; any other line cancels
the wait with an `ACK`.

| Command | Effect |
|---|---|
| `ping` | `OK`. |
| `status` | Volume 0–100 (100 is unity, 0 is the −80 dB floor, and muted reports 0), repeat, random, single, playlist version, length, `play` / `pause` / `stop`. |
| `currentsong`, `playlistinfo [pos]` | Queue text. `Id` is the position plus one. It is not stable across edits. At most 1024 entries. |
| `lsinfo [path]` | One directory level under `--root`. Symlinks are skipped. |
| `add path` | Append one file under `--root`. Does not start playback. |
| `clear` | Remove the queue. |
| `play [pos]` | Resume, or start that position. |
| `pause [0\|1]` | Absent or `1` pauses. `0` resumes. |
| `stop`, `next`, `previous` | The same control-API commands. |
| `seek pos seconds` | Seek the current entry only. Another position is an `ACK`. |
| `seekcur [+|-]seconds` | Seek the current entry. A leading `+` or `-` is relative. |
| `setvol 0-100` | Volume. `0` mutes. Any other value clears mute. |
| `repeat 0\|1`, `random 0\|1`, `single 0\|1` | Repeat, shuffle, and repeat-one. |
| `commands` | This table. |
| `command_list_begin` / `command_list_ok_begin` … `command_list_end` | Run several commands. `command_list_ok` prints `list_OK` after each. The first failure stops the list. |
| `idle [subsystems]` | Wait until the player changes, then `changed:` for `player`, `playlist`, `mixer` and `options`. A change reports those four rather than a precise diff. `noidle` cancels. |

`consume`, library search and a tag database are not implemented. An unknown command is
`ACK [5@0]`.

## Limits

1024 queue entries. 1024 names in one `lsinfo`. 8 clients. Song ids are not stable. The
playlist version increments when the queue's paths change.

[dsdamp](../README.md) › Control transport

# Control transport

`dsdamp-control`'s [`remote`](../crates/dsdamp-control/src/remote/mod.rs) module carries the
[control API](control-api.md) over TCP. A front end on another machine pairs with the playing
machine, then sends the same commands an in-process front end sends. The transport does not
carry audio. Playback stays on the output the playing machine already opened.

## What the tests stand in for

The tests bind the loopback interface and play into the null output. That stands in for a
remote front end on another machine. It does not open a DAC. A real DAC, tracked in
[issue #7](https://github.com/dsd-toolbox/dsdAmp/issues/7), is what still has to confirm native
DSD, bit order, channel mapping and a listen on hardware. mDNS is not part of the loopback
test. Another machine on the LAN also needs multicast to reach the advertisement.

## Listener

`dsdamp-cli serve` listens. The default address is `127.0.0.1:57056`. A port of 0 picks a free
port. The command prints:

```text
listen 127.0.0.1:57056
pairing 135790
```

The pairing code is six digits. It is shown on the playing machine. It is not put in the mDNS
record. `--advertise NAME` publishes the listener. Without it, nothing is advertised, and a
client needs the address.

`--output` chooses where this machine plays. The default is the null output, the same stand-in
as the tests. `--output system` uses the system output. Neither is a real-DAC check.

`dsdamp-cli remote --addr HOST:PORT --code CODE` sends the same keys as `play`.
`dsdamp-cli remotes` lists advertisements for two seconds.

## Frames

A frame is a little-endian `u32` length and then that many bytes of JSON. The length is from 1
to 262144. A larger length, a length of 0, or JSON that is not one of the messages below closes
the connection. The decoder does not allocate to match a hostile length.

The JSON object has an `op` field:

| `op` | Direction | Meaning |
|---|---|---|
| `hello` | client to listener | `api` is the control API version. `token`, when present, is a secret from an earlier pairing. |
| `challenge` | listener to client | A code is required. |
| `pair` | client to listener | `code` is the six digits. |
| `paired` | listener to client | `token` is the secret for the next connection. |
| `reject` | listener to client | `why` is a short reason. The connection then closes. |
| `cmd` | client to listener | `cmd` is a command, only after pairing. |
| `state` | listener to client | `state` is the player after pairing or after a command. |
| `event` | listener to client | `event` is a report the player pushed. |
| `bye` | client to listener | The client is done. |

An unpaired client has five seconds to pair. Four bad codes on one connection close it. Eight
bad codes on the listener pause pairing for five seconds. A command before pairing is rejected.

The secret is 32 random bytes, hex-encoded. The listener remembers 32 of them. A wrong secret
is treated as unpaired, so the client can still present the code.

## Commands

`cmd` is `{"do": "..."}`. The names are the control API's commands: `open` (`paths`), `play`,
`pause`, `toggle_pause`, `stop`, `next`, `previous`, `seek` (`ms`), `play_index` (`index`),
`enqueue` (`paths`), `remove` (`indexes`), `move` (`from`, `to`), `set_volume` (`db`),
`set_balance` (`balance`), `set_mute` (`mute`), `set_shuffle` (`on`), `toggle_shuffle`,
`set_repeat` (`mode` of `off`, `all` or `one`), `cycle_repeat`, `set_eq_enabled` (`on`),
`set_preamp` (`db`), `set_eq_band` (`band`, `db`), `set_eq_preset` (`preset` of `flat`, `rock`,
`pop`, `jazz` or `classical`).

One command carries at most 256 paths, and each path is at most 4096 bytes. An empty path is
rejected.

## State

`state` carries `status` (`stopped`, `playing`, `paused`), `queue`, `queue_total`, `index`,
`title`, `position_ms`, `volume_db`, `balance`, `muted`, `shuffle`, `repeat`, `gain_applied`,
`renderer`, `equalizer_on`, `preamp_db` and `bands_db`. `queue` is at most the first 256 paths.
`queue_total` is the real length. The visualiser is not on this transport. A front end in the
same process still reads it from the control API.

## Discovery

The DNS-SD type is `_dsdamp._tcp.local.`. The instance name is the `--advertise` name: 1 to 63
printable ASCII characters, without `.` or `\`. The TXT record has `api` (the control API
version) and `name`. It does not have the pairing code or the secret.

## Not in this version

Control API version 3 commands and state fields (`SetBitPerfect`, `SetHeadroom`,
`SetFixedVolume`, `bit_perfect`, `headroom_db`, `fixed_volume` and `feed`) are not carried on
this TCP transport yet. The full-screen terminal UI does not drive this transport yet. `remote`
is the command-line keys only. A security review of the parser is still open. A listen on a real
DAC is still issue #7.

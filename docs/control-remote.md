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

`--headless` runs the listener as [a daemon](daemon.md): no terminal, until SIGINT or SIGTERM.

`dsdamp-cli remote --addr HOST:PORT --code CODE` sends the same keys as `play`.
`dsdamp-cli remotes` lists advertisements for two seconds.

## Frames

A frame is a little-endian `u32` length and then that many bytes of JSON. The length is from 1
to 262144. A larger length, a length of 0, or JSON that is not one of the messages below closes
the connection. The decoder does not allocate to match a hostile length.

The JSON object has an `op` field:

| `op` | Direction | Meaning |
|---|---|---|
| `hello` | client to listener | `api` is the oldest control API version the client can use: 3. `token`, when present, is a secret from an earlier pairing. |
| `challenge` | listener to client | A code is required. |
| `pair` | client to listener | `code` is the six digits. |
| `paired` | listener to client | `token` is the secret for the next connection. |
| `reject` | listener to client | `why` is a short reason. The connection then closes. |
| `cmd` | client to listener | `cmd` is a command, only after pairing. |
| `state` | listener to client | `state` is the player after pairing, after a command or after `details`. |
| `details` | client to listener | The client reads [the details](#details). The answer is a `state`. |
| `event` | listener to client | `event` is a report the player pushed. |
| `bye` | client to listener | The client is done. |

An unpaired client has five seconds to pair. Four bad codes on one connection close it. Eight
bad codes on the listener pause pairing for five seconds, and each further eight for twice as
long as before, up to five minutes, until a client pairs. A paired client is not affected. A
command before pairing is rejected.

The secret is 32 random bytes, hex-encoded. The listener remembers the 32 newest until it stops.
A wrong secret
is treated as unpaired, so the client can still present the code.

The connection is not encrypted. The code and the secret can be read by anyone who can read the
traffic, so use a network you trust, an SSH tunnel or a VPN.

A listener serves 8 connections at once. It drops one that does not take its data within five
seconds. A paired connection that has been silent for 30 seconds gets a `position` event, so
one whose client lost its network is found and closed.

A paired client names files on the playing machine, and can play any regular file the player's
user can read. A named pipe or a device is refused.

## Older and newer peers

A listener takes a `hello` with an `api` from 3 up to its own control API version. A client says
3, the version of the frames as first released, and finds out the rest by asking:

- A client that can read the details sends `details` once after pairing. From then on every
  `state` it gets carries them. A listener from before the details closes the connection on
  that frame; the client then connects again with its secret and does without. The commands
  marked "with details" below are refused in the client, and nothing is sent.
- A client from before the details never asks, and gets the state it always got.
- Inside `details` an unknown field is skipped and a missing one takes its default, so a later
  version can add fields. Everywhere else an unknown field, `op` or command name closes the
  connection. `details.api` is the listener's control API version: a client checks it before it
  sends a command added after version 3.

## Commands

`cmd` is `{"do": "..."}`. The names are the control API's commands: `open` (`paths`), `play`,
`pause`, `toggle_pause`, `stop`, `next`, `previous`, `seek` (`ms`), `play_index` (`index`),
`enqueue` (`paths`), `remove` (`indexes`), `move` (`from`, `to`), `set_volume` (`db`),
`set_balance` (`balance`), `set_mute` (`mute`), `set_shuffle` (`on`), `toggle_shuffle`,
`set_repeat` (`mode` of `off`, `all` or `one`), `cycle_repeat`, `set_eq_enabled` (`on`),
`set_preamp` (`db`), `set_eq_band` (`band`, `db`), `set_eq_preset` (`preset` of `flat`, `rock`,
`pop`, `jazz` or `classical`).

With details: `set_bit_perfect` (`on`), `set_headroom` (`db`), `set_fixed_volume` (`on`),
`set_peak_guard` (`on`) and `set_sacd_area` (`area` of `stereo` or `multichannel`).

A decibel or balance value outside its range is clamped to it. A number that does not fit a
32-bit float, an unknown band, mode, preset or area, or a value of the wrong type closes the
connection. Every control API command is carried. A new one has to be: a test fails until it is
carried or listed as not carried.

One command carries at most 256 paths, and each path is at most 4096 bytes. An empty path is
rejected.

## State

`state` carries `status` (`stopped`, `playing`, `paused`), `queue`, `queue_total`, `index`,
`title`, `position_ms`, `volume_db`, `balance`, `muted`, `shuffle`, `repeat`, `gain_applied`,
`renderer`, `equalizer_on`, `preamp_db` and `bands_db`. `queue` is at most the first 256 paths,
and fewer when long paths would not fit in a frame. `queue_total` is the real length. The visualiser is not on this transport. A front end in the
same process still reads it from the control API.

### Details

`details` in a `state` carries the rest:

| Field | Meaning |
|---|---|
| `api` | The listener's control API version. |
| `bit_perfect`, `headroom_db`, `fixed_volume`, `sacd_area` | The version 3 settings. |
| `peak_guard` | The true-peak guard is on. |
| `clipped_samples` | Samples clipped to full scale on the current stream. A rising count does not push a state by itself; send `details` again to read it. |
| `guard` | What the true-peak guard has done on the current stream: `active`, `limited_frames`, `reduction_db` (now), `max_reduction_db`, `true_peak_db` (absent before any sound). Like `clipped_samples`, it does not push a state by itself. |
| `feed` | The read-ahead report: `mount` (`local`, `smb`, `nfs`, `sacdfs`, `other`), `stalls`, `stall_wait_ms`, `buffered_bytes`, `target_ms`, `byte_cap`. |
| `track` | The current track: `artist`, `container`, `encoding` (`dsd` or `pcm`), `source_rate`, `channels`, `rate`, `duration_ms`, `converted`, `bit_depth`, `bit_rate_bps`. |
| `output` | Where it plays: `device`, `format`, `rate`, `resampled_from`, `mixer` (`none`, `known`, `may_resample`, `unknown`), `mixer_rate`, `delivery` (`pcm` or `dsd`). |
| `queue_meta` | `index`, `title`, `artist` and `duration_ms` of the entries in `queue` whose container names them, such as SACD ISO tracks. Fewer when they would not fit in a frame. |

Titles, artists and device names in the details are cut at 256 bytes.

## Discovery

The DNS-SD type is `_dsdamp._tcp.local.`. The instance name is the `--advertise` name: 1 to 63
printable ASCII characters, without `.` or `\`. The TXT record has `api` (the control API
version) and `name`. It does not have the pairing code or the secret.

## Not in this version

The full-screen terminal UI does not drive this transport yet. `remote` is the command-line
keys only. A listen on a real DAC is still
issue #7.

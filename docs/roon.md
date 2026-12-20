[dsdamp](../README.md) › Roon output

# Roon output

dsdamp can play to a Roon zone through the user's own Roon Core using Roon's official
extension API (`SOOD` discovery, `MOO/1` over WebSocket, `com.roonlabs.audioinput:1`, and
`com.roonlabs.transport:2`). RAAT is not used or reverse-engineered, and no JavaScript is
vendored.

## Usage

List discovered Cores (Roon is omitted silently if no Core responds):

```sh
dsdamp-cli speakers
```

Play to a zone:

```sh
dsdamp-cli play --output roon --zone "Study" track.flac
```

You can also start the terminal UI against a Roon zone:

```sh
dsdamp-cli tui --output roon --zone "Study" track.flac
```

## Pairing

On the first connection to a Core, dsdamp registers as an extension named `dsdamp` and waits up
to 60 seconds for approval. Open **Settings > Extensions** in Roon and click **Enable** next to
`dsdamp`.

Once approved, the Core returns a pairing token that dsdamp saves in its config directory:

- Linux / Unix: `$XDG_CONFIG_HOME/dsdamp/roon.json` (or `~/.config/dsdamp/roon.json`)
- macOS: `~/Library/Application Support/dsdamp/roon.json`
- Windows: `%APPDATA%\dsdamp\roon.json`

On Unix the file is written atomically with mode `0600`. Subsequent runs send the saved token
and connect without re-enabling. To unpair, disable or remove `dsdamp` in Roon Settings >
Extensions (or delete `roon.json`).

## Stream format and controls

- Tracks are encoded to 24-bit FLAC (up to 192 kHz) and served over HTTP by `dsdamp-netout`'s
  local `MediaServer`. Roon Core handles the zone's DSP and transport to the endpoint.
- DSD tracks are converted to PCM before encoding and labeled as `(DSD to PCM)` in the output
  status. Output is never bit-perfect.
- One `audioinput:1` session is reused across consecutive tracks until playback stops.
- Play and pause map onto `com.roonlabs.transport:2/control`. Stop ends the `audioinput:1`
  session. Next switches tracks inside the active session.
- Zone volume and mute are exposed through `com.roonlabs.transport:2/change_volume` and `mute`
  when the zone's output reports a non-fixed volume control. Fixed-volume zones refuse volume
  changes. Engine software gain is bypassed (`engine_gain()` is `false`).

## Limits and open checks

- Requires a reachable Roon Core on the same local network with UDP multicast port `9003`
  allowed. Cross-VLAN discovery and a manual `--core HOST:PORT` override are not yet added.
- Live testing against a real Roon Core is still needed to verify:
  - whether the Core accepts a growing FLAC stream without `Content-Length`, and
  - whether newer Roon Core builds accept a private IP literal in `media_url` or require a local
    hostname.
- Grouped zones with several independent output volumes currently control the first output in
  the zone that reports a non-fixed volume.
- Automated tests run against an in-process fake Core; no real Core is required in CI.

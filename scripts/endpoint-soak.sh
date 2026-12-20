#!/bin/bash
# Stereo DSD256 soak for dsdamp-endpoint.
#
# Bit rate 11289600, 2 channels, packing DSD_U8. Pass --seconds 7200 for the
# two-hour run. There is no default duration on listen, send or check.
#
# Two machines (a real gigabit run, or any run that stores the capture file):
#   ENDPOINT=dsdamp-endpoint scripts/endpoint-soak.sh listen --capture capture.raw --seconds 7200
#   ENDPOINT=dsdamp-endpoint scripts/endpoint-soak.sh send --connect ADDRESS:57055 --seconds 7200
#   ENDPOINT=dsdamp-endpoint scripts/endpoint-soak.sh check --capture capture.raw --seconds 7200
#
# One machine, no capture file stored (the nightly stand-in). `pair` listens and
# sends on 127.0.0.1 and compares the bytes through a pipe. 7200 seconds of this
# stream is 20321280000 bytes, which a hosted runner does not keep on disk.
#   ENDPOINT=dsdamp-endpoint scripts/endpoint-soak.sh pair --seconds 7200
# SOAK_SECONDS overrides a missing --seconds for `pair` only. The default is 7200.
#
# `pair` is a software stand-in: one runner, the sleep clock, no DAC. A real DAC
# adds the device clock, USB bit order, channel mapping and a second machine.
# Clock underruns are printed and do not fail `pair` (a shared runner wakes late).
# A buffer underrun or a capture mismatch fails it.
set -euo pipefail

endpoint=${ENDPOINT:-dsdamp-endpoint}
mode=${1:-}
if [[ $# -gt 0 ]]; then
    shift
fi

seconds=""
extra=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --seconds)
            if [[ $# -lt 2 ]]; then
                echo "endpoint-soak: --seconds needs a value" >&2
                exit 2
            fi
            seconds=$2
            shift 2
            ;;
        *)
            extra+=("$1")
            shift
            ;;
    esac
done

if [[ -z "$seconds" && "$mode" == "pair" ]]; then
    seconds=${SOAK_SECONDS:-7200}
fi

if [[ ! "$seconds" =~ ^[0-9]+$ || "$seconds" -lt 1 ]]; then
    echo "endpoint-soak: --seconds is required and must be at least 1 (the long run uses 7200)" >&2
    exit 2
fi

common=(--rate 11289600 --channels 2 --packing DSD_U8 --seconds "$seconds")

write_pair_result() {
    local result=$1 bytes=$2 buffer=$3 clock=$4 match=$5
    cat > soak-result.md <<EOF
## Endpoint soak (software stand-in)

One runner, 127.0.0.1, sleep clock, stereo DSD256 (\`DSD_U8\`). The capture is compared while it is written and is not stored. This stands in for two machines on gigabit and for a DAC. A real DAC adds the device clock, USB bit order, channel mapping and a second machine (#7).

- Seconds: ${seconds}
- Bytes: ${bytes}
- Buffer underruns: ${buffer}
- Clock underruns: ${clock} (reported; a late wake on a shared runner does not fail this job)
- Capture matches: ${match}
- Result: ${result}
EOF
}

run_pair() {
    local work fifo addr finished bytes buffer clock match result
    local listen_pid check_pid send_pid watchdog
    local listen_rc=0 check_rc=0 send_rc=0
    work=$(mktemp -d)
    fifo=$work/capture
    mkfifo "$fifo"
    cleanup() {
        [[ -n "${watchdog:-}" ]] && kill "$watchdog" 2>/dev/null || true
        [[ -n "${listen_pid:-}" ]] && kill "$listen_pid" 2>/dev/null || true
        [[ -n "${check_pid:-}" ]] && kill "$check_pid" 2>/dev/null || true
        [[ -n "${send_pid:-}" ]] && kill "$send_pid" 2>/dev/null || true
        wait 2>/dev/null || true
        rm -rf "$work"
    }
    trap cleanup RETURN

    "$0" listen --capture "$fifo" --listen 127.0.0.1:0 --seconds "$seconds" >"$work/listen.log" 2>&1 &
    listen_pid=$!
    local deadline=$((SECONDS + 120))
    while ! grep -q '^listening ' "$work/listen.log" 2>/dev/null; do
        if ! kill -0 "$listen_pid" 2>/dev/null; then
            echo "endpoint-soak: listener exited before it was ready" >&2
            cat "$work/listen.log" >&2 || true
            write_pair_result fail unknown unknown unknown no
            return 1
        fi
        if (( SECONDS > deadline )); then
            echo "endpoint-soak: listener did not become ready" >&2
            write_pair_result fail unknown unknown unknown no
            return 1
        fi
        sleep 0.2
    done
    addr=$(sed -n 's/^listening //p' "$work/listen.log")
    addr=${addr%%$'\n'*}
    if [[ -z "$addr" ]]; then
        echo "endpoint-soak: no listen address" >&2
        write_pair_result fail unknown unknown unknown no
        return 1
    fi

    # The reader must be blocked on the pipe before the listener opens it.
    "$0" check --capture "$fifo" --seconds "$seconds" >"$work/check.log" 2>&1 &
    check_pid=$!
    sleep 0.3
    "$0" send --connect "$addr" --seconds "$seconds" >"$work/send.log" 2>&1 &
    send_pid=$!

    # Build time is outside this wait. The margin covers a slow compare.
    (
        sleep $((seconds + 900))
        kill "$listen_pid" "$check_pid" "$send_pid" 2>/dev/null || true
    ) &
    watchdog=$!

    wait "$send_pid" || send_rc=$?
    wait "$listen_pid" || listen_rc=$?
    wait "$check_pid" || check_rc=$?
    kill "$watchdog" 2>/dev/null || true
    watchdog=""

    finished=$(grep '^finished ' "$work/listen.log" | tail -1 || true)
    bytes=$(sed -n 's/.*bytes=\([0-9][0-9]*\).*/\1/p' <<<"$finished")
    buffer=$(sed -n 's/.*buffer_underruns=\([0-9][0-9]*\).*/\1/p' <<<"$finished")
    clock=$(sed -n 's/.*clock_underruns=\([0-9][0-9]*\).*/\1/p' <<<"$finished")
    bytes=${bytes%%$'\n'*}
    buffer=${buffer%%$'\n'*}
    clock=${clock%%$'\n'*}
    bytes=${bytes:-unknown}
    buffer=${buffer:-unknown}
    clock=${clock:-unknown}
    if [[ "$check_rc" -eq 0 ]]; then
        match=yes
    else
        match=no
    fi
    echo "endpoint-soak: send=$send_rc listen=$listen_rc check=$check_rc $finished"
    if [[ -s "$work/send.log" ]]; then
        cat "$work/send.log"
    fi
    result=pass
    if [[ "$send_rc" -ne 0 || "$listen_rc" -ne 0 || "$check_rc" -ne 0 || "$buffer" != "0" || "$match" != yes ]]; then
        result=fail
    fi
    write_pair_result "$result" "$bytes" "$buffer" "$clock" "$match"
    [[ "$result" == pass ]]
}

case "$mode" in
    listen)
        # The binary waits for one stream. --seconds records the run length the operator chose.
        exec "$endpoint" listen --clock sleep --once "${extra[@]}"
        ;;
    send)
        exec "$endpoint" send "${common[@]}" "${extra[@]}"
        ;;
    check)
        exec "$endpoint" check "${common[@]}" "${extra[@]}"
        ;;
    pair)
        if [[ ${#extra[@]} -gt 0 ]]; then
            echo "endpoint-soak: pair takes only --seconds" >&2
            exit 2
        fi
        run_pair
        ;;
    *)
        echo "endpoint-soak: mode is listen, send, check or pair" >&2
        exit 2
        ;;
esac

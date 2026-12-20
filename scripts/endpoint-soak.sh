#!/bin/bash
# Lab soak for dsdamp-endpoint. CI does not run this.
#
# Stereo DSD256: bit rate 11289600, 2 channels, packing DSD_U8.
# One machine listens (aarch64, on gigabit). Another sends, then the capture is checked.
# Pass --seconds 7200 for the two-hour run. There is no default duration.
#
#   ENDPOINT=dsdamp-endpoint scripts/endpoint-soak.sh listen --capture capture.raw --seconds 7200
#   ENDPOINT=dsdamp-endpoint scripts/endpoint-soak.sh send --connect ADDRESS:57055 --seconds 7200
#   ENDPOINT=dsdamp-endpoint scripts/endpoint-soak.sh check --capture capture.raw --seconds 7200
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

if [[ ! "$seconds" =~ ^[0-9]+$ || "$seconds" -lt 1 ]]; then
    echo "endpoint-soak: --seconds is required and must be at least 1 (the lab run uses 7200)" >&2
    exit 2
fi

common=(--rate 11289600 --channels 2 --packing DSD_U8 --seconds "$seconds")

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
    *)
        echo "endpoint-soak: mode is listen, send or check" >&2
        exit 2
        ;;
esac

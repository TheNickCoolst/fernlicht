#!/usr/bin/env bash
# measure.sh — sample CPU % and RSS of a process over time.
#
# Usage:
#   scripts/measure.sh [options] <pid|name>
#
# Options:
#   -d SECONDS   total duration (default 30)
#   -i SECONDS   sample interval (default 1)
#   -o FILE      CSV output path (default ./measure-<name>-<timestamp>.csv)
#   -q           quiet: do not print the running CSV header to stderr
#   -h           help
#
# Works on macOS and Linux (ps -o %cpu=,rss= -p PID). If the argument is a
# number it is a PID; otherwise it is a process name matched with pgrep
# (all matching PIDs are sampled; the first PID is the target).
#
# CSV columns: timestamp_iso, unix_ms, pid, cpu_percent, rss_kib, rss_mib
set -u

duration=30
interval=1
out=""
quiet=0

usage() {
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
}

while getopts "d:i:o:qh" opt; do
    case "$opt" in
        d) duration="$OPTARG" ;;
        i) interval="$OPTARG" ;;
        o) out="$OPTARG" ;;
        q) quiet=1 ;;
        h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done
shift $((OPTIND - 1))

if [ $# -lt 1 ]; then
    usage >&2
    exit 2
fi

target="$1"

ps_sample() {
    # $1 = pid; prints "<cpu> <rss_kib>" or nothing if the process is gone.
    # On macOS ps prints one line; -o with "=" suppresses headers on both OSes.
    ps -o %cpu=,rss= -p "$1" 2>/dev/null | awk 'NF>=2 {print $1, $2; exit}'
}

resolve_pids() {
    if [[ "$target" =~ ^[0-9]+$ ]]; then
        echo "$target"
    else
        pgrep -x "$target" 2>/dev/null || pgrep -f "$target" 2>/dev/null || true
    fi
}

pids="$(resolve_pids)"
if [ -z "$pids" ]; then
    echo "measure.sh: no process matches '$target'" >&2
    exit 1
fi

now_ms() {
    # macOS date has no %N.
    if command -v python3 >/dev/null 2>&1; then
        python3 -c 'import time; print(int(time.time()*1000))'
    else
        echo $(( $(date +%s) * 1000 ))
    fi
}

if [ -z "$out" ]; then
    ts="$(date +%Y%m%d-%H%M%S)"
    out="./measure-${target//\//_}-${ts}.csv"
fi

if [ "$quiet" -eq 0 ]; then
    echo "timestamp_iso,unix_ms,pid,cpu_percent,rss_kib,rss_mib" >&2
fi
echo "timestamp_iso,unix_ms,pid,cpu_percent,rss_kib,rss_mib" > "$out"

end=$(( $(date +%s) + duration ))
while [ "$(date +%s)" -lt "$end" ]; do
    t_iso="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    t_ms="$(now_ms)"
    # Re-resolve by name in case the process restarted; keep PID fixed if numeric.
    pids="$(resolve_pids)"
    if [ -z "$pids" ]; then
        break
    fi
    for pid in $pids; do
        sample="$(ps_sample "$pid")"
        [ -z "$sample" ] && continue
        cpu="${sample%% *}"
        rss="${sample##* }"
        rss_mib="$(awk -v k="$rss" 'BEGIN { printf "%.2f", k / 1024 }')"
        line="${t_iso},${t_ms},${pid},${cpu},${rss},${rss_mib}"
        echo "$line" >> "$out"
        [ "$quiet" -eq 0 ] && echo "$line" >&2
    done
    sleep "$interval"
done

# Summary over all samples (first sample is included; CPU% is the average
# since the previous ps read on macOS/Linux, so with -i 1 it is a 1 s average).
if [ "$(wc -l < "$out")" -le 1 ]; then
    echo "measure.sh: no samples collected (process exited?)" >&2
    exit 1
fi

echo ""
echo "CSV: $out"
awk -F, 'NR > 1 {
    n++
    cpu_sum += $4; if ($4 > cpu_max) cpu_max = $4
    rss_sum += $6; if ($6 > rss_max) rss_max = $6
}
END {
    if (n > 0) {
        printf "Summary (n=%d samples, %s)\n", n, ARGV[1]
        printf "  CPU %%  mean=%.2f  max=%.2f\n", cpu_sum / n, cpu_max
        printf "  RSS MiB mean=%.2f  max=%.2f\n", rss_sum / n, rss_max
    }
}' "$out"

#!/usr/bin/env python3
"""A/B of streaming switches within one drive (common/liveFlags.h).

apr-ab.py run [seconds] [arm ...]   while the game runs: cycles the baseline and each arm, 30 s each, until Ctrl+C.
                                    An arm is "NAME=VALUE[,NAME=VALUE]"; without any, the ARMS below.
apr-ab.py report [log]              the log's last session by arm (needs KYTY_LOG_STREAMING_TIMING=1;
                                    KYTY_PKG_STATS=1 for the per-GB columns)
"""
import os, re, sys, time
from pathlib import Path

HOME = Path.home()
LIVE = Path(os.environ.get("XDG_CONFIG_HOME", HOME / ".config")) / "KytyPS5-Native/live"
LOG = Path(os.environ.get("XDG_DATA_HOME", HOME / ".local/share")) / "KytyPS5-Native/logs/PPSA01547.log"
ARMS = ["KYTY_APR_VIA_ALIAS=1", "KYTY_PKG_PREFETCH=0", "KYTY_PKG_CACHE_MB=1024"]


def run(seconds, arms):
    if LIVE.exists():
        sys.exit(f"{LIVE} exists: move it away first")
    arms = [""] + arms
    for i, arm in enumerate(arms):
        print(f"arm {i + 1}: {arm or 'baseline'}")
    try:
        while True:
            for i, arm in enumerate(arms):
                temporary = LIVE.with_name("live.tmp")
                temporary.write_text("".join(f"{line}\n" for line in [f"KYTY_AB={i + 1} # {arm or 'baseline'}", *filter(None, arm.split(","))]))
                temporary.replace(LIVE)
                print(time.strftime("%H:%M:%S"), arm or "baseline", flush=True)
                time.sleep(seconds)
    except KeyboardInterrupt:
        pass
    finally:
        LIVE.unlink(missing_ok=True)


def number(name, line):
    m = re.search(rf"(?<![\w.-]){re.escape(name)}=([\d.]+)", line)
    return float(m[1]) if m else 0.0


def report(log):
    lines = log.read_text(errors="replace").splitlines()
    start = max((i for i, l in enumerate(lines) if l.startswith("system: kernel")), default=0)
    counters = "read_bytes decoded_bytes cpu_ms io_ms copy_ms majflt".split()
    names, rows, window, last, previous = {}, {}, {}, None, None
    for line in lines[start:]:
        if m := re.search(r"\[live\] now: .*?KYTY_AB=(\d+)", line):
            names[int(m[1])] = " ".join(sorted(x for x in line.split("now: ")[1].split() if not x.startswith("KYTY_AB="))) or "baseline"
        elif line.startswith(("[apr-workers]", "[cpu-threads]", "[amm-phases]", "[streaming-io]")):
            window[line[1:line.index("]")]] = line
        elif line.startswith("[pkg-stats] periodic"):
            now = {k: number(k, line) for k in counters}
            if last:
                window["pkg"] = {k: now[k] - last[k] for k in counters}
            last = now
        elif line.startswith("[streaming]") and " APR " in line:
            arm = int(number("ab", window.get("apr-workers", "")))
            # A window in which the arm changed counts for neither; only windows under load say anything.
            if arm and arm == previous and number("submission_avg", line) >= 100:
                rows.setdefault(arm, []).append((line, dict(window)))
            previous = arm
    if not rows:
        sys.exit("no loaded windows with an arm (KYTY_AB) in the last session")
    columns = "windows MB/s latency_ms subs/s disk_MB/s | cpu_cores:apr guest | s/GB:cpu io copy dec/req majflt/GB | tlb/s idle"
    print(columns)
    for arm, data in sorted(rows.items()):
        n = len(data)
        seconds = sum(number("window", s) for s, _ in data)
        count = sum(number("submissions", s) for s, _ in data)
        mean = lambda key, name: sum(number(name, w.get(key, "")) for _, w in data) / n
        pkg = {k: sum(w.get("pkg", {}).get(k, 0) for _, w in data) for k in counters}
        gb = pkg["read_bytes"] / 1e9 or float("inf")
        print(f"arm {arm}: {names.get(arm, 'see live.log')}")
        print(f"  {n:>5} {sum(number('bytes', s) for s, _ in data) / seconds / 1e6:>5.0f} "
              f"{sum(number('submissions', s) * number('submission_avg', s) for s, _ in data) / count:>10.0f} {count / seconds:>6.0f} "
              f"{mean('streaming-io', 'disk'):>9.0f} | {mean('cpu-threads', 'kyty-apr') / 5000:>5.2f} {mean('cpu-threads', 'kyty_emulator') / 5000:>5.2f} | "
              f"{pkg['cpu_ms'] / 1e3 / gb:>5.2f} {pkg['io_ms'] / 1e3 / gb:>5.2f} {pkg['copy_ms'] / 1e3 / gb:>5.2f} "
              f"{pkg['decoded_bytes'] / 1e9 / gb:>5.2f} {pkg['majflt'] / gb:>7.0f} | "
              f"{mean('amm-phases', 'tlb_shootdowns'):>6.0f} {mean('apr-workers', 'idle'):>4.2f}")


if len(sys.argv) > 1 and sys.argv[1] == "run":
    rest = sys.argv[2:]
    seconds = float(rest.pop(0)) if rest and rest[0].replace(".", "").isdigit() else 30
    run(seconds, rest or ARMS)
elif len(sys.argv) > 1 and sys.argv[1] == "report":
    report(Path(sys.argv[2]) if len(sys.argv) > 2 else LOG)
else:
    sys.exit(__doc__)

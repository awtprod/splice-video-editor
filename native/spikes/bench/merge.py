"""Merge GPUI's per-frame "frame duration" lines (ZED_MEASUREMENTS=1 on stderr) into a
results file's work_ms, using the SPLICE-BENCH step markers the driver prints.

python3 merge.py results.json stderr.log
"""
import json, re, sys

def stats(v):
    if not v:
        return {"count": 0, "mean": 0, "p50": 0, "p95": 0, "p99": 0, "max": 0}
    v = sorted(v)
    pick = lambda q: v[round((len(v) - 1) * q)]
    return {"count": len(v), "mean": sum(v) / len(v), "p50": pick(.5), "p95": pick(.95), "p99": pick(.99), "max": v[-1]}

def ms(text):
    # Rust's Duration Debug: "850.3µs", "1.25ms", "1.0s". A console code page may mangle "µ".
    m = re.match(r"([\d.]+)(\D*)$", text.strip())
    if not m:
        return None
    n, u = float(m.group(1)), m.group(2)
    scale = {"ns": 1e-6, "ms": 1, "s": 1000}.get(u, 1e-3 if u.endswith("s") else None)
    return None if scale is None else n * scale

results, log = sys.argv[1], sys.argv[2]
per_step, current, order = {}, None, []
for line in open(log, encoding="utf-8", errors="replace"):
    if line.startswith("SPLICE-BENCH step-start "):
        current = line.split()[-1]
        order.append(current)
        per_step.setdefault(len(order) - 1, [])
    elif line.startswith("SPLICE-BENCH step-end "):
        current = None
    elif current and line.startswith("frame duration: "):
        v = ms(line[len("frame duration: "):])
        if v is not None:
            per_step[len(order) - 1].append(v)
d = json.load(open(results))
# Results skip the warmup step; align by order of the non-warmup steps.
measured = [i for i, name in enumerate(order) if name != "warmup"]
for step, i in zip(d["steps"], measured):
    step["work_ms"] = stats(per_step.get(i, []))
d["work_ms_source"] = "GPUI ZED_MEASUREMENTS 'frame duration' (window draw: layout, paint, scene submit)"
json.dump(d, open(results, "w"), indent=2)

"""Read only: half-hourly memory gauges of the run, and what the slope goes with.
Prints rounded numbers only. Usage: qual_mem.py CLONE REPORT"""
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1] + "/docs/soak/tools")
import analyze_cr as a
rows = [r for r in a.load_rows(Path(sys.argv[2]) / "run", "comb") if r["snap"]]
start = rows[-1]["e"] - 86400
rows = [r for r in rows if r["e"] >= start - 1800]
G = ["mem_rss_anon_bytes", "mem_mimalloc_committed_bytes", "mem_sqlite_bytes", "dht_sample_spill_slots",
     "dht_sample_cooling", "torrents", "search_index_bytes", "search_segments", "fetch_active"]
M = 1048576
hour = lambda r: (r["e"] - start) / 3600
private = lambda r: r["row"].get("private_bytes")
mean = lambda v: sum(v) / len(v) if v else float("nan")
print("half_hour private min max |", *G)
for k in range(48):
    w = [r for r in rows if k / 2 <= hour(r) < (k + 1) / 2]
    p = [private(r) / M for r in w if a.number(private(r))]
    out = [mean([v for v in (a.get(r["snap"], n) for r in w) if v is not None]) for n in G]
    print(k / 2, *(f"{x:.5g}" for x in (mean(p), min(p), max(p))), "|",
          *(f"{x / M if n.endswith('_bytes') else x:.5g}" for n, x in zip(G, out)))
def fit(cols, y):
    """Least squares with a constant, by normal equations; standard errors as usual."""
    X = [[1.0, *c] for c in cols]; k = len(X[0]); n = len(X)
    A = [[sum(x[i] * x[j] for x in X) for j in range(k)] + [float(i == j) for j in range(k)] for i in range(k)]
    for i in range(k):
        p = max(range(i, k), key=lambda r: abs(A[r][i])); A[i], A[p] = A[p], A[i]
        A[i] = [v / A[i][i] for v in A[i]]
        for r in range(k):
            if r != i: A[r] = [u - A[r][i] * v for u, v in zip(A[r], A[i])]
    inv = [row[k:] for row in A]
    b = [sum(inv[i][j] * sum(x[j] * v for x, v in zip(X, y)) for j in range(k)) for i in range(k)]
    s2 = sum((v - sum(p * q for p, q in zip(b, x))) ** 2 for x, v in zip(X, y)) / (n - k)
    return [(b[i], (s2 * inv[i][i]) ** 0.5) for i in range(1, k)]
def show(cols, y):
    try:
        return " ".join(f"{b:.4g}+-{e:.2g}" for b, e in fit(cols, y))
    except (IndexError, ZeroDivisionError):
        return "none"
for lo, hi in ((2, 12), (12, 18), (18, 24), (12, 24), (6, 24)):
    w = [r for r in rows if lo <= hour(r) <= hi and a.number(private(r)) and a.get(r["snap"], "torrents")]
    y = [private(r) / M for r in w]; h = [hour(r) - lo for r in w]
    t = [a.get(r["snap"], "torrents") / 1000 for r in w]; t = [v - t[0] for v in t]
    seg = [a.get(r["snap"], "search_segments") or 0 for r in w]
    print(f"hours {lo}-{hi}: per hour {show([[v] for v in h], y)} | per 1000 torrents {show([[v] for v in t], y)}"
          f" | hour and 1000 torrents {show(list(zip(h, t)), y)} | hour and segments {show(list(zip(h, seg)), y)}")

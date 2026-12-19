"""Board Wi-Fi throughput: GET /bench (board -> PC) and POST /bench (PC -> board).

    python scripts/wifi_speed.py [--host 192.168.1.7] [--kb 2048] [--runs 3]

X-OTA-Pass from the OTA_PASS environment variable, else settings.h (the
password is never printed). Prints Mbit/s per run and the median.
"""
import argparse
import http.client
import os
import statistics
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from layout_upload import find_ota_pass  # noqa: E402


def down(host, pw, kb):
    c = http.client.HTTPConnection(host, 80, timeout=60)
    t0 = time.perf_counter()
    c.request("GET", f"/bench?kb={kb}", headers={"X-OTA-Pass": pw})
    r = c.getresponse()
    if r.status != 200:
        raise SystemExit(f"GET /bench: {r.status} {r.read()[:80]!r}")
    n = 0
    while True:
        b = r.read(65536)
        if not b:
            break
        n += len(b)
    dt = time.perf_counter() - t0
    c.close()
    return n * 8 / dt / 1e6


def up(host, pw, kb):
    body = b"x" * (kb * 1024)
    c = http.client.HTTPConnection(host, 80, timeout=60)
    t0 = time.perf_counter()
    c.request("POST", "/bench", body=body, headers={"X-OTA-Pass": pw, "Content-Type": "application/octet-stream"})
    r = c.getresponse()
    txt = r.read().decode(errors="replace").strip()
    dt = time.perf_counter() - t0
    c.close()
    if r.status != 200:
        raise SystemExit(f"POST /bench: {r.status} {txt[:80]}")
    return len(body) * 8 / dt / 1e6


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="192.168.1.7")
    ap.add_argument("--kb", type=int, default=2048)
    ap.add_argument("--runs", type=int, default=3)
    a = ap.parse_args()
    repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    pw = os.environ.get("OTA_PASS") or find_ota_pass(repo)
    if not pw:
        raise SystemExit("no OTA_PASS")
    for name, fn in (("board -> PC", down), ("PC -> board", up)):
        v = []
        for _ in range(a.runs):
            v.append(fn(a.host, pw, a.kb))
            time.sleep(0.3)
        print(f"{name}: {' '.join(f'{x:.1f}' for x in v)} Mbit/s, median {statistics.median(v):.1f} ({a.kb} KB each)")


if __name__ == "__main__":
    main()

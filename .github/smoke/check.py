"""Smoke-test check: did the installed app start, connect and fetch real data?

Usage: python check.py <app log file> <terminal.db path>
Passes when the log shows both exchange feeds connected and the app has
saved chart candles (which only happens after the UI asked the Rust core
for history and the core fetched it from the exchange).
"""
import sqlite3
import sys

log_path, db_path = sys.argv[1], sys.argv[2]
log = open(log_path, encoding="utf-8", errors="replace").read()
print("---- app log (last 40 lines) ----")
print("\n".join(log.splitlines()[-40:]))
print("---------------------------------")

checks = {
    "coinbase feed connected": "coinbase connected" in log,
    "kraken feed connected": "kraken connected" in log,
    "no crash (panic) in log": "panicked" not in log,
    "no errors from the screen (UI)": " ui: " not in log,
}
try:
    db = sqlite3.connect(db_path)
    n = db.execute("select count(*) from candles").fetchone()[0]
    syms = [r[0] for r in db.execute("select distinct ex || ':' || symbol || ' ' || iv from candles limit 5")]
    print(f"candles saved: {n} {syms}")
    checks["chart candles fetched and saved"] = n > 0
except Exception as e:  # noqa: BLE001
    print(f"database problem: {e}")
    checks["chart candles fetched and saved"] = False

ok = True
for name, passed in checks.items():
    print(("PASS " if passed else "FAIL ") + name)
    ok &= passed
sys.exit(0 if ok else 1)

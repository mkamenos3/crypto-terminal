// Number and time formatting helpers.

/** Decimals that suit a price: 59,404.51 · 2.3456 · 0.0000123 */
export function priceDecimals(p: number): number {
  if (!isFinite(p) || p <= 0) return 2;
  if (p >= 10) return 2;
  if (p >= 1) return 4;
  return Math.min(10, Math.max(4, Math.ceil(-Math.log10(p)) + 3));
}

const nfCache = new Map<number, Intl.NumberFormat>();
function nf(d: number): Intl.NumberFormat {
  let f = nfCache.get(d);
  if (!f) {
    f = new Intl.NumberFormat("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
    nfCache.set(d, f);
  }
  return f;
}

export function fmtPrice(p: number, decimals?: number): string {
  if (!isFinite(p) || p === 0) return "--";
  return nf(decimals ?? priceDecimals(p)).format(p);
}

export function fmtPct(p: number): string {
  if (!isFinite(p)) return "--";
  return (p >= 0 ? "+" : "") + p.toFixed(2) + "%";
}

/** 1.23B · 456.7M · 12.3K */
export function fmtBig(v: number): string {
  if (!isFinite(v)) return "--";
  const a = Math.abs(v);
  if (a >= 1e9) return (v / 1e9).toFixed(2) + "B";
  if (a >= 1e6) return (v / 1e6).toFixed(1) + "M";
  if (a >= 1e3) return (v / 1e3).toFixed(1) + "K";
  if (a > 0 && a < 1) return "<1";
  return v.toFixed(0);
}

export function fmtSize(s: number): string {
  if (s >= 1e6) return fmtBig(s);
  if (s >= 1000) return nf(0).format(s);
  if (s >= 1) return s.toFixed(4);
  if (s >= 0.001) return s.toFixed(6);
  return s.toFixed(8);
}

const pad = (n: number, w = 2) => String(n).padStart(w, "0");

/** HH:MM:SS.mmm in UTC */
export function fmtTimeMs(ms: number): string {
  const d = new Date(ms);
  return `${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}.${pad(d.getUTCMilliseconds(), 3)}`;
}

/** "BTC-USD" -> "BTC" */
export function base(sym: string): string {
  return sym.split("-")[0];
}

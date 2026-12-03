// Crypto Terminal UI. All networking happens in the Rust core; this file only
// renders. The core sends one "md" event at most 10x per second containing
// only what changed, so the UI stays smooth no matter how busy markets get.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { PriceChart, type Candle } from "./chart";
import { base, fmtBig, fmtPct, fmtPrice, fmtSize, fmtTimeMs, priceDecimals } from "./format";

// Send UI errors to the Rust log (visible in release builds, which have no dev tools).
const reportUiError = (msg: string) => { invoke("ui_error", { msg }).catch(() => {}); };
window.addEventListener("error", (e) => reportUiError(`${e.message} at ${e.filename}:${e.lineno}:${e.colno} ${e.error?.stack ?? ""}`));
window.addEventListener("unhandledrejection", (e) => reportUiError(`unhandled promise: ${e.reason?.stack ?? e.reason}`));

// ---------- types mirrored from Rust ----------
type Ex = "coinbase" | "kraken";
interface Tick { ex: Ex; symbol: string; price: number; bid: number; ask: number; change_pct_24h: number; volume_24h: number; high_24h: number; low_24h: number; ts: number }
interface Trade { ex: Ex; symbol: string; price: number; size: number; side: "buy" | "sell"; ts: number }
interface BookView { ex: Ex; symbol: string; bids: [number, number][]; asks: [number, number][] }
interface ExStatus { ex: Ex; connected: boolean; latency_ms: number | null; last_msg: number; msg_rate: number }
interface Batch { ticks: Tick[]; trades: Trade[]; books: BookView[]; status: ExStatus[]; clock_offset_ms: number }

/** Exchange clock minus this PC's clock (ms), measured by the core. */
let clockOffset = 0;
const exNow = () => Date.now() + clockOffset;
interface CandleReply { source: Ex; candles: Candle[] }

const IVS: [string, number][] = [["1s", 1], ["1m", 60], ["5m", 300], ["15m", 900], ["1h", 3600], ["4h", 14400], ["1d", 86400]];
const EX_SHORT: Record<Ex, string> = { coinbase: "CB", kraken: "KR" };
const BOOK_LEVELS = 10;
const TAS_MAX_ROWS = 200;
const BIG_TRADE_USD = 50_000;

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

// ---------- state ----------
let watchlist: string[] = [];
let focus = "BTC-USD";
let interval = "1m";
let bookEx: Ex = "coinbase";
let chartSource: Ex = "coinbase";
let editing = false;
const ticks: Record<Ex, Map<string, Tick>> = { coinbase: new Map(), kraken: new Map() };
const status: Record<Ex, ExStatus | null> = { coinbase: null, kraken: null };
const books: Record<Ex, BookView | null> = { coinbase: null, kraken: null };
let products: string[] = [];

interface Row { el: HTMLElement; sym: HTMLElement; px: HTMLElement; chg: HTMLElement; vol: HTMLElement; canvas: HTMLCanvasElement; last: number; spark: number[]; sparkDirty: boolean }
const rows = new Map<string, Row>();

const chart = new PriceChart($("chart"), $("legend"));

// ---------- helpers ----------
/** Best tick for a symbol: Coinbase (primary), else Kraken (backup). */
function bestTick(sym: string): Tick | undefined {
  const cbUp = status.coinbase?.connected ?? true;
  return (cbUp && ticks.coinbase.get(sym)) || ticks.kraken.get(sym) || ticks.coinbase.get(sym);
}

function flash(el: HTMLElement, up: boolean) {
  el.classList.remove("fu", "fd");
  void el.offsetWidth; // restart the CSS animation
  el.classList.add(up ? "fu" : "fd");
}

function toSymbol(s: string): string {
  s = s.trim().toUpperCase();
  if (!s) return s;
  return s.includes("-") ? s : `${s}-USD`;
}

let msgTimer = 0;
function cmdMsg(text: string, err = false) {
  const m = $("cmd-msg");
  m.textContent = text;
  m.classList.toggle("err", err);
  clearTimeout(msgTimer);
  msgTimer = window.setTimeout(() => (m.textContent = ""), 4000);
}

// ---------- watchlist ----------
function buildWatchlist() {
  const wl = $("wl");
  wl.innerHTML = "";
  const old = new Map(rows);
  rows.clear();
  for (const sym of watchlist) {
    const el = document.createElement("div");
    el.className = "wl-row";
    el.innerHTML = `<button class="del" title="remove">×</button><span class="sym"></span><span class="px">--</span><span class="r chg">--</span><span class="r vol dim">--</span><canvas width="116" height="32"></canvas>`;
    const row: Row = {
      el,
      sym: el.querySelector(".sym")!,
      px: el.querySelector(".px")!,
      chg: el.querySelector(".chg")!,
      vol: el.querySelector(".vol")!,
      canvas: el.querySelector("canvas")!,
      last: 0,
      spark: old.get(sym)?.spark ?? [],
      sparkDirty: true,
    };
    row.sym.textContent = base(sym);
    el.addEventListener("click", (e) => {
      if ((e.target as HTMLElement).classList.contains("del")) {
        removeSymbol(sym);
      } else {
        setFocus(sym);
      }
    });
    rows.set(sym, row);
    wl.appendChild(el);
    const t = bestTick(sym);
    if (t) updateRow(sym, t, false);
  }
  markSelected();
  buildTape();
}

function markSelected() {
  for (const [sym, r] of rows) r.el.classList.toggle("sel", sym === focus);
  rows.get(focus)?.el.scrollIntoView({ block: "nearest" });
}

function updateRow(sym: string, t: Tick, animate = true) {
  const r = rows.get(sym);
  if (!r) return;
  if (t.price !== r.last) {
    if (animate && r.last) flash(r.px, t.price > r.last);
    r.px.classList.toggle("up", t.price > r.last && r.last > 0);
    r.px.classList.toggle("down", t.price < r.last);
    r.last = t.price;
    r.px.textContent = fmtPrice(t.price);
    if (r.spark.length) {
      r.spark[r.spark.length - 1] = t.price;
      r.sparkDirty = true;
    }
  }
  r.chg.textContent = fmtPct(t.change_pct_24h);
  r.chg.className = "r chg " + (t.change_pct_24h >= 0 ? "up" : "down");
  r.vol.textContent = fmtBig(t.volume_24h * t.price);
  r.sym.innerHTML = base(sym) + (t.ex === "kraken" ? "<small>KR</small>" : "");
}

function drawSpark(r: Row) {
  r.sparkDirty = false;
  const c = r.canvas, g = c.getContext("2d")!;
  g.clearRect(0, 0, c.width, c.height);
  const d = r.spark;
  if (d.length < 2) return;
  const min = Math.min(...d), max = Math.max(...d);
  const span = max - min || 1;
  g.beginPath();
  d.forEach((v, i) => {
    const x = (i / (d.length - 1)) * (c.width - 2) + 1;
    const y = c.height - 2 - ((v - min) / span) * (c.height - 4);
    i ? g.lineTo(x, y) : g.moveTo(x, y);
  });
  g.strokeStyle = d[d.length - 1] >= d[0] ? "#18d47b" : "#ff4b4b";
  g.lineWidth = 2;
  g.stroke();
}

/** 24 hourly closes per symbol: cached first (instant), then fresh from REST. */
async function loadSparklines() {
  for (const sym of watchlist) {
    const r = rows.get(sym);
    if (!r || r.spark.length) continue;
    const c = await invoke<CandleReply>("cached_candles", { symbol: sym, interval: "1h" });
    if (c.candles.length) { r.spark = c.candles.slice(-24).map((x) => x.c); r.sparkDirty = true; }
  }
  for (const sym of [...watchlist]) {
    try {
      const c = await invoke<CandleReply>("fetch_candles", { symbol: sym, interval: "1h" });
      const r = rows.get(sym);
      if (r && c.candles.length) {
        r.spark = c.candles.slice(-24).map((x) => x.c);
        if (r.last) r.spark[r.spark.length - 1] = r.last;
        r.sparkDirty = true;
      }
    } catch (e) {
      console.warn("sparkline", sym, e);
    }
    await new Promise((res) => setTimeout(res, 150)); // stay well under public rate limits
  }
}

async function saveWatchlist(list: string[]) {
  try {
    watchlist = await invoke<string[]>("set_watchlist", { list });
    buildWatchlist();
    loadSparklines();
  } catch (e) {
    cmdMsg(String(e), true);
  }
}

async function ensureProducts(): Promise<string[]> {
  if (!products.length) {
    try { products = await invoke<string[]>("list_products"); } catch { /* offline: skip validation */ }
  }
  return products;
}

async function addSymbol(raw: string) {
  const sym = toSymbol(raw);
  if (!sym) return;
  if (watchlist.includes(sym)) { cmdMsg(`${sym} already in watchlist`); setFocus(sym); return; }
  const p = await ensureProducts();
  if (p.length && !p.includes(sym)) { cmdMsg(`${sym} not found on Coinbase`, true); return; }
  await saveWatchlist([...watchlist, sym]);
  cmdMsg(`added ${sym}`);
}

async function removeSymbol(raw: string) {
  const sym = toSymbol(raw);
  if (!watchlist.includes(sym)) { cmdMsg(`${sym} not in watchlist`, true); return; }
  if (watchlist.length === 1) { cmdMsg("watchlist can't be empty", true); return; }
  await saveWatchlist(watchlist.filter((s) => s !== sym));
  cmdMsg(`removed ${sym}`);
}

// ---------- ticker tape ----------
function buildTape() {
  const track = $("tape-track");
  const one = watchlist.map((s) => `<span class="tp" data-s="${s}"><b>${base(s)}</b><span class="px">--</span><span class="c">--</span></span>`).join("");
  track.innerHTML = one + one; // two copies so the loop is seamless
  track.querySelectorAll<HTMLElement>(".tp").forEach((el) => {
    el.addEventListener("click", () => setFocus(el.dataset.s!));
    const t = bestTick(el.dataset.s!);
    if (t) updateTapeItem(el, t);
  });
  track.style.animationDuration = `${Math.max(30, watchlist.length * 4.5)}s`;
}

function updateTapeItem(el: HTMLElement, t: Tick) {
  (el.children[1] as HTMLElement).textContent = fmtPrice(t.price);
  const c = el.children[2] as HTMLElement;
  c.textContent = (t.change_pct_24h >= 0 ? "▲" : "▼") + Math.abs(t.change_pct_24h).toFixed(2) + "%";
  c.className = "c " + (t.change_pct_24h >= 0 ? "up" : "down");
}

function updateTape(changed: Set<string>) {
  if (!changed.size) return;
  $("tape-track").querySelectorAll<HTMLElement>(".tp").forEach((el) => {
    const s = el.dataset.s!;
    if (changed.has(s)) { const t = bestTick(s); if (t) updateTapeItem(el, t); }
  });
}

// ---------- chart header ----------
function updateHeader() {
  const t = bestTick(focus);
  $("ch-sym").textContent = focus;
  if (!t) return;
  const last = $("ch-last");
  last.textContent = fmtPrice(t.price);
  const chg = $("ch-chg");
  chg.textContent = fmtPct(t.change_pct_24h);
  chg.className = t.change_pct_24h >= 0 ? "up" : "down";
  $("ch-hl").textContent = `H ${fmtPrice(t.high_24h)}  L ${fmtPrice(t.low_24h)}  VOL $${fmtBig(t.volume_24h * t.price)}`;
}

// ---------- chart loading ----------
let loadToken = 0;
/** Symbol the chart currently holds; null while switching, so trades for the
 *  new symbol never land on the old symbol's candles. */
let chartSymbol: string | null = null;
/** Recent trades of the focused symbol, replayed after (re)loading history so
 *  trades that arrived during the REST fetch aren't lost. */
let recentTrades: Trade[] = [];

function replayTrades() {
  const from = chart.lastTime * 1000;
  for (const t of recentTrades) {
    if (t.ex === chartSource && t.ts >= from) chart.addTrade(t.price, t.size, t.ts);
  }
}

async function loadChart() {
  const token = ++loadToken;
  const sym = focus;
  const ivSecs = IVS.find(([k]) => k === interval)![1];
  const msg = $("chart-msg");
  chartSymbol = null;
  const cached = await invoke<CandleReply>("cached_candles", { symbol: sym, interval });
  if (token !== loadToken) return;
  if (cached.candles.length) {
    chartSource = cached.source;
    chart.setData(cached.candles, ivSecs);
    chart.fitRecent();
    msg.classList.add("hidden");
  } else {
    chart.setData([], ivSecs);
    msg.textContent = `loading ${sym} ${interval.toUpperCase()} history…`;
    msg.classList.remove("hidden");
  }
  try {
    const fresh = await invoke<CandleReply>("fetch_candles", { symbol: sym, interval });
    if (token !== loadToken) return;
    const hadData = chart.length > 0;
    chartSource = fresh.source;
    chart.setData(fresh.candles, ivSecs);
    if (fresh.candles.length) replayTrades();
    chartSymbol = sym;
    if (!hadData) chart.fitRecent();
    msg.classList.add("hidden");
    if (!fresh.candles.length) {
      msg.textContent = interval === "1s" ? "waiting for trades…" : "no history available";
      msg.classList.remove("hidden");
    }
    $("ch-src").textContent = `src ${EX_SHORT[chartSource]}`;
  } catch (e) {
    if (token !== loadToken) return;
    chartSymbol = sym; // keep going with cached data + live trades
    if (!chart.length) { msg.textContent = `history unavailable: ${e}`; msg.classList.remove("hidden"); }
  }
}

function buildIntervalButtons() {
  const box = $("ivs");
  box.innerHTML = IVS.map(([k]) => `<button class="btn${k === interval ? " on" : ""}" data-iv="${k}">${k.toUpperCase()}</button>`).join("");
  box.querySelectorAll<HTMLButtonElement>("button").forEach((b) => b.addEventListener("click", () => setInterval_(b.dataset.iv!)));
}

function setInterval_(iv: string) {
  if (!IVS.some(([k]) => k === iv)) return;
  interval = iv;
  invoke("set_setting", { key: "interval", value: iv });
  buildIntervalButtons();
  loadChart();
}

// ---------- focus ----------
async function setFocus(sym: string) {
  sym = toSymbol(sym);
  if (sym === focus) { markSelected(); return; }
  try {
    await invoke("set_focus", { symbol: sym });
  } catch (e) { cmdMsg(String(e), true); return; }
  focus = sym;
  books.coinbase = null; books.kraken = null;
  renderBook();
  $("tas").innerHTML = "";
  recentTrades = [];
  $("tas-sym").textContent = focus;
  markSelected();
  updateHeader();
  loadChart();
}

function flashPanel(id: string) {
  const p = $(id);
  p.classList.remove("flash"); void p.offsetWidth; p.classList.add("flash");
}

// ---------- order book ----------
interface BookRow { el: HTMLElement; p: HTMLElement; s: HTMLElement; tot: HTMLElement; bar: HTMLElement }
const askRows: BookRow[] = [], bidRows: BookRow[] = [];
let midEl: HTMLElement, spreadEl: HTMLElement;

function buildBook() {
  const box = $("book");
  const mk = (cls: string): BookRow => {
    const el = document.createElement("div");
    el.className = `bk-row ${cls}`;
    el.innerHTML = `<div class="bar"></div><span class="p"></span><span class="r s"></span><span class="r t dim"></span>`;
    box.appendChild(el);
    return { el, p: el.querySelector(".p")!, s: el.querySelector(".s")!, tot: el.querySelector(".t")!, bar: el.querySelector(".bar")! };
  };
  for (let i = 0; i < BOOK_LEVELS; i++) askRows.push(mk("ask"));
  const mid = document.createElement("div");
  mid.className = "bk-mid";
  mid.innerHTML = `<span class="mid">--</span><span class="dim spread">spread --</span>`;
  box.appendChild(mid);
  midEl = mid.querySelector(".mid")!;
  spreadEl = mid.querySelector(".spread")!;
  for (let i = 0; i < BOOK_LEVELS; i++) bidRows.push(mk("bid"));
}

function renderBook() {
  // If the chosen exchange's book isn't ready yet (Coinbase's full-depth BTC
  // snapshot is ~4 MB and takes a few seconds), show the other one meanwhile.
  const other: Ex = bookEx === "coinbase" ? "kraken" : "coinbase";
  const ready = (ex: Ex) => !!books[ex] && books[ex]!.symbol === focus && books[ex]!.bids.length > 0;
  const shown: Ex = ready(bookEx) || !ready(other) ? bookEx : other;
  $("book-note").textContent = shown !== bookEx ? `${EX_SHORT[bookEx]} loading · showing ${EX_SHORT[shown]}` : "";
  const b = books[shown];
  const ok = b && b.symbol === focus;
  const asks = ok ? b!.asks.slice(0, BOOK_LEVELS) : [];
  const bids = ok ? b!.bids.slice(0, BOOK_LEVELS) : [];
  const maxSize = Math.max(1e-12, ...asks.map((x) => x[1]), ...bids.map((x) => x[1]));
  const dec = priceDecimals(bids[0]?.[0] ?? asks[0]?.[0] ?? 0);
  // asks: best (lowest) at the bottom, next to the spread
  let cum = 0;
  const askCum = asks.map(([, s]) => (cum += s));
  for (let i = 0; i < BOOK_LEVELS; i++) {
    const row = askRows[BOOK_LEVELS - 1 - i];
    fillBookRow(row, asks[i], askCum[i], maxSize, dec);
  }
  cum = 0;
  for (let i = 0; i < BOOK_LEVELS; i++) {
    const lvl = bids[i];
    if (lvl) cum += lvl[1];
    fillBookRow(bidRows[i], lvl, cum, maxSize, dec);
  }
  if (asks.length && bids.length) {
    const spread = asks[0][0] - bids[0][0];
    midEl.textContent = fmtPrice((asks[0][0] + bids[0][0]) / 2, dec);
    spreadEl.textContent = `spread ${fmtPrice(spread, dec)} (${((spread / asks[0][0]) * 1e4).toFixed(1)} bp)`;
  } else {
    midEl.textContent = status[bookEx]?.connected === false ? "disconnected" : "--";
    spreadEl.textContent = "";
  }
}

function fillBookRow(r: BookRow, lvl: [number, number] | undefined, total: number, max: number, dec: number) {
  if (!lvl) { r.p.textContent = ""; r.s.textContent = ""; r.tot.textContent = ""; r.bar.style.width = "0"; return; }
  r.p.textContent = fmtPrice(lvl[0], dec);
  r.s.textContent = fmtSize(lvl[1]);
  r.tot.textContent = fmtSize(total);
  r.bar.style.width = `${Math.min(100, (lvl[1] / max) * 100)}%`;
}

function setBookEx(ex: Ex) {
  bookEx = ex;
  $("book-ex").querySelectorAll<HTMLButtonElement>("button").forEach((b) => b.classList.toggle("on", b.dataset.ex === ex));
  invoke("set_setting", { key: "bookEx", value: ex });
  renderBook();
}

// ---------- time & sales ----------
let tradeCount = 0;
function addTrades(trades: Trade[]) {
  const mine = trades.filter((t) => t.symbol === focus).sort((a, b) => a.ts - b.ts);
  if (!mine.length) return;
  tradeCount += mine.length;
  const tas = $("tas");
  const frag = document.createDocumentFragment();
  const dec = priceDecimals(mine[0].price);
  // newest first: walk backwards (batch is oldest-first)
  const start = Math.max(0, mine.length - TAS_MAX_ROWS);
  for (let i = mine.length - 1; i >= start; i--) {
    const t = mine[i];
    const usd = t.price * t.size;
    const el = document.createElement("div");
    const cls = t.side === "buy" ? "up" : "down";
    el.className = "tr new" + (usd >= BIG_TRADE_USD ? " big" : "");
    el.innerHTML = `<span class="t">${fmtTimeMs(t.ts)}</span><span class="r ${cls}">${fmtPrice(t.price, dec)}</span><span class="r">${fmtSize(t.size)}</span><span class="r v">${fmtBig(usd)}</span><span class="${cls}">${t.side === "buy" ? "BUY" : "SELL"}</span><span class="dim">${EX_SHORT[t.ex]}</span>`;
    frag.appendChild(el);
  }
  tas.insertBefore(frag, tas.firstChild);
  while (tas.childElementCount > TAS_MAX_ROWS) tas.lastElementChild!.remove();
}

// ---------- status lights ----------
function renderStatus() {
  const now = exNow();
  for (const ex of ["coinbase", "kraken"] as Ex[]) {
    const s = status[ex];
    const el = $(`st-${ex}`);
    const stale = !s || now - s.last_msg > 5000;
    el.classList.toggle("ok", !!s?.connected && !stale);
    el.classList.toggle("slow", !!s?.connected && stale);
    (el.querySelector(".lat") as HTMLElement).textContent =
      s?.connected ? (s.latency_ms != null ? `${Math.round(s.latency_ms)}ms` : "live") : "down";
    el.title = `${ex === "coinbase" ? "Coinbase Advanced Trade" : "Kraken v2"} WebSocket\n` +
      (s ? `${s.connected ? "connected" : "reconnecting…"} · ${s.msg_rate} msg/s · delay = exchange timestamp → received here` : "starting…");
  }
  $("tas-rate").textContent = `${tradeCount} trades/s`;
  tradeCount = 0;
}

// ---------- market data ----------
function applyBatch(b: Batch) {
  const changed = new Set<string>();
  for (const t of b.ticks) {
    ticks[t.ex].set(t.symbol, t);
    changed.add(t.symbol);
  }
  for (const sym of changed) {
    const t = bestTick(sym);
    if (t) updateRow(sym, t);
  }
  updateTape(changed);
  if (changed.has(focus)) updateHeader();

  if (b.trades.length) {
    let any = false;
    for (const t of b.trades) {
      if (t.symbol !== focus) continue;
      recentTrades.push(t);
      if (chartSymbol === focus && t.ex === chartSource) { chart.addTrade(t.price, t.size, t.ts); any = true; }
    }
    if (recentTrades.length > 3000) recentTrades = recentTrades.slice(-2000);
    if (any && chart.length) $("chart-msg").classList.add("hidden");
    if (any) chart.refreshLegend();
    addTrades(b.trades);
  }

  let bookChanged = false;
  for (const bk of b.books) {
    books[bk.ex] = bk.symbol ? bk : null;
    bookChanged = true;
  }
  if (bookChanged) renderBook();

  if (b.status.length) {
    clockOffset = b.clock_offset_ms;
    clockEl.title = `UTC, synced to Coinbase's clock.\nThis PC's clock is ${Math.abs(clockOffset / 1000).toFixed(2)}s ${clockOffset >= 0 ? "behind" : "ahead"}; corrected here.`;
    for (const s of b.status) status[s.ex] = s;
    renderStatus();
  }
}

// ---------- command bar ----------
const cmd = $<HTMLInputElement>("cmd");
const sugBox = $("cmd-suggest");
let suggestions: string[] = [];
let sugIdx = 0;

function updateSuggestions() {
  const v = cmd.value.trim().toUpperCase();
  const word = v.split(/\s+/).pop() ?? "";
  const isFirst = !v.includes(" ") || /^(ADD|DEL|RM)\s+\S*$/.test(v);
  if (!word || !isFirst || word.length < 1) { sugBox.classList.add("hidden"); suggestions = []; return; }
  const pool = [...new Set([...watchlist, ...products])];
  suggestions = pool.filter((s) => s.startsWith(word) || base(s) === word).slice(0, 8);
  if (!suggestions.length || (suggestions.length === 1 && base(suggestions[0]) === word)) {
    sugBox.classList.add("hidden");
    return;
  }
  sugIdx = 0;
  sugBox.replaceChildren(...suggestions.map((s, i) => { const d = document.createElement("div"); d.textContent = s; if (i === 0) d.className = "sel"; return d; }));
  sugBox.classList.remove("hidden");
}

function acceptSuggestion() {
  if (!suggestions.length) return;
  const parts = cmd.value.trimEnd().split(/\s+/);
  parts[parts.length - 1] = base(suggestions[sugIdx]);
  cmd.value = parts.join(" ") + " ";
  sugBox.classList.add("hidden");
  suggestions = [];
}

/** Commands run strictly one after another, so a slow one (e.g. the first
 *  product-list lookup) can never finish after a later command. */
let cmdQueue: Promise<void> = Promise.resolve();
function enqueueCommand(raw: string) {
  cmdQueue = cmdQueue.then(() => runCommand(raw)).catch((e) => cmdMsg(String(e), true));
}

async function runCommand(raw: string) {
  const toks = raw.trim().toUpperCase().split(/\s+/).filter(Boolean);
  if (!toks.length) return;
  const ivMap = new Map(IVS.map(([k]) => [k.toUpperCase(), k]));
  const first = toks[0];

  if (first === "HELP" || first === "?") { $("help").classList.remove("hidden"); return; }
  if (first === "ADD" && toks[1]) { await addSymbol(toks[1]); return; }
  if ((first === "DEL" || first === "RM" || first === "REMOVE") && toks[1]) { await removeSymbol(toks[1]); return; }
  if (first === "CB" || first === "KR") { setBookEx(first === "CB" ? "coinbase" : "kraken"); flashPanel("p-book"); return; }
  if (first === "EDIT") { toggleEdit(); return; }

  let sym: string | null = null;
  let func: string | null = null;
  let iv: string | null = null;
  for (const t of toks) {
    if (ivMap.has(t)) iv = ivMap.get(t)!;
    else if (["GP", "CHART", "BOOK", "OB", "TAS", "TS", "T&S"].includes(t)) func = t;
    else if (t === "CB" || t === "KR") setBookEx(t === "CB" ? "coinbase" : "kraken");
    else if (!sym) sym = toSymbol(t);
    else { cmdMsg(`unknown: ${t}  (type HELP)`, true); return; }
  }
  if (sym) {
    if (!watchlist.includes(sym)) {
      const p = await ensureProducts();
      if (p.length && !p.includes(sym)) { cmdMsg(`${sym} not found (type HELP)`, true); return; }
    }
    await setFocus(sym);
    if (!watchlist.includes(sym)) cmdMsg(`${sym} (not in watchlist · ADD ${base(sym)} to keep it)`);
  }
  if (iv) setInterval_(iv);
  if (func === "BOOK" || func === "OB") flashPanel("p-book");
  else if (func === "TAS" || func === "TS" || func === "T&S") flashPanel("p-tas");
  else if (func || sym || iv) flashPanel("p-chart");
}

cmd.addEventListener("input", updateSuggestions);
cmd.addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    e.preventDefault();
    if (suggestions.length && !cmd.value.endsWith(" ") && sugIdx > 0) acceptSuggestion();
    const v = cmd.value;
    cmd.value = "";
    sugBox.classList.add("hidden");
    suggestions = [];
    enqueueCommand(v);
  } else if (e.key === "Tab") {
    e.preventDefault();
    acceptSuggestion();
  } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    if (!suggestions.length) return;
    e.preventDefault();
    sugIdx = (sugIdx + (e.key === "ArrowDown" ? 1 : suggestions.length - 1)) % suggestions.length;
    sugBox.querySelectorAll("div").forEach((d, i) => d.classList.toggle("sel", i === sugIdx));
  } else if (e.key === "Escape") {
    cmd.value = "";
    sugBox.classList.add("hidden");
    cmd.blur();
  }
});
cmd.addEventListener("blur", () => setTimeout(() => sugBox.classList.add("hidden"), 150));
cmd.addEventListener("focus", () => { ensureProducts(); });

// ---------- global keys ----------
document.addEventListener("keydown", (e) => {
  const help = $("help");
  if (!help.classList.contains("hidden")) {
    if (e.key === "Escape" || e.key === "Enter") help.classList.add("hidden");
    return;
  }
  const target = e.target as HTMLElement;
  if (target.tagName === "INPUT") return;
  if (e.key === "/" || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k")) {
    e.preventDefault();
    cmd.focus();
  } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    const i = watchlist.indexOf(focus);
    const n = watchlist.length;
    const next = i < 0 ? 0 : (i + (e.key === "ArrowDown" ? 1 : n - 1)) % n;
    setFocus(watchlist[next]);
  } else if (/^[1-7]$/.test(e.key) && !e.ctrlKey && !e.altKey && !e.metaKey) {
    setInterval_(IVS[Number(e.key) - 1][0]);
  } else if (e.key === "Escape") {
    if (editing) toggleEdit();
  } else if (e.key.length === 1 && /[a-z?]/i.test(e.key) && !e.ctrlKey && !e.altKey && !e.metaKey) {
    cmd.focus(); // start typing anywhere -> goes to command bar
  }
});
$("help").addEventListener("click", () => $("help").classList.add("hidden"));

// ---------- watchlist edit mode ----------
function toggleEdit() {
  editing = !editing;
  $("p-watch").classList.toggle("editing", editing);
  $("wl-add").classList.toggle("hidden", !editing);
  $("wl-edit").textContent = editing ? "DONE" : "EDIT";
  $("wl-edit").classList.toggle("on", editing);
  if (editing) { ensureProducts(); $("wl-add-input").focus(); }
}
$("wl-edit").addEventListener("click", toggleEdit);
$("wl-add").addEventListener("submit", async (e) => {
  e.preventDefault();
  const inp = $<HTMLInputElement>("wl-add-input");
  const v = inp.value;
  inp.value = "";
  if (v.trim()) await addSymbol(v);
});
$<HTMLInputElement>("wl-add-input").addEventListener("keydown", (e) => {
  if (e.key === "Escape") { (e.target as HTMLInputElement).blur(); toggleEdit(); }
});
$("book-ex").querySelectorAll<HTMLButtonElement>("button").forEach((b) =>
  b.addEventListener("click", () => setBookEx(b.dataset.ex as Ex)));

// ---------- UTC clock (every frame, milliseconds) ----------
const clockEl = $("clock");
const clockText = clockEl.firstChild as Text; // the "--:--:--.---" text before the UTC label
function tickClock() {
  clockText.data = fmtTimeMs(exNow());
  requestAnimationFrame(tickClock);
}

// ---------- sparkline redraw (1x per second) ----------
setInterval(() => { for (const r of rows.values()) if (r.sparkDirty) drawSpark(r); }, 1000);
// Re-check status lights even if no status message arrives (e.g. the core stalls).
setInterval(renderStatus, 2000);

// ---------- boot ----------
async function boot() {
  tickClock();
  buildBook();
  [watchlist, focus] = await Promise.all([invoke<string[]>("get_watchlist"), invoke<string>("get_focus")]);
  interval = (await invoke<string | null>("get_setting", { key: "interval" })) ?? "1m";
  if (!IVS.some(([k]) => k === interval)) interval = "1m";
  const bx = await invoke<string | null>("get_setting", { key: "bookEx" });
  if (bx === "kraken" || bx === "coinbase") setBookEx(bx);
  $("tas-sym").textContent = focus;
  buildIntervalButtons();
  buildWatchlist();
  applyBatch(await invoke<Batch>("snapshot"));
  await listen<Batch>("md", (e) => applyBatch(e.payload));
  updateHeader();
  loadChart();
  loadSparklines().then(() => ensureProducts()); // product list for validation + suggestions
}
boot();

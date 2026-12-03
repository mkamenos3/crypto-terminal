// Candlestick chart with volume and EMA-20, built on TradingView's free
// lightweight-charts library. Live trades update the newest candle in place.

import {
  createChart,
  CandlestickSeries,
  HistogramSeries,
  LineSeries,
  ColorType,
  CrosshairMode,
  type IChartApi,
  type ISeriesApi,
  type UTCTimestamp,
  type CandlestickData,
  type MouseEventParams,
} from "lightweight-charts";
import { fmtBig, fmtPrice, priceDecimals } from "./format";

export interface Candle { t: number; o: number; h: number; l: number; c: number; v: number }

const GREEN = "#18d47b";
const RED = "#ff4b4b";
const EMA_LEN = 20;
const MAX_BARS = 3000;

export class PriceChart {
  private chart: IChartApi;
  private candles: ISeriesApi<"Candlestick">;
  private volume: ISeriesApi<"Histogram">;
  private ema: ISeriesApi<"Line">;
  private data: Candle[] = [];
  private emaVals: number[] = [];
  private ivSecs = 60;
  private decimals = 2;

  constructor(el: HTMLElement, private legend: HTMLElement) {
    this.chart = createChart(el, {
      autoSize: true,
      // Fixed locale, same as the rest of the UI. Without it the library uses the
      // system language, and Linux systems set to "C"/"POSIX" make the browser's
      // number formatter throw, leaving the chart blank.
      localization: { locale: "en-US" },
      layout: {
        background: { type: ColorType.Solid, color: "#050607" },
        textColor: "#7d848e",
        fontFamily: "Cascadia Mono, Consolas, SF Mono, Menlo, DejaVu Sans Mono, monospace",
        fontSize: 11,
      },
      grid: { vertLines: { color: "#10141a" }, horzLines: { color: "#10141a" } },
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: "#1a1f26" },
      timeScale: { borderColor: "#1a1f26", timeVisible: true, secondsVisible: false, rightOffset: 6 },
    });
    this.candles = this.chart.addSeries(CandlestickSeries, {
      upColor: GREEN, downColor: RED, borderVisible: false,
      wickUpColor: GREEN, wickDownColor: RED,
      priceLineColor: "#ffb000", priceLineWidth: 1,
    });
    this.candles.priceScale().applyOptions({ scaleMargins: { top: 0.08, bottom: 0.24 } });
    this.volume = this.chart.addSeries(HistogramSeries, {
      priceFormat: { type: "volume" }, priceScaleId: "vol",
      lastValueVisible: false, priceLineVisible: false,
    });
    this.chart.priceScale("vol").applyOptions({ scaleMargins: { top: 0.8, bottom: 0 } });
    this.ema = this.chart.addSeries(LineSeries, {
      color: "#ffb000", lineWidth: 1, priceLineVisible: false,
      lastValueVisible: false, crosshairMarkerVisible: false,
    });
    this.chart.subscribeCrosshairMove((p) => this.updateLegend(p));
  }

  get length() { return this.data.length; }
  /** Start time (unix s) of the newest candle, or 0 when empty. */
  get lastTime() { return this.data.length ? this.data[this.data.length - 1].t : 0; }

  /** Replace all data (new symbol / interval / fresh history). */
  setData(cs: Candle[], ivSecs: number) {
    this.ivSecs = ivSecs;
    this.data = cs.slice(-MAX_BARS);
    const last = this.data.length ? this.data[this.data.length - 1].c : 0;
    this.decimals = priceDecimals(last);
    const minMove = Math.pow(10, -this.decimals);
    this.candles.applyOptions({ priceFormat: { type: "price", precision: this.decimals, minMove } });
    this.ema.applyOptions({ priceFormat: { type: "price", precision: this.decimals, minMove } });
    this.chart.applyOptions({ timeScale: { secondsVisible: ivSecs < 60 } });

    this.candles.setData(this.data.map(toBar));
    this.volume.setData(this.data.map(toVol));
    this.emaVals = [];
    const emaData = [];
    for (let i = 0; i < this.data.length; i++) {
      const v = this.nextEma(i);
      this.emaVals.push(v);
      if (i >= EMA_LEN - 1) emaData.push({ time: this.data[i].t as UTCTimestamp, value: v });
    }
    this.ema.setData(emaData);
    this.updateLegend();
  }

  /** Keep the last ~200 bars in view. */
  fitRecent() {
    const n = this.data.length;
    if (n > 0) this.chart.timeScale().setVisibleLogicalRange({ from: Math.max(0, n - 200), to: n + 5 });
  }

  private nextEma(i: number): number {
    const c = this.data[i].c;
    if (i === 0) return c;
    const k = 2 / (EMA_LEN + 1);
    return c * k + this.emaVals[i - 1] * (1 - k);
  }

  /** Apply one live trade to the newest candle (or start a new one). */
  addTrade(price: number, size: number, tsMs: number) {
    const t = Math.floor(tsMs / 1000 / this.ivSecs) * this.ivSecs;
    if (!this.data.length) {
      // No history (e.g. 1S chart): the first trade starts the first candle.
      this.setData([{ t, o: price, h: price, l: price, c: price, v: size }], this.ivSecs);
      return;
    }
    const lastIdx = this.data.length - 1;
    const last = this.data[lastIdx];
    if (t < last.t) return; // older than what we have
    if (t === last.t) {
      last.h = Math.max(last.h, price);
      last.l = Math.min(last.l, price);
      last.c = price;
      last.v += size;
      this.emaVals[lastIdx] = this.nextEma(lastIdx);
    } else {
      this.data.push({ t, o: price, h: price, l: price, c: price, v: size });
      this.emaVals.push(this.nextEma(this.data.length - 1));
      if (this.data.length > MAX_BARS) { this.data.shift(); this.emaVals.shift(); }
    }
    const i = this.data.length - 1;
    const bar = this.data[i];
    this.candles.update(toBar(bar));
    this.volume.update(toVol(bar));
    if (i >= EMA_LEN - 1) this.ema.update({ time: bar.t as UTCTimestamp, value: this.emaVals[i] });
  }

  /** Called after each batch so the legend tracks the live candle. */
  refreshLegend() { this.updateLegend(); }

  private hovering = false;
  private updateLegend(p?: MouseEventParams) {
    if (p) this.hovering = p.time !== undefined;
    let bar: Candle | undefined;
    let emaV: number | undefined;
    if (this.hovering && p && p.time !== undefined) {
      const cd = p.seriesData.get(this.candles) as CandlestickData | undefined;
      const i = this.data.findIndex((d) => d.t === (p.time as number));
      bar = i >= 0 ? this.data[i] : undefined;
      emaV = i >= EMA_LEN - 1 ? this.emaVals[i] : undefined;
      if (!cd) bar = undefined;
    } else if (this.hovering) {
      return; // keep showing the hovered bar between batches
    } else {
      const i = this.data.length - 1;
      bar = this.data[i];
      emaV = i >= EMA_LEN - 1 ? this.emaVals[i] : undefined;
    }
    if (!bar) { this.legend.innerHTML = ""; return; }
    const d = this.decimals;
    const cls = bar.c >= bar.o ? "up" : "down";
    this.legend.innerHTML =
      `O <b class="${cls}">${fmtPrice(bar.o, d)}</b>H <b class="${cls}">${fmtPrice(bar.h, d)}</b>` +
      `L <b class="${cls}">${fmtPrice(bar.l, d)}</b>C <b class="${cls}">${fmtPrice(bar.c, d)}</b>` +
      `V <b>${fmtBig(bar.v)}</b>` +
      (emaV !== undefined ? `<span class="ema">EMA20 ${fmtPrice(emaV, d)}</span>` : "");
  }
}

function toBar(c: Candle) {
  return { time: c.t as UTCTimestamp, open: c.o, high: c.h, low: c.l, close: c.c };
}
function toVol(c: Candle) {
  return {
    time: c.t as UTCTimestamp, value: c.v,
    color: c.c >= c.o ? "rgba(24,212,123,0.35)" : "rgba(255,75,75,0.35)",
  };
}

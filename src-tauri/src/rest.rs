//! Public REST endpoints (no API key) for chart history and the product list.
//!  - Coinbase candles:  GET /api/v3/brokerage/market/products/{id}/candles
//!  - Coinbase trades:   GET /api/v3/brokerage/market/products/{id}/ticker  (used for 1s candles)
//!  - Coinbase products: GET /api/v3/brokerage/market/products
//!  - Kraken OHLC:       GET /0/public/OHLC  (fallback if Coinbase fails)

use crate::types::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

const CB: &str = "https://api.coinbase.com/api/v3/brokerage/market";

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent("crypto-terminal/0.1")
            .timeout(Duration::from_secs(10))
            .build()
            .expect("http client")
    })
}

async fn get_json(url: &str) -> Result<Value, String> {
    let r = client().get(url).send().await.map_err(|e| e.to_string())?;
    let status = r.status();
    if !status.is_success() {
        return Err(format!("HTTP {status} for {url}"));
    }
    r.json::<Value>().await.map_err(|e| e.to_string())
}

/// Interval code used by the UI -> seconds per candle.
pub fn interval_secs(iv: &str) -> Option<i64> {
    Some(match iv {
        "1s" => 1,
        "1m" => 60,
        "5m" => 300,
        "15m" => 900,
        "1h" => 3600,
        "4h" => 14400,
        "1d" => 86400,
        _ => return None,
    })
}

fn cb_granularity(iv: &str) -> Option<&'static str> {
    Some(match iv {
        "1m" => "ONE_MINUTE",
        "5m" => "FIVE_MINUTE",
        "15m" => "FIFTEEN_MINUTE",
        "1h" => "ONE_HOUR",
        "4h" => "FOUR_HOUR",
        "1d" => "ONE_DAY",
        _ => return None,
    })
}

/// Up to ~350 most recent candles from Coinbase, oldest first.
pub async fn coinbase_candles(symbol: &str, iv: &str) -> Result<Vec<Candle>, String> {
    if iv == "1s" {
        return coinbase_1s_from_trades(symbol).await;
    }
    let g = cb_granularity(iv).ok_or("bad interval")?;
    let secs = interval_secs(iv).unwrap();
    let end = chrono::Utc::now().timestamp();
    let start = end - secs * 349;
    let url = format!("{CB}/products/{symbol}/candles?granularity={g}&start={start}&end={end}");
    let v = get_json(&url).await?;
    let mut out: Vec<Candle> = v["candles"]
        .as_array()
        .ok_or("no candles in response")?
        .iter()
        .map(|c| Candle {
            t: num(&c["start"]) as i64,
            o: num(&c["open"]),
            h: num(&c["high"]),
            l: num(&c["low"]),
            c: num(&c["close"]),
            v: num(&c["volume"]),
        })
        .collect();
    out.sort_by_key(|c| c.t);
    Ok(out)
}

/// There is no 1-second candle endpoint, so build them from the last 1000 trades.
async fn coinbase_1s_from_trades(symbol: &str) -> Result<Vec<Candle>, String> {
    let url = format!("{CB}/products/{symbol}/ticker?limit=1000");
    let v = get_json(&url).await?;
    let mut buckets: BTreeMap<i64, Candle> = BTreeMap::new();
    let mut trades: Vec<(i64, f64, f64)> = v["trades"]
        .as_array()
        .ok_or("no trades in response")?
        .iter()
        .filter_map(|t| {
            Some((
                parse_ts(t["time"].as_str()?)?,
                num(&t["price"]),
                num(&t["size"]),
            ))
        })
        .collect();
    trades.sort_by_key(|t| t.0);
    for (ts, p, s) in trades {
        let t = ts.div_euclid(1000);
        buckets
            .entry(t)
            .and_modify(|c| {
                c.h = c.h.max(p);
                c.l = c.l.min(p);
                c.c = p;
                c.v += s;
            })
            .or_insert(Candle { t, o: p, h: p, l: p, c: p, v: s });
    }
    Ok(buckets.into_values().collect())
}

/// Kraken fallback, up to 720 candles, oldest first.
pub async fn kraken_candles(symbol: &str, iv: &str) -> Result<Vec<Candle>, String> {
    let mins = match iv {
        "1m" => 1,
        "5m" => 5,
        "15m" => 15,
        "1h" => 60,
        "4h" => 240,
        "1d" => 1440,
        _ => return Err("interval not available on Kraken".into()),
    };
    let pair = symbol.replace('-', "");
    let url = format!("https://api.kraken.com/0/public/OHLC?pair={pair}&interval={mins}");
    let v = get_json(&url).await?;
    if let Some(e) = v["error"].as_array().and_then(|e| e.first()) {
        return Err(format!("kraken: {e}"));
    }
    let result = v["result"].as_object().ok_or("no result")?;
    // Result is keyed by Kraken's own pair name (e.g. "XXBTZUSD") plus "last".
    let rows = result
        .iter()
        .find(|(k, _)| *k != "last")
        .and_then(|(_, v)| v.as_array())
        .ok_or("no rows")?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let r = r.as_array()?;
            if r.len() < 7 {
                return None; // malformed row: skip it rather than crash
            }
            Some(Candle {
                t: num(&r[0]) as i64,
                o: num(&r[1]),
                h: num(&r[2]),
                l: num(&r[3]),
                c: num(&r[4]),
                v: num(&r[6]),
            })
        })
        .collect())
}

/// Measure (exchange clock - PC clock) in ms against Coinbase's public
/// millisecond clock, NTP-style: take 5 samples and trust the one with the
/// shortest round trip. Returns (offset_ms, round_trip_ms).
pub async fn coinbase_clock_offset() -> Result<(i64, i64), String> {
    let mut best: Option<(i64, i64)> = None;
    for _ in 0..5 {
        let t0 = now_ms();
        let v = get_json("https://api.coinbase.com/api/v3/brokerage/time").await?;
        let t1 = now_ms();
        let server = num(&v["epochMillis"]) as i64;
        if server == 0 {
            return Err("no epochMillis".into());
        }
        let rtt = t1 - t0;
        let offset = server - (t0 + t1) / 2;
        if best.is_none_or(|(_, r)| rtt < r) {
            best = Some((offset, rtt));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    best.ok_or_else(|| "no samples".into())
}

/// All online Coinbase spot products quoted in USD, e.g. ["BTC-USD", ...].
pub async fn coinbase_usd_products() -> Result<Vec<String>, String> {
    let v = get_json(&format!("{CB}/products?product_type=SPOT")).await?;
    let mut out: Vec<String> = v["products"]
        .as_array()
        .ok_or("no products")?
        .iter()
        .filter(|p| {
            p["quote_currency_id"].as_str() == Some("USD")
                && p["status"].as_str() == Some("online")
                && p["trading_disabled"].as_bool() != Some(true)
        })
        .filter_map(|p| p["product_id"].as_str().map(String::from))
        .collect();
    out.sort();
    out.dedup();
    Ok(out)
}

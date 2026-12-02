//! The common market-data format. Every exchange adapter converts its own
//! messages into these types, so the rest of the app never cares where data
//! came from.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Exchange {
    Coinbase,
    Kraken,
}

impl Exchange {
    pub const ALL: [Exchange; 2] = [Exchange::Coinbase, Exchange::Kraken];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

/// Latest top-of-market snapshot for one symbol on one exchange.
/// Symbols are always in canonical "BASE-QUOTE" form, e.g. "BTC-USD".
#[derive(Clone, Debug, Serialize)]
pub struct Tick {
    pub ex: Exchange,
    pub symbol: String,
    pub price: f64,
    pub bid: f64,
    pub ask: f64,
    pub change_pct_24h: f64,
    /// 24h volume in base units (e.g. BTC).
    pub volume_24h: f64,
    pub high_24h: f64,
    pub low_24h: f64,
    /// Exchange timestamp, unix milliseconds.
    pub ts: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Trade {
    pub ex: Exchange,
    pub symbol: String,
    pub price: f64,
    pub size: f64,
    pub side: Side,
    /// Exchange timestamp, unix milliseconds.
    pub ts: i64,
}

/// A change to an order book. `snapshot = true` means "replace the whole book".
/// A level with size 0 means "remove this price level".
#[derive(Clone, Debug)]
pub struct BookUpdate {
    pub ex: Exchange,
    pub symbol: String,
    pub snapshot: bool,
    pub bids: Vec<(f64, f64)>,
    pub asks: Vec<(f64, f64)>,
    /// Keep only this many levels per side after applying (Kraken depth-limited books).
    pub max_depth: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candle {
    /// Bucket start, unix seconds.
    pub t: i64,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub v: f64,
}

/// What the feeds should currently be subscribed to.
#[derive(Clone, Debug, PartialEq)]
pub struct Subs {
    pub watchlist: Vec<String>,
    pub focus: String,
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Parse an RFC3339 timestamp ("2026-12-02T14:41:22.209Z") into unix ms.
pub fn parse_ts(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp_millis())
}

/// Parse a JSON value that may be a number or a numeric string.
pub fn num(v: &serde_json::Value) -> f64 {
    match v {
        serde_json::Value::Number(n) => n.as_f64().unwrap_or(0.0),
        serde_json::Value::String(s) => s.parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

//! Kraken WebSocket API v2 (public, no API key).
//! Docs: https://docs.kraken.com/api/docs/websocket-v2/ticker
//!
//! Channels used:
//!  - ticker  every symbol in the watchlist
//!  - trade   the focused symbol only
//!  - book    the focused symbol only, depth 10
//! Kraken spells pairs "BTC/USD"; we convert to/from canonical "BTC-USD".

use super::{connect, minus, send_json, ticker_set, Ws, STALE_AFTER};
use crate::hub::{Hub, BOOK_LEVELS};
use crate::types::*;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

const URL: &str = "wss://ws.kraken.com/v2";
const EX: Exchange = Exchange::Kraken;

pub fn to_kraken(sym: &str) -> String {
    sym.replace('-', "/")
}
fn from_kraken(sym: &str) -> String {
    sym.replace('/', "-")
}

async fn sub(ws: &mut Ws, method: &str, channel: &str, symbols: &[String]) -> Result<(), String> {
    if symbols.is_empty() {
        return Ok(());
    }
    let syms: Vec<String> = symbols.iter().map(|s| to_kraken(s)).collect();
    let mut params = json!({ "channel": channel, "symbol": syms });
    if channel == "book" {
        params["depth"] = json!(BOOK_LEVELS);
    }
    send_json(ws, json!({ "method": method, "params": params })).await
}

pub async fn session(hub: Arc<Hub>, mut subs: watch::Receiver<Subs>) -> Result<(), String> {
    let mut ws = connect(URL).await?;

    let mut cur = subs.borrow_and_update().clone();
    sub(&mut ws, "subscribe", "ticker", &ticker_set(&cur)).await?;
    let focus = vec![cur.focus.clone()];
    sub(&mut ws, "subscribe", "trade", &focus).await?;
    sub(&mut ws, "subscribe", "book", &focus).await?;
    hub.set_connected(EX, true);
    log::info!("kraken connected");

    loop {
        tokio::select! {
            msg = tokio::time::timeout(STALE_AFTER, ws.next()) => {
                let msg = match msg {
                    Err(_) => return Err("no data for 15s".into()),
                    Ok(None) => return Err("closed by server".into()),
                    Ok(Some(Err(e))) => return Err(e.to_string()),
                    Ok(Some(Ok(m))) => m,
                };
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(_) => return Err("close frame".into()),
                    _ => continue,
                };
                if let Ok(v) = serde_json::from_str::<Value>(text.as_str()) {
                    handle(&hub, &v, &cur.focus);
                }
            }
            changed = subs.changed() => {
                if changed.is_err() { return Ok(()); }
                // Debounce rapid switching: only the latest choice is sent.
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let new = subs.borrow_and_update().clone();
                if new == cur { continue; }
                let (old_t, new_t) = (ticker_set(&cur), ticker_set(&new));
                let gone = minus(&old_t, &new_t);
                let added = minus(&new_t, &old_t);
                sub(&mut ws, "unsubscribe", "ticker", &gone).await?;
                sub(&mut ws, "subscribe", "ticker", &added).await?;
                if new.focus != cur.focus {
                    let old = vec![cur.focus.clone()];
                    let nf = vec![new.focus.clone()];
                    sub(&mut ws, "unsubscribe", "trade", &old).await?;
                    sub(&mut ws, "unsubscribe", "book", &old).await?;
                    hub.clear_book(EX);
                    sub(&mut ws, "subscribe", "trade", &nf).await?;
                    sub(&mut ws, "subscribe", "book", &nf).await?;
                }
                cur = new;
            }
        }
    }
}

fn levels(v: &Value) -> Vec<(f64, f64)> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|l| (num(&l["price"]), num(&l["qty"])))
        .filter(|(p, _)| *p > 0.0)
        .collect()
}

fn handle(hub: &Hub, v: &Value, focus: &str) {
    let channel = v["channel"].as_str().unwrap_or("");
    let data = v["data"].as_array();
    // Use the first timestamp in the payload for the latency reading.
    let ts = data
        .and_then(|d| d.first())
        .and_then(|d| d["timestamp"].as_str())
        .and_then(parse_ts);
    if !channel.is_empty() || v.get("method").is_some() {
        // Only count real-time updates toward latency; snapshots can be old.
        let live = v["type"].as_str() == Some("update");
        hub.on_message(EX, if live { ts } else { None });
    }
    let data = match data {
        Some(d) => d,
        None => return,
    };
    match channel {
        "ticker" => {
            for t in data {
                let symbol = match t["symbol"].as_str() {
                    Some(s) => from_kraken(s),
                    None => continue,
                };
                hub.tick(Tick {
                    ex: EX,
                    symbol,
                    price: num(&t["last"]),
                    bid: num(&t["bid"]),
                    ask: num(&t["ask"]),
                    change_pct_24h: num(&t["change_pct"]),
                    volume_24h: num(&t["volume"]),
                    high_24h: num(&t["high"]),
                    low_24h: num(&t["low"]),
                    ts: t["timestamp"].as_str().and_then(parse_ts).unwrap_or_else(now_ms),
                });
            }
        }
        "trade" => {
            let out: Vec<Trade> = data
                .iter()
                .filter_map(|t| {
                    Some(Trade {
                        ex: EX,
                        symbol: from_kraken(t["symbol"].as_str()?),
                        price: num(&t["price"]),
                        size: num(&t["qty"]),
                        // Kraken reports the taker side directly.
                        side: if t["side"].as_str() == Some("buy") {
                            Side::Buy
                        } else {
                            Side::Sell
                        },
                        ts: t["timestamp"].as_str().and_then(parse_ts).unwrap_or_else(now_ms),
                    })
                })
                .collect();
            if !out.is_empty() {
                hub.trades(out);
            }
        }
        "book" => {
            let snapshot = v["type"].as_str() == Some("snapshot");
            for b in data {
                let symbol = match b["symbol"].as_str() {
                    Some(s) => from_kraken(s),
                    None => continue,
                };
                if symbol != focus {
                    continue;
                }
                hub.book(BookUpdate {
                    ex: EX,
                    symbol,
                    snapshot,
                    bids: levels(&b["bids"]),
                    asks: levels(&b["asks"]),
                    max_depth: Some(BOOK_LEVELS),
                });
            }
        }
        _ => {}
    }
}

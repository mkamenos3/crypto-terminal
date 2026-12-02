//! Coinbase Advanced Trade market-data WebSocket (public, no API key).
//! Docs: https://docs.cdp.coinbase.com/advanced-trade/docs/ws-channels
//!
//! Channels used:
//!  - heartbeats     keeps the connection open, 1 msg/sec
//!  - ticker         every symbol in the watchlist
//!  - market_trades  the focused symbol only
//!  - level2         the focused symbol only (arrives as channel "l2_data")

use super::{minus, send_json, Ws, STALE_AFTER};
use crate::hub::Hub;
use crate::types::*;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

const URL: &str = "wss://advanced-trade-ws.coinbase.com";
const EX: Exchange = Exchange::Coinbase;

async fn sub(ws: &mut Ws, kind: &str, channel: &str, products: &[String]) -> Result<(), String> {
    if products.is_empty() {
        return Ok(());
    }
    send_json(
        ws,
        json!({ "type": kind, "channel": channel, "product_ids": products }),
    )
    .await
}

pub async fn session(hub: Arc<Hub>, mut subs: watch::Receiver<Subs>) -> Result<(), String> {
    let (mut ws, _) = tokio_tungstenite::connect_async(URL)
        .await
        .map_err(|e| format!("connect: {e}"))?;

    let mut cur = subs.borrow_and_update().clone();
    send_json(&mut ws, json!({ "type": "subscribe", "channel": "heartbeats" })).await?;
    sub(&mut ws, "subscribe", "ticker", &cur.watchlist).await?;
    let focus = vec![cur.focus.clone()];
    sub(&mut ws, "subscribe", "market_trades", &focus).await?;
    sub(&mut ws, "subscribe", "level2", &focus).await?;
    hub.set_connected(EX, true);
    log::info!("coinbase connected");

    let mut last_seq: Option<i64> = None;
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
                let t_recv = std::time::Instant::now();
                let v: Value = match serde_json::from_str(text.as_str()) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if text.len() > 200_000 {
                    log::debug!("coinbase big msg {} KB, parse {:?}", text.len() / 1024, t_recv.elapsed());
                }
                // sequence_num counts every message on this connection. A gap
                // means we missed something (possibly a book update), so start
                // over with a fresh snapshot.
                if let Some(seq) = v["sequence_num"].as_i64() {
                    if let Some(prev) = last_seq {
                        if seq != prev + 1 {
                            return Err(format!("sequence gap {prev} -> {seq}"));
                        }
                    }
                    last_seq = Some(seq);
                }
                handle(&hub, &v, &cur.focus);
            }
            changed = subs.changed() => {
                if changed.is_err() { return Ok(()); }
                let new = subs.borrow_and_update().clone();
                let gone = minus(&cur.watchlist, &new.watchlist);
                let added = minus(&new.watchlist, &cur.watchlist);
                sub(&mut ws, "unsubscribe", "ticker", &gone).await?;
                sub(&mut ws, "subscribe", "ticker", &added).await?;
                if new.focus != cur.focus {
                    let old = vec![cur.focus.clone()];
                    let nf = vec![new.focus.clone()];
                    sub(&mut ws, "unsubscribe", "market_trades", &old).await?;
                    sub(&mut ws, "unsubscribe", "level2", &old).await?;
                    hub.clear_book(EX);
                    sub(&mut ws, "subscribe", "market_trades", &nf).await?;
                    sub(&mut ws, "subscribe", "level2", &nf).await?;
                    log::debug!("coinbase focus -> {}", new.focus);
                }
                cur = new;
            }
        }
    }
}

fn handle(hub: &Hub, v: &Value, focus: &str) {
    let ts = v["timestamp"].as_str().and_then(parse_ts);
    hub.on_message(EX, ts);
    let events = match v["events"].as_array() {
        Some(e) => e,
        None => return,
    };
    match v["channel"].as_str().unwrap_or("") {
        "ticker" => {
            for e in events {
                for t in e["tickers"].as_array().into_iter().flatten() {
                    let symbol = t["product_id"].as_str().unwrap_or("").to_string();
                    if symbol.is_empty() {
                        continue;
                    }
                    hub.tick(Tick {
                        ex: EX,
                        symbol,
                        price: num(&t["price"]),
                        bid: num(&t["best_bid"]),
                        ask: num(&t["best_ask"]),
                        change_pct_24h: num(&t["price_percent_chg_24_h"]),
                        volume_24h: num(&t["volume_24_h"]),
                        high_24h: num(&t["high_24_h"]),
                        low_24h: num(&t["low_24_h"]),
                        ts: ts.unwrap_or_else(now_ms),
                    });
                }
            }
        }
        "market_trades" => {
            let mut out = Vec::new();
            for e in events {
                let mut batch: Vec<Trade> = e["trades"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| {
                        Some(Trade {
                            ex: EX,
                            symbol: t["product_id"].as_str()?.to_string(),
                            price: num(&t["price"]),
                            size: num(&t["size"]),
                            // Coinbase reports the MAKER side. We show the
                            // aggressor (taker) side, so flip it: a trade that
                            // lifts the ask is reported as SELL but is a buy.
                            side: if t["side"].as_str() == Some("SELL") {
                                Side::Buy
                            } else {
                                Side::Sell
                            },
                            ts: t["time"].as_str().and_then(parse_ts).unwrap_or_else(now_ms),
                        })
                    })
                    .collect();
                // Coinbase sends newest first; store oldest first.
                batch.reverse();
                out.extend(batch);
            }
            if !out.is_empty() {
                hub.trades(out);
            }
        }
        "l2_data" => {
            for e in events {
                if e["product_id"].as_str() != Some(focus) {
                    continue; // late message for a symbol we just left
                }
                let mut bids = Vec::new();
                let mut asks = Vec::new();
                for u in e["updates"].as_array().into_iter().flatten() {
                    let lvl = (num(&u["price_level"]), num(&u["new_quantity"]));
                    if u["side"].as_str() == Some("bid") {
                        bids.push(lvl);
                    } else {
                        asks.push(lvl);
                    }
                }
                let snapshot = e["type"].as_str() == Some("snapshot");
                if snapshot {
                    log::debug!("coinbase book snapshot {focus}: {} levels", bids.len() + asks.len());
                }
                hub.book(BookUpdate {
                    ex: EX,
                    symbol: focus.to_string(),
                    snapshot,
                    bids,
                    asks,
                    max_depth: None,
                });
            }
        }
        _ => {}
    }
}

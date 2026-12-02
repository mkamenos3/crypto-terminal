//! Coinbase Advanced Trade market-data WebSocket (public, no API key).
//! Docs: https://docs.cdp.coinbase.com/advanced-trade/docs/ws-channels
//!
//! Channels used:
//!  - heartbeats     keeps the connection open, 1 msg/sec
//!  - ticker         every symbol in the watchlist
//!  - market_trades  the focused symbol only
//!  - level2         the focused symbol only (arrives as channel "l2_data")

use super::{connect, send_json, ticker_set, Ws, STALE_AFTER};
use crate::hub::Hub;
use crate::types::*;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

const URL: &str = "wss://advanced-trade-ws.coinbase.com";
const EX: Exchange = Exchange::Coinbase;
const GAP_QUIET: Duration = Duration::from_secs(3);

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

/// Subscriptions per channel, in the shape Coinbase confirms them.
type SubMap = BTreeMap<String, BTreeSet<String>>;

fn desired(s: &Subs) -> SubMap {
    let mut m = SubMap::new();
    m.insert("heartbeats".into(), ["heartbeats".to_string()].into());
    m.insert("ticker".into(), ticker_set(s).into_iter().collect());
    m.insert("market_trades".into(), [s.focus.clone()].into());
    m.insert("level2".into(), [s.focus.clone()].into());
    m
}

/// Coinbase rate-limits subscribe messages ("rate limit exceeded") and drops
/// the ones over the limit, so messages are spaced out.
const SEND_GAP: Duration = Duration::from_millis(150);

/// Send whatever (un)subscribes turn `actual` into `want`. Unsubscribes first.
async fn reconcile(ws: &mut Ws, want: &SubMap, actual: &SubMap) -> Result<(), String> {
    let empty = BTreeSet::new();
    let mut msgs: Vec<(&str, &str, Vec<String>)> = Vec::new();
    for (ch, have) in actual {
        let w = want.get(ch).unwrap_or(&empty);
        let extra: Vec<String> = have.difference(w).cloned().collect();
        if !extra.is_empty() && ch != "heartbeats" {
            msgs.push(("unsubscribe", ch.as_str(), extra));
        }
    }
    for (ch, w) in want {
        let have = actual.get(ch).unwrap_or(&empty);
        let missing: Vec<String> = w.difference(have).cloned().collect();
        if !missing.is_empty() {
            msgs.push(("subscribe", ch.as_str(), missing));
        }
    }
    for (kind, ch, ids) in msgs {
        if ch == "heartbeats" {
            send_json(ws, json!({ "type": kind, "channel": "heartbeats" })).await?;
        } else {
            sub(ws, kind, ch, &ids).await?;
        }
        tokio::time::sleep(SEND_GAP).await;
    }
    Ok(())
}

pub async fn session(hub: Arc<Hub>, mut subs: watch::Receiver<Subs>) -> Result<(), String> {
    let mut ws = connect(URL).await?;

    let mut cur = subs.borrow_and_update().clone();
    // What Coinbase has confirmed (its "subscriptions" message). We compare it
    // with what we want every couple of seconds and repair any difference, so
    // a dropped or rate-limited message heals itself.
    let mut actual = SubMap::new();
    reconcile(&mut ws, &desired(&cur), &actual).await?;
    let mut last_sent = Instant::now();
    hub.set_connected(EX, true);
    log::info!("coinbase connected");

    let mut check = tokio::time::interval(Duration::from_secs(2));
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_seq: Option<i64> = None;
    let mut quiet_until = Instant::now() + GAP_QUIET;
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
                if v["type"].as_str() == Some("error") {
                    log::warn!("coinbase error: {}", v["message"].as_str().unwrap_or("?"));
                    continue;
                }
                if v["channel"].as_str() == Some("subscriptions") {
                    if let Some(m) = v["events"][0]["subscriptions"].as_object() {
                        actual = m
                            .iter()
                            .map(|(k, ids)| {
                                let set = ids
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|x| x.as_str().map(String::from))
                                    .collect();
                                (k.clone(), set)
                            })
                            .collect();
                    }
                }
                // sequence_num counts every message on this connection. A gap
                // means we may have missed a book update, so ask for a fresh
                // order-book snapshot (no need to drop the whole connection).
                if let Some(seq) = v["sequence_num"].as_i64() {
                    if let Some(prev) = last_seq {
                        // Unsubscribing can itself leave gaps, so ignore gaps
                        // shortly after any subscription change.
                        if seq > prev + 1
                            && v["channel"].as_str() == Some("l2_data")
                            && Instant::now() > quiet_until
                        {
                            quiet_until = Instant::now() + GAP_QUIET;
                            log::warn!("coinbase sequence gap {prev} -> {seq}; refreshing book");
                            let f = vec![cur.focus.clone()];
                            sub(&mut ws, "unsubscribe", "level2", &f).await?;
                            tokio::time::sleep(SEND_GAP).await;
                            hub.clear_book(EX);
                            sub(&mut ws, "subscribe", "level2", &f).await?;
                            last_sent = Instant::now();
                            last_seq = Some(seq);
                            continue;
                        }
                    }
                    last_seq = Some(seq);
                }
                handle(&hub, &v, &cur.focus);
            }
            changed = subs.changed() => {
                if changed.is_err() { return Ok(()); }
                // Debounce: when someone flicks through coins quickly, only
                // the last one matters. Wait briefly and take the latest.
                tokio::time::sleep(Duration::from_millis(250)).await;
                let new = subs.borrow_and_update().clone();
                if new.focus != cur.focus {
                    hub.clear_book(EX);
                    log::debug!("coinbase focus -> {}", new.focus);
                }
                cur = new;
                quiet_until = Instant::now() + GAP_QUIET;
                reconcile(&mut ws, &desired(&cur), &actual).await?;
                last_sent = Instant::now();
            }
            _ = check.tick() => {
                // Give Coinbase time to confirm before judging.
                let want = desired(&cur);
                if last_sent.elapsed() > Duration::from_secs(2) && actual != want {
                    log::info!("coinbase subscriptions out of sync; repairing");
                    quiet_until = Instant::now() + GAP_QUIET;
                    reconcile(&mut ws, &want, &actual).await?;
                    last_sent = Instant::now();
                }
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
                    if lvl.0 <= 0.0 {
                        continue;
                    }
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

//! App entry: starts the exchange feeds, the UI batcher and exposes commands
//! the frontend can call. The frontend never talks to exchanges directly.

mod feeds;
mod hub;
mod rest;
mod store;
mod types;

use hub::{Batch, Hub};
use std::sync::Arc;
use std::time::Duration;
use store::Store;
use tauri::{Emitter, Manager, State};
use tokio::sync::watch;
use types::*;

const DEFAULT_WATCHLIST: [&str; 20] = [
    "BTC-USD", "ETH-USD", "SOL-USD", "XRP-USD", "DOGE-USD", "ADA-USD", "AVAX-USD", "LINK-USD",
    "DOT-USD", "LTC-USD", "BCH-USD", "SHIB-USD", "UNI-USD", "AAVE-USD", "XLM-USD", "NEAR-USD",
    "SUI-USD", "HBAR-USD", "ATOM-USD", "ETC-USD",
];

struct App {
    hub: Arc<Hub>,
    store: Arc<Store>,
    subs: watch::Sender<Subs>,
    products: tokio::sync::Mutex<Option<Vec<String>>>,
}

fn valid_symbol(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 20
        && s.contains('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Errors from the web UI, copied into the app log so they can be diagnosed
/// on machines without developer tools (e.g. installed release builds).
#[tauri::command]
fn ui_error(msg: String) {
    log::warn!("ui: {}", msg.chars().take(2000).collect::<String>());
}

#[tauri::command]
fn get_watchlist(app: State<'_, App>) -> Vec<String> {
    app.subs.borrow().watchlist.clone()
}

#[tauri::command(async)]
fn set_watchlist(app: State<'_, App>, list: Vec<String>) -> Result<Vec<String>, String> {
    let mut clean: Vec<String> = Vec::new();
    for s in list {
        let s = s.trim().to_uppercase();
        if valid_symbol(&s) && !clean.contains(&s) {
            clean.push(s);
        }
    }
    if clean.is_empty() {
        return Err("watchlist cannot be empty".into());
    }
    app.store.set("watchlist", &serde_json::to_string(&clean).unwrap());
    app.subs.send_modify(|s| s.watchlist = clean.clone());
    Ok(clean)
}

#[tauri::command]
fn get_focus(app: State<'_, App>) -> String {
    app.subs.borrow().focus.clone()
}

#[tauri::command(async)]
fn set_focus(app: State<'_, App>, symbol: String) -> Result<(), String> {
    let s = symbol.trim().to_uppercase();
    if !valid_symbol(&s) {
        return Err(format!("bad symbol {s}"));
    }
    app.store.set("focus", &s);
    app.subs.send_if_modified(|cur| {
        if cur.focus == s {
            false
        } else {
            cur.focus = s.clone();
            true
        }
    });
    Ok(())
}

#[tauri::command]
fn snapshot(app: State<'_, App>) -> Batch {
    app.hub.snapshot()
}

#[tauri::command(async)]
fn get_setting(app: State<'_, App>, key: String) -> Option<String> {
    app.store.get(&format!("ui.{key}"))
}

#[tauri::command(async)]
fn set_setting(app: State<'_, App>, key: String, value: String) {
    app.store.set(&format!("ui.{key}"), &value);
}

#[derive(serde::Serialize)]
struct CandleReply {
    source: Exchange,
    candles: Vec<Candle>,
}

/// Instant: whatever is cached in SQLite (may be empty on first run).
#[tauri::command(async)]
fn cached_candles(app: State<'_, App>, symbol: String, interval: String) -> CandleReply {
    let cb = app.store.candles(Exchange::Coinbase, &symbol, &interval);
    if !cb.is_empty() {
        return CandleReply { source: Exchange::Coinbase, candles: cb };
    }
    CandleReply {
        source: Exchange::Kraken,
        candles: app.store.candles(Exchange::Kraken, &symbol, &interval),
    }
}

/// Fresh history from the exchange REST API (Coinbase first, Kraken as backup),
/// merged into the SQLite cache. Returns the full cached series.
#[tauri::command]
async fn fetch_candles(
    app: State<'_, App>,
    symbol: String,
    interval: String,
) -> Result<CandleReply, String> {
    if rest::interval_secs(&interval).is_none() || !valid_symbol(&symbol) {
        return Err("bad request".into());
    }
    let (source, fresh) = match rest::coinbase_candles(&symbol, &interval).await {
        Ok(c) if !c.is_empty() => (Exchange::Coinbase, c),
        cb => {
            log::warn!("coinbase candles failed for {symbol} {interval}: {:?}", cb.err());
            match rest::kraken_candles(&symbol, &interval).await {
                Ok(c) => (Exchange::Kraken, c),
                Err(e) => return Err(e),
            }
        }
    };
    let store = app.store.clone();
    let sym = symbol.clone();
    let iv = interval.clone();
    let candles = tokio::task::spawn_blocking(move || {
        store.save_candles(source, &sym, &iv, &fresh);
        store.candles(source, &sym, &iv)
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(CandleReply { source, candles })
}

/// Coinbase USD spot products, for validating watchlist edits.
#[tauri::command]
async fn list_products(app: State<'_, App>) -> Result<Vec<String>, String> {
    let mut cache = app.products.lock().await;
    if let Some(p) = cache.as_ref() {
        return Ok(p.clone());
    }
    let p = rest::coinbase_usd_products().await?;
    *cache = Some(p.clone());
    Ok(p)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let store = Arc::new(Store::open(&dir.join("terminal.db"))?);
            log::info!("data folder: {}", dir.display());

            let watchlist: Vec<String> = store
                .get("watchlist")
                .and_then(|s| serde_json::from_str(&s).ok())
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| DEFAULT_WATCHLIST.iter().map(|s| s.to_string()).collect());
            let focus = store
                .get("focus")
                .unwrap_or_else(|| watchlist[0].clone());

            let hub = Arc::new(Hub::new());
            let (tx, rx) = watch::channel(Subs { watchlist, focus });

            // One task per exchange.
            tauri::async_runtime::spawn(feeds::run_forever(
                Exchange::Coinbase,
                hub.clone(),
                rx.clone(),
                feeds::coinbase::session,
            ));
            tauri::async_runtime::spawn(feeds::run_forever(
                Exchange::Kraken,
                hub.clone(),
                rx,
                feeds::kraken::session,
            ));

            // Clock check every 10 minutes, so the UTC clock and delay readings
            // stay accurate even when the PC's own clock drifts.
            let hc = hub.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    match rest::coinbase_clock_offset().await {
                        Ok((off, rtt)) => {
                            log::info!("clock offset vs Coinbase: {off} ms (rtt {rtt} ms)");
                            hc.set_clock_offset(off);
                        }
                        Err(e) => log::warn!("clock check failed: {e}"),
                    }
                    tokio::time::sleep(Duration::from_secs(600)).await;
                }
            });

            // UI batcher: at most 10 events per second, status once per second.
            let handle = app.handle().clone();
            let h = hub.clone();
            tauri::async_runtime::spawn(async move {
                let mut iv = tokio::time::interval(Duration::from_millis(100));
                iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut n: u64 = 0;
                loop {
                    iv.tick().await;
                    n += 1;
                    if let Some(batch) = h.drain(n % 10 == 0) {
                        let _ = handle.emit("md", batch);
                    }
                }
            });

            app.manage(App {
                hub,
                store,
                subs: tx,
                products: tokio::sync::Mutex::new(None),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ui_error,
            get_watchlist,
            set_watchlist,
            get_focus,
            set_focus,
            snapshot,
            get_setting,
            set_setting,
            cached_candles,
            fetch_candles,
            list_products
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

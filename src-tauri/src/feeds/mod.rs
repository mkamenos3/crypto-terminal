//! Exchange connections. One long-running task per exchange, each holding a
//! single multiplexed WebSocket. If the socket drops or goes quiet, the task
//! reconnects with exponential backoff (1s, 2s, 4s ... capped at 60s).

pub mod coinbase;
pub mod kraken;

use crate::hub::Hub;
use crate::types::{Exchange, Subs};
use futures_util::SinkExt;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

pub type Ws = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

/// If no message at all arrives for this long, the connection is treated as dead.
pub const STALE_AFTER: Duration = Duration::from_secs(15);

pub async fn send_json(ws: &mut Ws, v: serde_json::Value) -> Result<(), String> {
    ws.send(Message::Text(v.to_string().into()))
        .await
        .map_err(|e| e.to_string())
}

/// Run `session` forever, reconnecting with exponential backoff.
pub async fn run_forever<F, Fut>(
    ex: Exchange,
    hub: Arc<Hub>,
    subs: watch::Receiver<Subs>,
    session: F,
) where
    F: Fn(Arc<Hub>, watch::Receiver<Subs>) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut backoff = Duration::from_secs(1);
    loop {
        let started = Instant::now();
        let res = session(hub.clone(), subs.clone()).await;
        hub.set_connected(ex, false);
        if let Err(e) = res {
            log::warn!("{ex:?} feed error: {e}");
        }
        // A session that stayed up for a while counts as healthy: start over at 1s.
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        log::info!("{ex:?} reconnecting in {backoff:?}");
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

/// Items in `a` that are not in `b`.
pub fn minus(a: &[String], b: &[String]) -> Vec<String> {
    a.iter().filter(|x| !b.contains(x)).cloned().collect()
}

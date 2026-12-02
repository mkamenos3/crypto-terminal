//! In-memory market state, shared by the exchange feeds (writers) and the
//! UI batcher (reader). Feeds write as fast as messages arrive; the batcher
//! drains changes ~10 times per second and sends one event to the UI, so the
//! UI never has to keep up with raw message rates.

use crate::types::*;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};

/// Safety cap on trades held for one 100 ms UI batch. Only the focused symbol
/// streams trades, so real bursts stay far below this; it only protects memory
/// if the UI stops draining.
const MAX_TRADES_PER_BATCH: usize = 5000;
pub const BOOK_LEVELS: usize = 10;

/// Price key that sorts correctly for positive f64 values.
fn key(p: f64) -> u64 {
    p.to_bits()
}

#[derive(Default)]
struct Book {
    bids: BTreeMap<u64, f64>,
    asks: BTreeMap<u64, f64>,
}

impl Book {
    fn top(&self, n: usize) -> (Vec<(f64, f64)>, Vec<(f64, f64)>) {
        let bids = self
            .bids
            .iter()
            .rev()
            .take(n)
            .map(|(k, s)| (f64::from_bits(*k), *s))
            .collect();
        let asks = self
            .asks
            .iter()
            .take(n)
            .map(|(k, s)| (f64::from_bits(*k), *s))
            .collect();
        (bids, asks)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ExStatus {
    pub ex: Exchange,
    pub connected: bool,
    /// Smoothed delay between exchange timestamp and local receive time.
    pub latency_ms: Option<f64>,
    /// Local time of the last message received (unix ms).
    pub last_msg: i64,
    /// Messages received in the last second.
    pub msg_rate: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct BookView {
    pub ex: Exchange,
    pub symbol: String,
    pub bids: Vec<(f64, f64)>,
    pub asks: Vec<(f64, f64)>,
}

/// One UI update. Only contains what changed since the last batch.
#[derive(Clone, Debug, Serialize, Default)]
pub struct Batch {
    pub ticks: Vec<Tick>,
    pub trades: Vec<Trade>,
    pub books: Vec<BookView>,
    pub status: Vec<ExStatus>,
    /// Exchange time minus PC time (ms). The UI adds this to its clock.
    pub clock_offset_ms: i64,
}

struct State {
    ticks: HashMap<(Exchange, String), Tick>,
    dirty_ticks: HashSet<(Exchange, String)>,
    books: HashMap<Exchange, (String, Book)>,
    dirty_books: HashSet<Exchange>,
    trades: Vec<Trade>,
    status: HashMap<Exchange, ExStatus>,
    msg_count: HashMap<Exchange, u32>,
}

pub struct Hub {
    s: Mutex<State>,
    /// Exchange clock minus this PC's clock, in ms (measured against Coinbase).
    clock_offset: AtomicI64,
}

impl Hub {
    pub fn new() -> Self {
        let status = Exchange::ALL
            .iter()
            .map(|&ex| {
                (
                    ex,
                    ExStatus {
                        ex,
                        connected: false,
                        latency_ms: None,
                        last_msg: 0,
                        msg_rate: 0,
                    },
                )
            })
            .collect();
        Hub {
            s: Mutex::new(State {
                ticks: HashMap::new(),
                dirty_ticks: HashSet::new(),
                books: HashMap::new(),
                dirty_books: HashSet::new(),
                trades: Vec::new(),
                status,
                msg_count: HashMap::new(),
            }),
            clock_offset: AtomicI64::new(0),
        }
    }

    pub fn set_clock_offset(&self, ms: i64) {
        self.clock_offset.store(ms, Ordering::Relaxed);
    }

    /// "Now" on the exchange's clock (PC clock corrected by the measured offset).
    fn now(&self) -> i64 {
        now_ms() + self.clock_offset.load(Ordering::Relaxed)
    }

    pub fn set_connected(&self, ex: Exchange, connected: bool) {
        let mut s = self.s.lock();
        if let Some(st) = s.status.get_mut(&ex) {
            st.connected = connected;
            if !connected {
                st.latency_ms = None;
            }
        }
        if !connected {
            s.books.remove(&ex);
            s.dirty_books.insert(ex);
        }
    }

    /// Record that a message arrived; `exchange_ts` (unix ms) is used for the
    /// latency reading when the message carries a timestamp.
    pub fn on_message(&self, ex: Exchange, exchange_ts: Option<i64>) {
        let now = self.now();
        let mut s = self.s.lock();
        *s.msg_count.entry(ex).or_insert(0) += 1;
        if let Some(st) = s.status.get_mut(&ex) {
            st.last_msg = now;
            if let Some(ts) = exchange_ts {
                let d = (now - ts) as f64;
                // Ignore absurd values (clock jumps, replayed snapshots).
                if (-2000.0..10_000.0).contains(&d) {
                    st.latency_ms = Some(match st.latency_ms {
                        Some(prev) => prev * 0.8 + d * 0.2,
                        None => d,
                    });
                }
            }
        }
    }

    pub fn tick(&self, t: Tick) {
        let mut s = self.s.lock();
        let k = (t.ex, t.symbol.clone());
        s.ticks.insert(k.clone(), t);
        s.dirty_ticks.insert(k);
    }

    pub fn trades(&self, mut t: Vec<Trade>) {
        let mut s = self.s.lock();
        s.trades.append(&mut t);
        let n = s.trades.len();
        if n > MAX_TRADES_PER_BATCH {
            s.trades.drain(0..n - MAX_TRADES_PER_BATCH);
        }
    }

    pub fn book(&self, u: BookUpdate) {
        let mut s = self.s.lock();
        // An update is only meaningful on top of a snapshot for the same
        // symbol; otherwise we'd show a partial, wrong book.
        let has_base = matches!(s.books.get(&u.ex), Some((sym, _)) if *sym == u.symbol);
        if !u.snapshot && !has_base {
            return;
        }
        let entry = s
            .books
            .entry(u.ex)
            .or_insert_with(|| (u.symbol.clone(), Book::default()));
        if u.snapshot {
            *entry = (u.symbol.clone(), Book::default());
        }
        let book = &mut entry.1;
        for (p, q) in u.bids {
            if q == 0.0 {
                book.bids.remove(&key(p));
            } else {
                book.bids.insert(key(p), q);
            }
        }
        for (p, q) in u.asks {
            if q == 0.0 {
                book.asks.remove(&key(p));
            } else {
                book.asks.insert(key(p), q);
            }
        }
        if let Some(d) = u.max_depth {
            while book.bids.len() > d {
                book.bids.pop_first(); // lowest bid
            }
            while book.asks.len() > d {
                book.asks.pop_last(); // highest ask
            }
        }
        s.dirty_books.insert(u.ex);
    }

    /// Drop the order book for an exchange (e.g. when focus changes).
    pub fn clear_book(&self, ex: Exchange) {
        let mut s = self.s.lock();
        s.books.remove(&ex);
        s.dirty_books.insert(ex);
    }

    /// Take everything that changed since the last call.
    /// `with_status` forces status to be included (sent once per second).
    pub fn drain(&self, with_status: bool) -> Option<Batch> {
        let mut s = self.s.lock();
        let mut b = Batch::default();
        let dirty: Vec<_> = s.dirty_ticks.drain().collect();
        for k in dirty {
            if let Some(t) = s.ticks.get(&k) {
                b.ticks.push(t.clone());
            }
        }
        b.trades = std::mem::take(&mut s.trades);
        let dirty_books: Vec<_> = s.dirty_books.drain().collect();
        for ex in dirty_books {
            match s.books.get(&ex) {
                Some((sym, book)) => {
                    let (bids, asks) = book.top(BOOK_LEVELS);
                    b.books.push(BookView {
                        ex,
                        symbol: sym.clone(),
                        bids,
                        asks,
                    });
                }
                None => b.books.push(BookView {
                    ex,
                    symbol: String::new(),
                    bids: vec![],
                    asks: vec![],
                }),
            }
        }
        if with_status {
            let counts: HashMap<Exchange, u32> = s.msg_count.drain().collect();
            for st in s.status.values_mut() {
                st.msg_rate = counts.get(&st.ex).copied().unwrap_or(0);
            }
            b.status = s.status.values().cloned().collect();
            b.status.sort_by_key(|x| x.ex as u8);
            b.clock_offset_ms = self.clock_offset.load(Ordering::Relaxed);
        }
        if b.ticks.is_empty() && b.trades.is_empty() && b.books.is_empty() && b.status.is_empty() {
            None
        } else {
            Some(b)
        }
    }

    /// Full current state, used when the UI first loads.
    pub fn snapshot(&self) -> Batch {
        let s = self.s.lock();
        let mut b = Batch {
            ticks: s.ticks.values().cloned().collect(),
            ..Default::default()
        };
        for (ex, (sym, book)) in &s.books {
            let (bids, asks) = book.top(BOOK_LEVELS);
            b.books.push(BookView {
                ex: *ex,
                symbol: sym.clone(),
                bids,
                asks,
            });
        }
        b.status = s.status.values().cloned().collect();
        b.status.sort_by_key(|x| x.ex as u8);
        b.clock_offset_ms = self.clock_offset.load(Ordering::Relaxed);
        b
    }
}

//! Local SQLite file (in the app's data folder) holding recent candle history
//! and settings such as the watchlist, so charts open instantly on launch.

use crate::types::{Candle, Exchange};
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use std::path::Path;

/// Candles kept per (exchange, symbol, interval).
const KEEP: i64 = 2000;

pub struct Store {
    db: Mutex<Connection>,
}

fn ex_name(ex: Exchange) -> &'static str {
    match ex {
        Exchange::Coinbase => "coinbase",
        Exchange::Kraken => "kraken",
    }
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS candles (
                ex TEXT NOT NULL, symbol TEXT NOT NULL, iv TEXT NOT NULL, t INTEGER NOT NULL,
                o REAL, h REAL, l REAL, c REAL, v REAL,
                PRIMARY KEY (ex, symbol, iv, t)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        )?;
        Ok(Store { db: Mutex::new(db) })
    }

    pub fn candles(&self, ex: Exchange, symbol: &str, iv: &str) -> Vec<Candle> {
        let db = self.db.lock();
        let mut st = match db.prepare_cached(
            "SELECT t,o,h,l,c,v FROM (
                SELECT t,o,h,l,c,v FROM candles WHERE ex=?1 AND symbol=?2 AND iv=?3
                ORDER BY t DESC LIMIT ?4) ORDER BY t ASC",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        st.query_map(params![ex_name(ex), symbol, iv, KEEP], |r| {
            Ok(Candle {
                t: r.get(0)?,
                o: r.get(1)?,
                h: r.get(2)?,
                l: r.get(3)?,
                c: r.get(4)?,
                v: r.get(5)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    pub fn save_candles(&self, ex: Exchange, symbol: &str, iv: &str, cs: &[Candle]) {
        if cs.is_empty() {
            return;
        }
        let mut db = self.db.lock();
        let tx = match db.transaction() {
            Ok(t) => t,
            Err(_) => return,
        };
        {
            let mut ins = match tx.prepare_cached(
                "INSERT OR REPLACE INTO candles (ex,symbol,iv,t,o,h,l,c,v) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            ) {
                Ok(s) => s,
                Err(_) => return,
            };
            for c in cs {
                let _ = ins.execute(params![ex_name(ex), symbol, iv, c.t, c.o, c.h, c.l, c.c, c.v]);
            }
            // Trim old rows so the file stays small.
            let _ = tx.execute(
                "DELETE FROM candles WHERE ex=?1 AND symbol=?2 AND iv=?3 AND t < (
                    SELECT t FROM candles WHERE ex=?1 AND symbol=?2 AND iv=?3
                    ORDER BY t DESC LIMIT 1 OFFSET ?4)",
                params![ex_name(ex), symbol, iv, KEEP - 1],
            );
        }
        let _ = tx.commit();
    }

    pub fn get(&self, k: &str) -> Option<String> {
        let db = self.db.lock();
        db.query_row("SELECT v FROM kv WHERE k=?1", params![k], |r| r.get(0))
            .ok()
    }

    pub fn set(&self, k: &str, v: &str) {
        let db = self.db.lock();
        let _ = db.execute(
            "INSERT OR REPLACE INTO kv (k,v) VALUES (?1,?2)",
            params![k, v],
        );
    }
}

# Crypto Terminal

A Bloomberg-style crypto terminal for Windows, macOS and Linux. Live prices to the millisecond from
**free public exchange data** (Coinbase + Kraken WebSockets). No API keys, no paid
services, no cloud server. It costs $0 to run.

### ⬇ [Download the latest release](https://github.com/mkamenos3/crypto-terminal/releases/latest)

| System | File to download | Notes |
|---|---|---|
| **Windows** | `…_x64-setup.exe` (3.5 MB) | If Windows says "Windows protected your PC", click **More info → Run anyway**. |
| **macOS** (Apple Silicon + Intel) | `…_universal.dmg` (8.7 MB) | See the first-launch step below. Needs macOS 11 or newer. |
| **Linux** | `.AppImage`, `.deb` or `.rpm` | AppImage: `chmod +x` it and run. Debian/Ubuntu: `sudo apt install ./file.deb`. |

**First launch on a Mac:** open the .dmg and drag Crypto Terminal into Applications. The app isn't
notarised by Apple (that needs a paid developer account), so the first time you open it macOS blocks it.
Go to **System Settings → Privacy & Security**, scroll down, click **Open Anyway** next to
"Crypto Terminal", and confirm. After that it opens normally.

![layout](docs/screenshot.png)

**Stack:** Rust (tokio, tokio-tungstenite, rusqlite) · Tauri 2 · TypeScript + Vite · TradingView lightweight-charts

## What this project demonstrates
- **Real-time systems in async Rust:** one long-lived WebSocket task per exchange, with automatic reconnect,
  exponential backoff, connect timeouts and stale-connection detection.
- **Normalising multiple data sources:** Coinbase and Kraken use different message formats, symbol names and
  trade-side conventions; both are converted into one common Tick / Trade / BookUpdate model.
- **Handling real-world API limits:** Coinbase silently drops subscription bursts ("rate limit exceeded"), so the
  client debounces changes, paces outgoing messages, and every 2 s reconciles its subscriptions against the
  server-confirmed list, repairing any drift.
- **UI performance under load:** order-book and trade updates are merged in memory and pushed to the UI in
  10 Hz batches containing only what changed, so thousands of trades per second never stutter the screen.
- **Order-book maintenance:** snapshot + incremental updates, depth trimming, ignoring stale updates after a
  symbol switch, and falling back to a second venue while a 4 MB snapshot (38k price levels) loads.
- **Time accuracy:** NTP-style clock-offset measurement against the exchange's millisecond clock, so latency
  readings and the UTC clock stay correct even when the PC clock drifts.
- **Local persistence + packaging:** SQLite candle cache for instant chart loads, REST backfill with
  fallback, and native installers for Windows, macOS (universal) and Linux, built automatically by
  GitHub Actions on every release.

## What's on screen

| Area | What it shows |
|---|---|
| **Top bar** | Command bar · status light + delay (ms) per exchange · UTC clock with milliseconds |
| **Ticker tape** | Scrolling prices for your watchlist (hover pauses it, click a coin to open it) |
| **Watchlist** (left) | Pair, last price (flashes green/red), 24h %, 24h $ volume, 24h trend line. Click a row to switch. |
| **Chart** (centre) | Candles + volume + EMA-20 (amber) + live last-price line. Intervals 1S 1M 5M 15M 1H 4H 1D. Hover for OHLC. |
| **Order book** (right) | 10 bid/ask levels with size bars, spread. Switch Coinbase / Kraken with CB / KR. |
| **Time & Sales** (bottom) | Every trade: time (ms, UTC), price, size, $ value, buy/sell, exchange. Trades ≥ $50k are highlighted. |

Status lights: 🟢 live · 🟠 connected but no data for 5 s · 🔴 disconnected (it reconnects by itself).
The delay is how long data takes to get from the exchange to your PC.

## Commands (type anywhere, or press `/`)

| Type | Does |
|---|---|
| `BTC` or `BTC GP` | Open BTC-USD (chart, book, trades) |
| `ETH BOOK` | Open ETH and highlight the order book |
| `SOL TAS` | Open SOL and highlight time & sales |
| `5M`, `1H`, `1D` … | Change chart interval |
| `BTC GP 4H` | Symbol + function + interval at once |
| `ADD PEPE` / `DEL PEPE` | Add / remove a coin from the watchlist (saved) |
| `CB` / `KR` | Order book from Coinbase / Kraken |
| `HELP` | Show all commands |

Keys: `Ctrl+K` (`Cmd+K` on Mac) or `/` jumps to the command bar · `↑` `↓` move through the watchlist · `1`–`7` set interval · `Tab` accepts a suggestion · `Esc` leaves the command bar.
You can also click **EDIT** on the watchlist to add or remove coins.

## Running it

### Option A: the installer (normal use)
Download the installer for your system (see the table above) from [Releases](https://github.com/mkamenos3/crypto-terminal/releases/latest)
and double-click it. (If you built it yourself, it's in `src-tauri\target\release\bundle\nsis\`.)
On Windows it installs like any app and adds a Start-menu shortcut.

### Option B: dev mode (when changing the code)
Open PowerShell in this folder and run:

```powershell
npm run tauri dev
```

The first start takes a few minutes (it compiles Rust); later starts take seconds.
Edits to files in `src\` show up instantly; edits to `src-tauri\src\` restart the app.

### Building a new installer
```powershell
npm run tauri build
```
Takes 5-10 minutes. The output goes to `src-tauri\target\release\bundle\`:
- `nsis\Crypto Terminal_<version>_x64-setup.exe` is the normal installer (recommended)
- `msi\Crypto Terminal_<version>_x64_en-US.msi` is the same app as an MSI package

Windows SmartScreen may warn "unknown publisher" because the app isn't code-signed
(signing costs money). Click **More info → Run anyway**.

### Releases for all three systems (automatic)
`.github/workflows/release.yml` builds Windows, macOS (one universal app for Apple Silicon and Intel)
and Linux installers on GitHub's free build machines and attaches them to a **draft** release.
To make a new release: bump the version in `package.json`, `src-tauri/tauri.conf.json` and
`src-tauri/Cargo.toml`, push, then run the **release** workflow from the Actions tab (or push a tag
like `v0.1.2`). Check the draft on the Releases page and click **Publish** when happy.

## Where your data lives
`terminal.db` (SQLite), in `%APPDATA%\com.local.cryptoterminal\` on Windows,
`~/Library/Application Support/com.local.cryptoterminal/` on macOS and
`~/.local/share/com.local.cryptoterminal/` on Linux. It holds your watchlist, settings and
recent candle history so charts open instantly. Delete it to reset everything.

## How it works (short version)
- **Rust core** (`src-tauri/src`) does all networking. It keeps **one WebSocket per exchange**,
  reconnects with exponential backoff (1 s → 2 s → … → 60 s), and converts every exchange's messages
  into one common Tick / Trade / BookUpdate format (`types.rs`).
- Latest state lives in memory (`hub.rs`). A batcher sends the UI **one update every 100 ms** with
  only what changed, so the screen never stutters even when thousands of trades arrive.
- Only the focused coin gets trades + order book; the watchlist uses the lighter ticker channel.
  This keeps us well inside the exchanges' free limits.
- Chart history comes from the exchanges' public REST endpoints (Coinbase, Kraken as backup) and is
  cached in SQLite (`store.rs`). 1-second candles are built from live trades.
- The app measures your PC clock against Coinbase's server clock every 10 minutes and corrects the
  clock and delay readings, so they stay accurate even if Windows' clock drifts.
- **Frontend** (`src/`) is plain TypeScript + Vite with TradingView's free `lightweight-charts`.

## Data sources (all free, public, no keys)
- Coinbase Advanced Trade WebSocket: `wss://advanced-trade-ws.coinbase.com` (ticker, market_trades, level2, heartbeats)
- Kraken WebSocket v2: `wss://ws.kraken.com/v2` (ticker, trade, book)
- Coinbase public REST: `api.coinbase.com/api/v3/brokerage/market/...` (candles, products, server time)
- Kraken public REST: `api.kraken.com/0/public/OHLC`

Binance.com is deliberately not used (it blocks US users).

## Ideas for later
Price alerts as Windows notifications · portfolio tracker · news feed · more exchanges.

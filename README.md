# yfinance (QuantVibe MIT Rust + PyO3 Port)

A clean-room, **MIT-licensed** Rust + PyO3 drop-in replacement for Python `yfinance`.

Built for low memory overhead, GIL-free concurrent multi-ticker downloads, deterministic chart adjustment & repair, strict `HTTP 429` rate-limit signaling, and **zero `Pandas4Warning` deprecation spam** on pandas 3.x.

## Highlights

- **MIT License** with strictly commercial-friendly permissive Rust crate dependencies (`MIT`, `Apache-2.0`, `BSD`, `ISC`, `Zlib`, `Unicode-3.0`).
- **Compiled Rust Core (`yfinance._core`)**:
  - Async `reqwest` (`rustls-tls`, `gzip`, `cookies`) transport with automatic Yahoo cookie/crumb acquisition and 401/403 retry.
  - Bounded TTL response caching via `moka` (`YfData.cache_get.cache_clear()`).
  - Bounded-concurrency parallel `download(...)` across ticker batches using Tokio.
  - Pure-Rust parsers for `/v8/finance/chart`, `/v10/finance/quoteSummary`, `/ws/fundamentals-timeseries`, `/v7/finance/options`, `/v1/finance/screener`, and `/v1/finance/search`.
- **Drop-In Python API Compatibility**:
  - `Ticker`, `Tickers`, `download`, `screen`, `Search`, `EquityQuery`, `FundQuery`, `FastInfo`, `Options`, `YfData`, `exceptions`.
  - Full `session=` support: pass a custom `requests.Session` (including replay/test adapters) and requests still flow through the exact same compiled Rust parsers.
  - Clean `pandas >= 2.2` / `pandas 3.x` DataFrame construction with zero `Pandas4Warning` or `FutureWarning`.

## Installation

### From Source (Python + PyO3 wheel)

```bash
maturin build --release
pip install target/wheels/yfinance-*.whl
```

### Pure Rust Library

```toml
[dependencies]
quantvibe-yfinance = { git = "https://github.com/quant-vibe/yfinance.git" }
```

## Quick Start (Python)

```python
import yfinance as yf

# Single ticker history, metadata, fast_info, info, options, financials, news
aapl = yf.Ticker("AAPL")
hist = aapl.history(period="6mo", interval="1d", auto_adjust=True)
meta = aapl.get_history_metadata()
price = aapl.fast_info["last_price"]
profile = aapl.info
expirations = aapl.options
chain = aapl.option_chain(expirations[0])
income = aapl.financials
news = aapl.news

# Concurrent multi-ticker download (Rust async batch)
df = yf.download(["SPY", "QQQ", "NVDA"], period="3mo", interval="1d")

# Screener (EquityQuery & predefined)
query = yf.EquityQuery(
    "and",
    [
        yf.EquityQuery("is-in", ["exchange", "NMS", "NYQ"]),
        yf.EquityQuery("gte", ["intradaymarketcap", 2_000_000_000]),
        yf.EquityQuery("gte", ["intradayprice", 10.0]),
    ],
)
leaders = yf.screen(query, size=250, sortField="intradaymarketcap", sortAsc=False)
gainers = yf.screen("day_gainers", count=25)

# Symbol search
results = yf.Search("NVIDIA", max_results=10)
```

## Quick Start (Rust)

```rust
use yfinance_core::{fetch_chart, HistoryOptions, YahooClient, YahooClientConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = YahooClient::new(YahooClientConfig::default())?;
    let chart = fetch_chart(&client, "AAPL", &HistoryOptions::default()).await?;
    println!("Fetched {} bars for {}", chart.timestamps.len(), chart.symbol);
    Ok(())
}
```

## Testing & Verification

```bash
# Pure Rust formatting, lint, and tests
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test

# Build PyO3 wheel and run Python compatibility suite
maturin build --release
pytest -v -W error::FutureWarning python_tests
```

## License

MIT — see [LICENSE](LICENSE).

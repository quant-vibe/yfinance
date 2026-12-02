# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.0] - 2026-12-02

### Added
- Clean-room MIT-licensed Rust core (`quantvibe-yfinance` / `yfinance_core`) with async `reqwest` (`rustls-tls`, `gzip`, `cookies`), automatic Yahoo cookie/crumb authentication and 401/403 refresh, bounded Tokio concurrency, and bounded TTL caching via `moka`.
- PyO3 `abi3-py311` native extension (`yfinance._core`) and drop-in Python `yfinance` API covering:
  - `Ticker` (`history`, `get_history_metadata`, `fast_info`, `info`, `options`, `option_chain`, `news`, `financials`/`income_stmt`, `balance_sheet`, `cashflow`, `quarterly_*`, `dividends`, `splits`, `actions`, `capital_gains`, `earnings_dates`, `insider_transactions`, `institutional_holders`, `mutualfund_holders`, `major_holders`, `upgrades_downgrades`, `recommendations`, `calendar`).
  - `Tickers` and parallel Rust-backed `download(...)`.
  - `EquityQuery`, `FundQuery`, and `screen(...)` (custom POST queries + predefined GET screeners).
  - `Search(...)` for symbol and news search.
  - `YfData.cache_get.cache_clear()` and custom `session=` replay compatibility.
  - Strict `YFRateLimitError` (`status_code = 429`) fail-closed signaling and zero `Pandas4Warning` on pandas 3.x.
- GitHub Actions CI (`ci.yml`) and multi-platform tag-triggered Release (`release.yml`) workflows.

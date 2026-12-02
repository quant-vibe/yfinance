from __future__ import annotations

from typing import Any, Iterable

import pandas as pd

from . import _core
from .exceptions import YFDataException, YFRateLimitError, translate_core_error
from .ticker import Ticker, infer_exchange_tz, parsed_chart_to_dataframe, to_epoch_seconds


def _normalize_tickers_arg(tickers: str | Iterable[str]) -> list[str]:
    if isinstance(tickers, str):
        parts = [s.strip().upper() for s in tickers.replace(",", " ").split() if s.strip()]
    else:
        parts = [str(s).strip().upper() for s in tickers if str(s).strip()]
    return list(dict.fromkeys(parts))


def download(
    tickers: str | Iterable[str],
    start: Any = None,
    end: Any = None,
    actions: bool = False,
    threads: bool | int = True,
    ignore_tz: bool | None = None,
    group_by: str = "column",
    auto_adjust: bool | None = True,
    back_adjust: bool = False,
    repair: bool = False,
    keepna: bool = False,
    progress: bool = True,
    period: str | None = None,
    interval: str = "1d",
    prepost: bool = False,
    proxy: str | None = None,
    rounding: bool = False,
    timeout: float | int | None = 10,
    session: Any = None,
    multi_level_index: bool = True,
) -> pd.DataFrame:
    """Download historical OHLCV bars for one or more tickers.

    When `session is None`, executes concurrent Rust async HTTP fetches via `yfinance._core`.
    """
    del threads, progress
    eff_auto_adjust = True if auto_adjust is None else bool(auto_adjust)
    eff_ignore_tz = (
        bool(ignore_tz)
        if ignore_tz is not None
        else (str(interval).strip().lower() not in {"1m", "2m", "5m", "15m", "30m", "60m", "90m", "1h"})
    )

    symbols = _normalize_tickers_arg(tickers)
    if not symbols:
        return pd.DataFrame()

    frames: dict[str, pd.DataFrame] = {}

    if session is None:
        start_eps = [to_epoch_seconds(start, tz_name=infer_exchange_tz(s)) for s in symbols]
        end_eps = [to_epoch_seconds(end, tz_name=infer_exchange_tz(s)) for s in symbols]
        has_bounds = any(x is not None for x in start_eps) or any(x is not None for x in end_eps)
        eff_period = period if not has_bounds else None
        if eff_period is None and not has_bounds:
            eff_period = "1mo"
        timeout_int = int(timeout) if timeout is not None and float(timeout) > 0 else None

        try:
            batch = _core.fetch_charts_batch_py(
                symbols,
                eff_period,
                interval,
                None,
                None,
                bool(prepost),
                bool(actions),
                eff_auto_adjust,
                bool(back_adjust),
                bool(repair),
                bool(keepna),
                bool(rounding),
                timeout_int,
                start_eps if has_bounds else None,
                end_eps if has_bounds else None,
                proxy,
            )
        except Exception as exc:
            raise translate_core_error(exc) from None

        for sym, parsed, err_msg, status_code in batch:
            if status_code == 429 or (err_msg and "429" in err_msg):
                raise YFRateLimitError(err_msg or "429 Too Many Requests")
            if parsed is not None:
                df = parsed_chart_to_dataframe(
                    parsed,
                    actions=bool(actions),
                    auto_adjust=eff_auto_adjust,
                    ignore_tz=eff_ignore_tz,
                )
                if not df.empty:
                    frames[sym] = df
    else:
        # Validate interval & period upfront for parity with the native Rust batch path.
        try:
            _core.build_chart_query_params_py(
                period if (start is None and end is None) else None,
                interval,
                0 if start is not None else None,
                1 if end is not None else None,
                bool(prepost),
            )
        except Exception as exc:
            raise translate_core_error(exc) from None

        for sym in symbols:
            tk = Ticker(sym, session=session, proxy=proxy)
            df = tk.history(
                period=period,
                interval=interval,
                start=start,
                end=end,
                prepost=prepost,
                actions=actions,
                auto_adjust=eff_auto_adjust,
                back_adjust=back_adjust,
                repair=repair,
                keepna=keepna,
                proxy=proxy,
                rounding=rounding,
                timeout=timeout,
                raise_errors=False,
            )
            if not df.empty:
                if eff_ignore_tz and isinstance(df.index, pd.DatetimeIndex) and df.index.tz is not None:
                    df = df.copy()
                    df.index = df.index.tz_localize(None)
                frames[sym] = df

    if not frames:
        return pd.DataFrame()

    if len(symbols) == 1 and len(frames) == 1:
        sym = next(iter(frames))
        df = frames[sym]
        if not multi_level_index:
            return df
        if str(group_by).strip().lower() == "ticker":
            mi = pd.MultiIndex.from_tuples([(sym, c) for c in df.columns], names=["Ticker", "Price"])
        else:
            mi = pd.MultiIndex.from_tuples([(c, sym) for c in df.columns], names=["Price", "Ticker"])
        out = df.copy()
        out.columns = mi
        return out

    # Multi-ticker assembly.
    ordered_syms = [s for s in symbols if s in frames]
    combined = pd.concat({s: frames[s] for s in ordered_syms}, axis=1)
    combined.columns.names = ["Ticker", "Price"]
    if str(group_by).strip().lower() != "ticker":
        combined = combined.swaplevel(0, 1, axis=1)
        combined = combined.sort_index(axis=1, level=0, sort_remaining=False)
        combined.columns.names = ["Price", "Ticker"]
    return combined

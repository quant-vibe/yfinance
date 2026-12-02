from __future__ import annotations

import datetime as dt
import json
from collections import namedtuple
from typing import Any, Iterable, Sequence

import numpy as np
import pandas as pd

from . import _core
from .data import QUERY2_BASE, session_get_text
from .exceptions import YFDataException, YFException, YFRateLimitError, translate_core_error
from .fast_info import FastInfo

Options = namedtuple("Options", ["calls", "puts", "underlying"])

_DEFAULT_INFO_MODULES: list[str] = [
    "assetProfile",
    "summaryProfile",
    "summaryDetail",
    "price",
    "financialData",
    "defaultKeyStatistics",
    "quoteType",
    "calendarEvents",
]


def infer_exchange_tz(symbol: str) -> str:
    """Infer Yahoo exchange timezone for localizing naive start/end date boundaries."""
    sym = str(symbol or "").strip().upper()
    if sym.endswith(("-USD", "-USDT", "-USDC", "/USD", "/USDT")):
        return "UTC"
    if sym.endswith(".HK"):
        return "Asia/Hong_Kong"
    if sym.endswith((".SS", ".SZ", ".BJ")):
        return "Asia/Shanghai"
    if sym.endswith(".L"):
        return "Europe/London"
    if sym.endswith(".T") or sym in {"^N225", "^TOPX"}:
        return "Asia/Tokyo"
    if sym.endswith((".TO", ".V")):
        return "America/Toronto"
    if sym.endswith((".PA", ".DE", ".AS", ".MI", ".MC", ".BR")):
        return "Europe/Berlin"
    if sym.endswith(".AX"):
        return "Australia/Sydney"
    return "America/New_York"


def _localize_safe(ts: pd.Timestamp, tz_name: str) -> pd.Timestamp:
    """Localize a naive Timestamp in `tz_name` safely across DST transitions."""
    if ts.tzinfo is not None:
        return ts
    return ts.tz_localize(tz_name, ambiguous=True, nonexistent="shift_forward")


def to_epoch_seconds(value: Any, *, tz_name: str = "America/New_York") -> int | None:
    """Convert str/date/datetime/Timestamp/int/float into UTC Unix epoch seconds.

    Naive dates/timestamps are localized in ``tz_name`` (exchange timezone), matching yfinance.
    """
    if value is None:
        return None
    if isinstance(value, bool):
        raise ValueError("Boolean is not a valid timestamp")
    if isinstance(value, (int, float)):
        return int(value)
    if isinstance(value, pd.Timestamp):
        ts = _localize_safe(value, tz_name)
        return int(ts.tz_convert("UTC").timestamp())
    if isinstance(value, dt.datetime):
        ts = _localize_safe(pd.Timestamp(value), tz_name)
        return int(ts.tz_convert("UTC").timestamp())
    if isinstance(value, dt.date):
        ts = _localize_safe(pd.Timestamp(dt.datetime(value.year, value.month, value.day)), tz_name)
        return int(ts.tz_convert("UTC").timestamp())
    if isinstance(value, str):
        raw = value.strip()
        if not raw:
            return None
        ts = pd.Timestamp(raw)
        if pd.isna(ts):
            raise ValueError(f"Invalid date string: {value!r}")
        ts = _localize_safe(ts, tz_name)
        return int(ts.tz_convert("UTC").timestamp())
    raise TypeError(f"Unsupported date/time value: {value!r}")


def parsed_chart_to_dataframe(
    parsed: dict[str, Any],
    *,
    actions: bool = True,
    auto_adjust: bool = True,
    ignore_tz: bool = False,
) -> pd.DataFrame:
    """Build a pandas DataFrame from Rust `ParsedChart` with zero pandas 3/4 deprecation warnings."""
    timestamps = parsed.get("timestamps") or []
    is_intraday = bool(parsed.get("is_intraday", False))
    idx_name = "Datetime" if is_intraday else "Date"

    if auto_adjust:
        cols = ["Open", "High", "Low", "Close", "Volume"]
    else:
        cols = ["Open", "High", "Low", "Close", "Adj Close", "Volume"]
    if actions:
        cols.extend(["Dividends", "Stock Splits"])
        if parsed.get("has_capital_gains"):
            cols.append("Capital Gains")

    if not timestamps:
        empty_idx = pd.DatetimeIndex([], name=idx_name)
        return pd.DataFrame(columns=cols, index=empty_idx)

    ts_arr = np.asarray(timestamps, dtype=np.int64)
    idx_utc = pd.to_datetime(ts_arr, unit="s", utc=True).as_unit("s")
    tz_name = str(parsed.get("timezone") or "America/New_York").strip() or "America/New_York"
    try:
        idx = idx_utc.tz_convert(tz_name)
    except Exception:
        idx = idx_utc

    if not is_intraday:
        idx = idx.normalize()
    if ignore_tz:
        idx = idx.tz_localize(None)
    idx = pd.DatetimeIndex(idx, name=idx_name)

    vol_arr = np.asarray(parsed["volume"], dtype=np.float64)
    if np.isfinite(vol_arr).all():
        vol_col: np.ndarray = vol_arr.astype(np.int64)
    else:
        vol_col = vol_arr

    data: dict[str, Any] = {
        "Open": np.asarray(parsed["open"], dtype=np.float64),
        "High": np.asarray(parsed["high"], dtype=np.float64),
        "Low": np.asarray(parsed["low"], dtype=np.float64),
        "Close": np.asarray(parsed["close"], dtype=np.float64),
    }
    if not auto_adjust:
        data["Adj Close"] = np.asarray(parsed["adj_close"], dtype=np.float64)
    data["Volume"] = vol_col

    if actions:
        data["Dividends"] = np.asarray(parsed["dividends"], dtype=np.float64)
        data["Stock Splits"] = np.asarray(parsed["stock_splits"], dtype=np.float64)
        if parsed.get("has_capital_gains"):
            data["Capital Gains"] = np.asarray(parsed["capital_gains"], dtype=np.float64)

    return pd.DataFrame(data, index=idx)


def _financial_table_to_dataframe(tbl: dict[str, Any]) -> pd.DataFrame:
    dates = tbl.get("dates") or []
    index = tbl.get("index") or []
    values = tbl.get("values") or []
    if not dates or not index:
        return pd.DataFrame()
    cols = pd.DatetimeIndex(pd.to_datetime(dates, format="%Y-%m-%d"))
    arr = np.asarray(values, dtype=np.float64)
    return pd.DataFrame(arr, index=index, columns=cols)


def _contracts_to_dataframe(rows: list[dict[str, Any]]) -> pd.DataFrame:
    columns = [
        "contractSymbol",
        "lastTradeDate",
        "strike",
        "lastPrice",
        "bid",
        "ask",
        "change",
        "percentChange",
        "volume",
        "openInterest",
        "impliedVolatility",
        "inTheMoney",
        "contractSize",
        "currency",
    ]
    if not rows:
        return pd.DataFrame(columns=columns)
    df = pd.DataFrame(rows)
    for col in columns:
        if col not in df.columns:
            df[col] = np.nan
    if "lastTradeDate" in df.columns:
        raw_dates = pd.to_numeric(df["lastTradeDate"], errors="coerce")
        df["lastTradeDate"] = pd.to_datetime(raw_dates, unit="s", utc=True)
    return df[columns]


class Ticker:
    """Drop-in `yfinance.Ticker` backed by the compiled Rust core (`yfinance._core`)."""

    def __init__(
        self,
        ticker: str,
        session: Any = None,
        proxy: str | None = None,
    ) -> None:
        self.ticker: str = str(ticker or "").strip().upper()
        self.symbol: str = self.ticker
        self._session = session
        self._proxy = proxy
        self._history_metadata: dict[str, Any] = {}
        self._fast_info_obj: FastInfo | None = None
        self._info_cache: dict[str, Any] | None = None
        self._options_expirations: dict[str, int] | None = None
        self._summary_cache: dict[tuple[str, ...], str] = {}

    def __repr__(self) -> str:
        return f"yfinance.Ticker object <{self.ticker}>"

    def _fetch_chart_raw(
        self,
        *,
        period: str | None = None,
        interval: str = "1d",
        start: Any = None,
        end: Any = None,
        prepost: bool = False,
        actions: bool = True,
        auto_adjust: bool = True,
        back_adjust: bool = False,
        repair: bool = False,
        keepna: bool = False,
        rounding: bool = False,
        timeout: float | int | None = 10,
        proxy: str | None = None,
    ) -> dict[str, Any]:
        tz_for_bounds = str(
            self._history_metadata.get("exchangeTimezoneName") or infer_exchange_tz(self.ticker)
        )
        start_ep = to_epoch_seconds(start, tz_name=tz_for_bounds)
        end_ep = to_epoch_seconds(end, tz_name=tz_for_bounds)
        eff_period = period if (start_ep is None and end_ep is None) else None
        if eff_period is None and start_ep is None and end_ep is None:
            eff_period = "1mo"
        timeout_int = int(timeout) if timeout is not None and float(timeout) > 0 else None
        eff_proxy = proxy if proxy is not None else self._proxy

        if self._session is None:
            try:
                return _core.fetch_chart_py(
                    self.ticker,
                    eff_period,
                    interval,
                    start_ep,
                    end_ep,
                    bool(prepost),
                    bool(actions),
                    bool(auto_adjust),
                    bool(back_adjust),
                    bool(repair),
                    bool(keepna),
                    bool(rounding),
                    timeout_int,
                    eff_proxy,
                )
            except Exception as exc:
                raise translate_core_error(exc) from None

        try:
            params = _core.build_chart_query_params_py(
                eff_period,
                interval,
                start_ep,
                end_ep,
                bool(prepost),
            )
        except Exception as exc:
            raise translate_core_error(exc) from None

        url = f"{QUERY2_BASE}/v8/finance/chart/{_core.encode_symbol_py(self.ticker)}"
        status, body = session_get_text(
            self._session,
            url,
            params=params,
            needs_crumb=False,
            use_cache=False,
            allow_404=True,
            timeout=float(timeout) if timeout is not None else 10.0,
        )
        if status == 404 or not body.strip():
            return {
                "symbol": self.ticker,
                "timezone": "America/New_York",
                "is_intraday": interval.strip().lower() in {"1m", "2m", "5m", "15m", "30m", "60m", "90m", "1h"},
                "timestamps": [],
                "open": [],
                "high": [],
                "low": [],
                "close": [],
                "adj_close": [],
                "volume": [],
                "dividends": [],
                "stock_splits": [],
                "capital_gains": [],
                "has_capital_gains": False,
                "meta_json": "{}",
            }

        try:
            return _core.parse_chart_json_py(
                self.ticker,
                body,
                interval,
                bool(actions),
                bool(auto_adjust),
                bool(back_adjust),
                bool(repair),
                bool(keepna),
                bool(rounding),
            )
        except Exception as exc:
            raise translate_core_error(exc) from None

    def history(
        self,
        period: str | None = None,
        interval: str = "1d",
        start: Any = None,
        end: Any = None,
        prepost: bool = False,
        actions: bool = True,
        auto_adjust: bool = True,
        back_adjust: bool = False,
        repair: bool = False,
        keepna: bool = False,
        proxy: str | None = None,
        rounding: bool = False,
        timeout: float | int | None = 10,
        raise_errors: bool = False,
    ) -> pd.DataFrame:
        try:
            parsed = self._fetch_chart_raw(
                period=period,
                interval=interval,
                start=start,
                end=end,
                prepost=prepost,
                actions=actions,
                auto_adjust=auto_adjust,
                back_adjust=back_adjust,
                repair=repair,
                keepna=keepna,
                rounding=rounding,
                timeout=timeout,
                proxy=proxy,
            )
        except YFRateLimitError:
            raise
        except Exception:
            if raise_errors:
                raise
            return pd.DataFrame(columns=["Open", "High", "Low", "Close", "Volume"])

        meta_str = parsed.get("meta_json") or "{}"
        try:
            meta_obj = json.loads(meta_str)
            if isinstance(meta_obj, dict) and meta_obj:
                self._history_metadata = meta_obj
        except Exception:
            pass

        return parsed_chart_to_dataframe(
            parsed,
            actions=bool(actions),
            auto_adjust=bool(auto_adjust),
            ignore_tz=False,
        )

    def get_history_metadata(self, proxy: str | None = None) -> dict[str, Any]:
        if not self._history_metadata:
            try:
                self.history(period="5d", interval="1d", proxy=proxy)
            except YFRateLimitError:
                raise
            except Exception:
                pass
        return dict(self._history_metadata)

    @property
    def history_metadata(self) -> dict[str, Any]:
        return self.get_history_metadata()

    @property
    def fast_info(self) -> FastInfo:
        if self._fast_info_obj is None:
            self._fast_info_obj = FastInfo(self)
        return self._fast_info_obj

    def _fetch_quote_summary_str(
        self,
        modules: Sequence[str],
        timeout: float = 15.0,
        proxy: str | None = None,
    ) -> str | None:
        eff_proxy = proxy if proxy is not None else self._proxy
        key = tuple(modules)
        if eff_proxy is None and key in self._summary_cache:
            return self._summary_cache[key]

        if self._session is None:
            try:
                raw = _core.fetch_quote_summary_json_py(
                    self.ticker, list(modules), int(timeout), eff_proxy
                )
            except Exception as exc:
                err = translate_core_error(exc)
                if isinstance(err, YFRateLimitError):
                    raise err from None
                if getattr(err, "status_code", None) == 404:
                    return None
                raise err from None
            if eff_proxy is None:
                self._summary_cache[key] = raw
            return raw

        url = f"{QUERY2_BASE}/v10/finance/quoteSummary/{_core.encode_symbol_py(self.ticker)}"
        params = [
            ("modules", ",".join(modules)),
            ("corsDomain", "finance.yahoo.com"),
            ("formatted", "false"),
        ]
        status, text = session_get_text(
            self._session,
            url,
            params=params,
            needs_crumb=True,
            use_cache=True,
            allow_404=True,
            timeout=timeout,
        )
        if status == 404 or not text.strip():
            return None
        if eff_proxy is None:
            self._summary_cache[key] = text
        return text

    def get_info(self, proxy: str | None = None) -> dict[str, Any]:
        eff_proxy = proxy if proxy is not None else self._proxy
        if eff_proxy is None and self._info_cache is not None:
            return dict(self._info_cache)

        if self._session is None:
            try:
                info_str = _core.fetch_info_json_py(self.ticker, 15, eff_proxy)
            except Exception as exc:
                raise translate_core_error(exc) from None
            info = json.loads(info_str)
            out = info if isinstance(info, dict) else {}
            if eff_proxy is None:
                self._info_cache = out
            return dict(out)

        summary_str: str | None = None
        try:
            summary_str = self._fetch_quote_summary_str(_DEFAULT_INFO_MODULES, proxy=eff_proxy)
        except YFRateLimitError:
            raise
        except Exception:
            summary_str = None

        chart_meta_str: str | None = None
        try:
            parsed = self._fetch_chart_raw(
                period="5d", interval="1d", actions=False, auto_adjust=False, proxy=eff_proxy
            )
            if parsed.get("timestamps"):
                chart_meta_str = parsed.get("meta_json")
        except YFRateLimitError:
            raise
        except Exception:
            chart_meta_str = None

        info_str = _core.parse_info_json_py(summary_str, chart_meta_str)
        info = json.loads(info_str)
        out = info if isinstance(info, dict) else {}
        if eff_proxy is None:
            self._info_cache = out
        return dict(out)

    @property
    def info(self) -> dict[str, Any]:
        return self.get_info()

    # ------------------------------------------------------------------
    # Actions: dividends, splits, capital gains
    # ------------------------------------------------------------------
    @property
    def actions(self) -> pd.DataFrame:
        df = self.history(period="max", interval="1d", actions=True, auto_adjust=True)
        cols = [c for c in ("Dividends", "Stock Splits", "Capital Gains") if c in df.columns]
        if df.empty or not cols:
            return pd.DataFrame(columns=["Dividends", "Stock Splits"])
        sub = df[cols]
        mask = (sub != 0.0).any(axis=1)
        return sub.loc[mask].copy()

    @property
    def dividends(self) -> pd.Series:
        act = self.actions
        if "Dividends" not in act.columns or act.empty:
            return pd.Series(dtype=np.float64, name="Dividends")
        s = act["Dividends"]
        return s.loc[s != 0.0].copy()

    @property
    def splits(self) -> pd.Series:
        act = self.actions
        if "Stock Splits" not in act.columns or act.empty:
            return pd.Series(dtype=np.float64, name="Stock Splits")
        s = act["Stock Splits"]
        return s.loc[s != 0.0].copy()

    @property
    def capital_gains(self) -> pd.Series:
        act = self.actions
        if "Capital Gains" not in act.columns or act.empty:
            return pd.Series(dtype=np.float64, name="Capital Gains")
        s = act["Capital Gains"]
        return s.loc[s != 0.0].copy()

    # ------------------------------------------------------------------
    # Options chains
    # ------------------------------------------------------------------
    def _fetch_options_parsed(
        self,
        date_epoch: int | None = None,
        *,
        proxy: str | None = None,
    ) -> dict[str, Any]:
        eff_proxy = proxy if proxy is not None else self._proxy
        if self._session is None:
            try:
                raw_str = _core.fetch_options_json_py(self.ticker, date_epoch, 15, eff_proxy)
            except Exception as exc:
                raise translate_core_error(exc) from None
            return json.loads(raw_str)

        url = f"{QUERY2_BASE}/v7/finance/options/{_core.encode_symbol_py(self.ticker)}"
        params = [("date", str(date_epoch))] if date_epoch is not None else []
        status, text = session_get_text(
            self._session,
            url,
            params=params,
            needs_crumb=True,
            use_cache=False,
            allow_404=True,
        )
        if status == 404 or not text.strip():
            return {"expirations": [], "calls": [], "puts": [], "underlying": {}}
        try:
            return json.loads(_core.parse_options_json_py(text))
        except Exception as exc:
            raise translate_core_error(exc) from None

    @property
    def options(self) -> tuple[str, ...]:
        if self._options_expirations is None:
            parsed = self._fetch_options_parsed(None)
            self._options_expirations = {
                str(iso): int(ep) for iso, ep in (parsed.get("expirations") or [])
            }
        return tuple(self._options_expirations.keys())

    def option_chain(self, date: str | None = None, proxy: str | None = None, tz: Any = None) -> Options:
        del tz
        date_epoch: int | None = None
        if date is not None:
            if self._options_expirations is None:
                parsed_exps = self._fetch_options_parsed(None, proxy=proxy)
                self._options_expirations = {
                    str(iso): int(ep) for iso, ep in (parsed_exps.get("expirations") or [])
                }
            if date not in (self._options_expirations or {}):
                raise ValueError(
                    f"Expiration `{date}` cannot be found. Available expirations are: {list((self._options_expirations or {}).keys())}"
                )
            date_epoch = self._options_expirations[date]

        parsed = self._fetch_options_parsed(date_epoch, proxy=proxy)
        if self._options_expirations is None and parsed.get("expirations"):
            self._options_expirations = {
                str(iso): int(ep) for iso, ep in parsed["expirations"]
            }
        calls_df = _contracts_to_dataframe(parsed.get("calls") or [])
        puts_df = _contracts_to_dataframe(parsed.get("puts") or [])
        underlying = parsed.get("underlying") if isinstance(parsed.get("underlying"), dict) else {}
        return Options(calls=calls_df, puts=puts_df, underlying=underlying)

    # ------------------------------------------------------------------
    # Financial statements (annual & quarterly)
    # ------------------------------------------------------------------
    def _fetch_statement(
        self,
        kind: str,
        freq: str = "yearly",
        *,
        pretty: bool = True,
        proxy: str | None = None,
    ) -> pd.DataFrame:
        eff_proxy = proxy if proxy is not None else self._proxy
        if self._session is None:
            try:
                tbl = _core.fetch_financials_py(
                    self.ticker, kind, freq, 15, bool(pretty), eff_proxy
                )
            except Exception as exc:
                raise translate_core_error(exc) from None
            return _financial_table_to_dataframe(tbl)

        try:
            params = _core.build_fundamentals_params_py(kind, freq)
        except Exception as exc:
            raise translate_core_error(exc) from None
        url = f"{QUERY2_BASE}/ws/fundamentals-timeseries/v1/finance/timeseries/{_core.encode_symbol_py(self.ticker)}"
        status, text = session_get_text(
            self._session,
            url,
            params=params,
            needs_crumb=False,
            use_cache=True,
            allow_404=True,
        )
        if status == 404 or not text.strip():
            return pd.DataFrame()
        tbl = _core.parse_fundamentals_json_py(text, bool(pretty))
        return _financial_table_to_dataframe(tbl)

    def get_income_stmt(
        self, freq: str = "yearly", pretty: bool = True, proxy: str | None = None
    ) -> pd.DataFrame:
        return self._fetch_statement("income", freq, pretty=pretty, proxy=proxy)

    def get_balance_sheet(
        self, freq: str = "yearly", pretty: bool = True, proxy: str | None = None
    ) -> pd.DataFrame:
        return self._fetch_statement("balance_sheet", freq, pretty=pretty, proxy=proxy)

    def get_cashflow(
        self, freq: str = "yearly", pretty: bool = True, proxy: str | None = None
    ) -> pd.DataFrame:
        return self._fetch_statement("cashflow", freq, pretty=pretty, proxy=proxy)

    @property
    def financials(self) -> pd.DataFrame:
        return self.get_income_stmt("yearly")

    @property
    def income_stmt(self) -> pd.DataFrame:
        return self.get_income_stmt("yearly")

    @property
    def quarterly_financials(self) -> pd.DataFrame:
        return self.get_income_stmt("quarterly")

    @property
    def quarterly_income_stmt(self) -> pd.DataFrame:
        return self.get_income_stmt("quarterly")

    @property
    def balance_sheet(self) -> pd.DataFrame:
        return self.get_balance_sheet("yearly")

    @property
    def balancesheet(self) -> pd.DataFrame:
        return self.get_balance_sheet("yearly")

    @property
    def quarterly_balance_sheet(self) -> pd.DataFrame:
        return self.get_balance_sheet("quarterly")

    @property
    def quarterly_balancesheet(self) -> pd.DataFrame:
        return self.get_balance_sheet("quarterly")

    @property
    def cashflow(self) -> pd.DataFrame:
        return self.get_cashflow("yearly")

    @property
    def cash_flow(self) -> pd.DataFrame:
        return self.get_cashflow("yearly")

    @property
    def quarterly_cashflow(self) -> pd.DataFrame:
        return self.get_cashflow("quarterly")

    @property
    def quarterly_cash_flow(self) -> pd.DataFrame:
        return self.get_cashflow("quarterly")

    # ------------------------------------------------------------------
    # News
    # ------------------------------------------------------------------
    def get_news(self, count: int = 10, tab: str = "news", proxy: str | None = None) -> list[dict[str, Any]]:
        del tab
        eff_proxy = proxy if proxy is not None else self._proxy
        if self._session is None:
            try:
                raw_str = _core.fetch_news_json_py(self.ticker, int(count), 15, eff_proxy)
            except Exception as exc:
                raise translate_core_error(exc) from None
            parsed = json.loads(raw_str)
            return list(parsed) if isinstance(parsed, list) else []

        url = f"{QUERY2_BASE}/v1/finance/search"
        params = [
            ("q", self.ticker),
            ("quotesCount", "1"),
            ("newsCount", str(int(count))),
            ("listsCount", "0"),
        ]
        status, text = session_get_text(
            self._session,
            url,
            params=params,
            needs_crumb=False,
            use_cache=True,
            allow_404=True,
        )
        if status == 404 or not text.strip():
            return []
        search_res = json.loads(_core.parse_search_json_py(text))
        news_raw = search_res.get("news") or []
        norm_str = _core.normalize_news_json_py(json.dumps(news_raw))
        return list(json.loads(norm_str))

    @property
    def news(self) -> list[dict[str, Any]]:
        return self.get_news()

    # ------------------------------------------------------------------
    # Analyst actions, insiders, institutional holders, earnings dates, calendar
    # ------------------------------------------------------------------
    def get_upgrades_downgrades(self) -> pd.DataFrame:
        raw = self._fetch_quote_summary_str(["upgradeDowngradeHistory"])
        if not raw:
            return pd.DataFrame()
        rows = json.loads(_core.parse_upgrades_downgrades_json_py(raw))
        if not rows:
            return pd.DataFrame()
        df = pd.DataFrame(rows)
        epochs = pd.to_numeric(df.pop("epochGradeDate"), errors="coerce")
        df.index = pd.DatetimeIndex(pd.to_datetime(epochs, unit="s", utc=True), name="GradeDate").tz_localize(None)
        return df

    @property
    def upgrades_downgrades(self) -> pd.DataFrame:
        return self.get_upgrades_downgrades()

    def get_insider_transactions(self) -> pd.DataFrame:
        raw = self._fetch_quote_summary_str(["insiderTransactions"])
        if not raw:
            return pd.DataFrame()
        rows = json.loads(_core.parse_insider_transactions_json_py(raw))
        if not rows:
            return pd.DataFrame()
        df = pd.DataFrame(rows)
        if "Start Date" in df.columns:
            sd = pd.to_numeric(df["Start Date"], errors="coerce")
            df["Start Date"] = pd.to_datetime(sd, unit="s", utc=True).dt.tz_localize(None)
        return df

    @property
    def insider_transactions(self) -> pd.DataFrame:
        return self.get_insider_transactions()

    def get_institutional_holders(self) -> pd.DataFrame:
        raw = self._fetch_quote_summary_str(["institutionOwnership"])
        if not raw:
            return pd.DataFrame()
        rows = json.loads(_core.parse_ownership_holders_json_py(raw, "institutionOwnership"))
        if not rows:
            return pd.DataFrame()
        df = pd.DataFrame(rows)
        if "Date Reported" in df.columns:
            dr = pd.to_numeric(df["Date Reported"], errors="coerce")
            df["Date Reported"] = pd.to_datetime(dr, unit="s", utc=True).dt.tz_localize(None)
        return df

    @property
    def institutional_holders(self) -> pd.DataFrame:
        return self.get_institutional_holders()

    def get_mutualfund_holders(self) -> pd.DataFrame:
        raw = self._fetch_quote_summary_str(["fundOwnership"])
        if not raw:
            return pd.DataFrame()
        rows = json.loads(_core.parse_ownership_holders_json_py(raw, "fundOwnership"))
        if not rows:
            return pd.DataFrame()
        df = pd.DataFrame(rows)
        if "Date Reported" in df.columns:
            dr = pd.to_numeric(df["Date Reported"], errors="coerce")
            df["Date Reported"] = pd.to_datetime(dr, unit="s", utc=True).dt.tz_localize(None)
        return df

    @property
    def mutualfund_holders(self) -> pd.DataFrame:
        return self.get_mutualfund_holders()

    def get_major_holders(self) -> pd.DataFrame:
        raw = self._fetch_quote_summary_str(["majorHoldersBreakdown"])
        if not raw:
            return pd.DataFrame()
        data = json.loads(_core.parse_major_holders_json_py(raw))
        if not data:
            return pd.DataFrame()
        return pd.DataFrame({"Value": data})

    @property
    def major_holders(self) -> pd.DataFrame:
        return self.get_major_holders()

    def get_recommendations(self) -> pd.DataFrame:
        raw = self._fetch_quote_summary_str(["recommendationTrend"])
        if not raw:
            return pd.DataFrame()
        rows = json.loads(_core.parse_recommendations_json_py(raw))
        return pd.DataFrame(rows) if rows else pd.DataFrame()

    @property
    def recommendations(self) -> pd.DataFrame:
        return self.get_recommendations()

    @property
    def recommendations_summary(self) -> pd.DataFrame:
        return self.get_recommendations()

    def get_calendar(self) -> dict[str, Any]:
        raw = self._fetch_quote_summary_str(["calendarEvents"])
        if not raw:
            return {}
        data = json.loads(_core.parse_calendar_json_py(raw))
        if not isinstance(data, dict):
            return {}
        for single_key in ("Dividend Date", "Ex-Dividend Date"):
            val = data.get(single_key)
            if isinstance(val, (int, float)) and not isinstance(val, bool):
                data[single_key] = dt.datetime.fromtimestamp(int(val), tz=dt.timezone.utc).date()
        if isinstance(data.get("Earnings Date"), list):
            data["Earnings Date"] = [
                dt.datetime.fromtimestamp(int(v), tz=dt.timezone.utc).date()
                if isinstance(v, (int, float)) and not isinstance(v, bool)
                else v
                for v in data["Earnings Date"]
            ]
        return data

    @property
    def calendar(self) -> dict[str, Any]:
        return self.get_calendar()

    def get_earnings_dates(self, limit: int = 12) -> pd.DataFrame:
        raw = self._fetch_quote_summary_str(["calendarEvents", "earningsHistory"])
        if not raw:
            return pd.DataFrame()
        rows = json.loads(_core.parse_earnings_dates_json_py(raw))
        if not rows:
            return pd.DataFrame()
        df = pd.DataFrame(rows[: max(1, int(limit))])
        epochs = pd.to_numeric(df.pop("epochDate"), errors="coerce")
        df.index = pd.DatetimeIndex(
            pd.to_datetime(epochs, unit="s", utc=True),
            name="Earnings Date",
        ).tz_convert("America/New_York")
        return df

    @property
    def earnings_dates(self) -> pd.DataFrame:
        return self.get_earnings_dates()


class Tickers:
    """Multi-ticker container matching `yfinance.Tickers`."""

    def __init__(self, tickers: str | Iterable[str], session: Any = None) -> None:
        if isinstance(tickers, str):
            syms = [s.strip().upper() for s in tickers.replace(",", " ").split() if s.strip()]
        else:
            syms = [str(s).strip().upper() for s in tickers if str(s).strip()]
        self.symbols: list[str] = list(dict.fromkeys(syms))
        self.tickers: dict[str, Ticker] = {
            sym: Ticker(sym, session=session) for sym in self.symbols
        }
        self._session = session

    def history(self, **kwargs: Any) -> pd.DataFrame:
        from .multi import download

        kwargs.setdefault("session", self._session)
        return download(self.symbols, **kwargs)

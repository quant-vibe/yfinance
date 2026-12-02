from __future__ import annotations

import json
import math
from typing import Any, Iterator

from . import _core
from .data import QUERY2_BASE, session_get_text
from .exceptions import YFException, YFRateLimitError, translate_core_error

FAST_INFO_KEYS: tuple[str, ...] = (
    "currency",
    "day_high",
    "day_low",
    "exchange",
    "fifty_day_average",
    "last_price",
    "last_volume",
    "market_cap",
    "open",
    "previous_close",
    "quote_type",
    "regular_market_previous_close",
    "shares",
    "ten_day_average_volume",
    "three_month_average_volume",
    "timezone",
    "two_hundred_day_average",
    "year_change",
    "year_high",
    "year_low",
)

_SUBUNIT_CURRENCIES = frozenset({"GBp", "GBX", "ZAc", "ZAC", "ILA", "ILa"})


class FastInfo:
    """Lazy, mapping- and attribute-accessible Yahoo Finance `fast_info` container."""

    def __init__(self, ticker: Any) -> None:
        self._ticker = ticker
        self._data: dict[str, Any] | None = None
        self._shares_hydrated: bool = False

    def _ensure_loaded(self) -> dict[str, Any]:
        if self._data is not None:
            return self._data

        sym = self._ticker.ticker
        session = self._ticker._session
        proxy = self._ticker._proxy
        if session is None:
            try:
                raw = _core.fetch_fast_info_py(sym, None, None, proxy)
            except Exception as exc:
                raise translate_core_error(exc) from None
            self._data = {k: raw.get(k) for k in FAST_INFO_KEYS}
            return self._data

        url = f"{QUERY2_BASE}/v8/finance/chart/{_core.encode_symbol_py(sym)}"
        params = [
            ("range", "1y"),
            ("interval", "1d"),
            ("includePrePost", "false"),
            ("events", "div,splits,capitalGains"),
        ]
        status, body = session_get_text(
            session,
            url,
            params=params,
            needs_crumb=False,
            use_cache=True,
            allow_404=True,
        )
        if status == 404 or not body.strip():
            self._data = {k: None for k in FAST_INFO_KEYS}
            return self._data

        try:
            raw = _core.compute_fast_info_from_chart_json_py(sym, body, None)
        except YFException:
            raise
        except Exception as exc:
            raise translate_core_error(exc) from None
        self._data = {k: raw.get(k) for k in FAST_INFO_KEYS}
        return self._data

    def _ensure_shares_loaded(self) -> dict[str, Any]:
        data = self._ensure_loaded()
        if self._shares_hydrated or (
            data.get("shares") is not None and data.get("market_cap") is not None
        ):
            return data

        self._shares_hydrated = True
        sym = self._ticker.ticker
        session = self._ticker._session
        proxy = self._ticker._proxy

        shares: int | None = None
        mcap: float | None = None

        try:
            if session is None:
                shares, mcap = _core.fetch_shares_and_market_cap_py(sym, 15, proxy)
            else:
                raw_qs = self._ticker._fetch_quote_summary_str(
                    ["defaultKeyStatistics", "price", "summaryDetail"]
                )
                if raw_qs:
                    shares, mcap = _core.extract_shares_and_market_cap_json_py(raw_qs)
        except YFRateLimitError:
            raise
        except Exception as exc:
            translated = translate_core_error(exc)
            if isinstance(translated, YFRateLimitError):
                raise translated from None
            # Indices, FX pairs, or crypto tickers may lack shares/quoteSummary data.
            return data

        if shares is not None and shares > 0:
            data["shares"] = int(shares)

        if mcap is not None and math.isfinite(float(mcap)) and float(mcap) > 0.0:
            data["market_cap"] = float(mcap)
        elif data.get("shares") and data.get("last_price"):
            scale = 0.01 if data.get("currency") in _SUBUNIT_CURRENCIES else 1.0
            derived = float(data["shares"]) * float(data["last_price"]) * scale
            if math.isfinite(derived) and derived > 0.0:
                data["market_cap"] = derived

        return data

    def _read_key(self, key: str) -> Any:
        if key in ("shares", "market_cap"):
            return self._ensure_shares_loaded().get(key)
        return self._ensure_loaded().get(key)

    def keys(self) -> list[str]:
        return list(FAST_INFO_KEYS)

    def values(self) -> list[Any]:
        data = self._ensure_shares_loaded()
        return [data.get(k) for k in FAST_INFO_KEYS]

    def items(self) -> list[tuple[str, Any]]:
        data = self._ensure_shares_loaded()
        return [(k, data.get(k)) for k in FAST_INFO_KEYS]

    def get(self, key: str, default: Any = None) -> Any:
        if key not in FAST_INFO_KEYS:
            return default
        val = self._read_key(key)
        return default if val is None else val

    def toJSON(self, indent: int = 4) -> str:  # noqa: N802
        data = self._ensure_shares_loaded()
        return json.dumps({k: data.get(k) for k in FAST_INFO_KEYS}, indent=indent)

    def __getitem__(self, key: str) -> Any:
        if key not in FAST_INFO_KEYS:
            raise KeyError(key)
        return self._read_key(key)

    def __contains__(self, key: object) -> bool:
        return key in FAST_INFO_KEYS

    def __iter__(self) -> Iterator[str]:
        return iter(FAST_INFO_KEYS)

    def __len__(self) -> int:
        return len(FAST_INFO_KEYS)

    def __getattr__(self, name: str) -> Any:
        if name in FAST_INFO_KEYS:
            return self._read_key(name)
        raise AttributeError(f"'FastInfo' object has no attribute {name!r}")

    def __repr__(self) -> str:
        return f"lazy-loading dict with keys = {list(FAST_INFO_KEYS)}"

from __future__ import annotations

import json
from typing import Any, Iterator

from . import _core
from .data import QUERY2_BASE, session_get_text
from .exceptions import YFException, translate_core_error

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


class FastInfo:
    """Lazy, mapping- and attribute-accessible Yahoo Finance `fast_info` container."""

    def __init__(self, ticker: Any) -> None:
        self._ticker = ticker
        self._data: dict[str, Any] | None = None

    def _ensure_loaded(self) -> dict[str, Any]:
        if self._data is not None:
            return self._data

        sym = self._ticker.ticker
        session = self._ticker._session
        if session is None:
            try:
                raw = _core.fetch_fast_info_py(sym, None, None)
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

    def keys(self) -> list[str]:
        return list(FAST_INFO_KEYS)

    def values(self) -> list[Any]:
        data = self._ensure_loaded()
        return [data.get(k) for k in FAST_INFO_KEYS]

    def items(self) -> list[tuple[str, Any]]:
        data = self._ensure_loaded()
        return [(k, data.get(k)) for k in FAST_INFO_KEYS]

    def get(self, key: str, default: Any = None) -> Any:
        if key not in FAST_INFO_KEYS:
            return default
        val = self._ensure_loaded().get(key)
        return default if val is None else val

    def toJSON(self, indent: int = 4) -> str:  # noqa: N802
        return json.dumps({k: self.get(k) for k in FAST_INFO_KEYS}, indent=indent)

    def __getitem__(self, key: str) -> Any:
        if key not in FAST_INFO_KEYS:
            raise KeyError(key)
        return self._ensure_loaded().get(key)

    def __contains__(self, key: object) -> bool:
        return key in FAST_INFO_KEYS

    def __iter__(self) -> Iterator[str]:
        return iter(FAST_INFO_KEYS)

    def __len__(self) -> int:
        return len(FAST_INFO_KEYS)

    def __getattr__(self, name: str) -> Any:
        if name in FAST_INFO_KEYS:
            return self._ensure_loaded().get(name)
        raise AttributeError(f"'FastInfo' object has no attribute {name!r}")

    def __repr__(self) -> str:
        return f"lazy-loading dict with keys = {list(FAST_INFO_KEYS)}"

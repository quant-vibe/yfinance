"""MIT-licensed Rust + PyO3 drop-in port of yfinance."""

from __future__ import annotations

from . import data, exceptions
from .data import YfData
from .exceptions import (
    YFDataException,
    YFException,
    YFInvalidPeriodError,
    YFPricesMissingError,
    YFRateLimitError,
    YFTickerMissingError,
)
from .fast_info import FastInfo
from .multi import download
from .query import EquityQuery, FundQuery, Query
from .screener import screen
from .search import Search
from .ticker import Options, Ticker, Tickers

__version__ = "1.0.0"
__backend__ = "quantvibe-yfinance-rs"


def set_tz_cache_location(cache_dir: str) -> None:
    """No-op compatibility helper (timezone handling is compiled directly into Rust)."""
    del cache_dir


__all__ = [
    "__version__",
    "__backend__",
    "Ticker",
    "Tickers",
    "Options",
    "FastInfo",
    "download",
    "screen",
    "Search",
    "Query",
    "EquityQuery",
    "FundQuery",
    "YfData",
    "data",
    "exceptions",
    "YFException",
    "YFDataException",
    "YFPricesMissingError",
    "YFTickerMissingError",
    "YFInvalidPeriodError",
    "YFRateLimitError",
    "set_tz_cache_location",
]

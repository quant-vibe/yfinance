from __future__ import annotations

from typing import Any


class YFException(Exception):
    """Base exception for yfinance."""

    def __init__(self, message: str = "", *, status_code: int | None = None) -> None:
        super().__init__(message)
        self.status_code = status_code


class YFDataException(YFException):
    """Raised when Yahoo Finance returns an error or invalid payload."""


class YFPricesMissingError(YFDataException):
    """Raised when price data is missing for a ticker."""


class YFTickerMissingError(YFDataException):
    """Raised when a ticker symbol cannot be resolved."""


class YFInvalidPeriodError(YFException, ValueError):
    """Raised when an unsupported period or interval is requested."""


class YFRateLimitError(YFException):
    """Raised when Yahoo Finance responds with HTTP 429 Too Many Requests."""

    def __init__(self, message: str = "Too Many Requests. Rate limited.") -> None:
        text = str(message or "Too Many Requests. Rate limited.")
        if "429" not in text and "too many requests" not in text.lower() and "rate limit" not in text.lower():
            text = f"429 Too Many Requests: {text}"
        super().__init__(text, status_code=429)


def translate_core_error(exc: BaseException) -> YFException | ValueError:
    """Convert native Rust `_core` exceptions into public `yfinance.exceptions` types."""
    from . import _core

    if isinstance(exc, YFException):
        return exc
    if isinstance(exc, _core.CoreRateLimitError):
        return YFRateLimitError(str(exc))
    if isinstance(exc, _core.CoreInvalidPeriodError):
        return YFInvalidPeriodError(str(exc))
    if isinstance(exc, _core.CoreInvalidQueryError):
        return ValueError(str(exc))
    if isinstance(exc, _core.CoreHttpStatusError):
        msg = str(exc)
        status: int | None = None
        if msg.startswith("HTTP "):
            parts = msg.split()
            if len(parts) >= 2 and parts[1].isdigit():
                status = int(parts[1])
        if status == 429:
            return YFRateLimitError(msg)
        return YFDataException(msg, status_code=status)
    return YFDataException(str(exc))


def is_rate_limit_status(status_code: int | None, body: Any = "") -> bool:
    if status_code == 429:
        return True
    low = str(body or "").lower()
    return "too many requests" in low or "rate limit" in low

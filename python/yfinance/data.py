from __future__ import annotations

import threading
import urllib.parse
import weakref
from collections import OrderedDict
from dataclasses import dataclass, field
from typing import Any, Mapping, Sequence

from . import _core
from .exceptions import YFDataException, YFRateLimitError, is_rate_limit_status

QUERY1_BASE = "https://query1.finance.yahoo.com"
QUERY2_BASE = "https://query2.finance.yahoo.com"
FC_URL = "https://fc.yahoo.com"

_MAX_SESSION_CACHE_ENTRIES = 256
_MAX_FALLBACK_SESSIONS = 32


@dataclass
class _SessionState:
    crumb: str | None = None
    get_cache: OrderedDict[str, tuple[int, str]] = field(default_factory=OrderedDict)


_CACHE_LOCK = threading.Lock()
_SESSION_STATES: weakref.WeakKeyDictionary[Any, _SessionState] = weakref.WeakKeyDictionary()
# Bounded fallback for custom test/mock session objects that do not support weak references
# (e.g., classes with `__slots__` omitting `__weakref__`).
_FALLBACK_STATES: OrderedDict[int, tuple[Any, _SessionState]] = OrderedDict()


def _get_session_state(session: Any) -> _SessionState:
    try:
        state = _SESSION_STATES.get(session)
        if state is None:
            state = _SessionState()
            _SESSION_STATES[session] = state
        return state
    except TypeError:
        sid = id(session)
        entry = _FALLBACK_STATES.get(sid)
        if entry is not None and entry[0] is session:
            _FALLBACK_STATES.move_to_end(sid)
            return entry[1]
        state = _SessionState()
        _FALLBACK_STATES[sid] = (session, state)
        while len(_FALLBACK_STATES) > _MAX_FALLBACK_SESSIONS:
            _FALLBACK_STATES.popitem(last=False)
        return state


def _cache_put(state: _SessionState, key: str, value: tuple[int, str]) -> None:
    state.get_cache[key] = value
    state.get_cache.move_to_end(key)
    while len(state.get_cache) > _MAX_SESSION_CACHE_ENTRIES:
        state.get_cache.popitem(last=False)


def _build_cache_key(url: str, params: Sequence[tuple[str, str]] | Mapping[str, Any] | None) -> str:
    if not params:
        return url
    items = list(params.items()) if isinstance(params, Mapping) else list(params)
    pairs = sorted((str(k), str(v)) for k, v in items if v is not None)
    return f"{url}?{urllib.parse.urlencode(pairs)}"


class _CacheGetDescriptor:
    """Drop-in compatibility handle exposing `YfData.cache_get.cache_clear()`."""

    def __call__(self, *args: Any, **kwargs: Any) -> Any:
        session = kwargs.get("session")
        url = str(args[0] if args else kwargs.get("url", ""))
        params = kwargs.get("params")
        if session is None:
            raise TypeError("YfData.cache_get requires a session when called directly")
        return session_get_text(session, url, params=params, use_cache=True)

    def cache_clear(self) -> None:
        with _CACHE_LOCK:
            _SESSION_STATES.clear()
            _FALLBACK_STATES.clear()
        _core.clear_cache()


class YfData:
    """Compatibility facade matching `yfinance.data.YfData` cache controls."""

    cache_get = _CacheGetDescriptor()

    @classmethod
    def clear_cache(cls) -> None:
        cls.cache_get.cache_clear()


def _get_session_crumb(session: Any, *, timeout: float | None = None, force: bool = False) -> str:
    if not force:
        with _CACHE_LOCK:
            cached = _get_session_state(session).crumb
            if cached:
                return cached

    try:
        session.get(FC_URL, timeout=timeout)
    except Exception:
        pass

    resp = session.get(f"{QUERY1_BASE}/v1/test/getcrumb", timeout=timeout)
    status = int(getattr(resp, "status_code", 0) or 0)
    text = str(getattr(resp, "text", "") or "")
    if is_rate_limit_status(status, text):
        raise YFRateLimitError(text or "429 Too Many Requests")
    if status >= 400:
        raise YFDataException(f"HTTP {status} fetching Yahoo crumb: {text[:240]}", status_code=status)
    crumb = text.strip()
    if crumb:
        with _CACHE_LOCK:
            _get_session_state(session).crumb = crumb
    return crumb


def session_get_text(
    session: Any,
    url: str,
    *,
    params: Sequence[tuple[str, str]] | Mapping[str, Any] | None = None,
    needs_crumb: bool = False,
    use_cache: bool = True,
    allow_404: bool = False,
    timeout: float | None = 15.0,
) -> tuple[int, str]:
    """Execute HTTP GET via a caller-supplied Python `requests`-like `session`."""
    req_params: list[tuple[str, str]] = []
    if params:
        raw_items = list(params.items()) if isinstance(params, Mapping) else list(params)
        req_params = [(str(k), str(v)) for k, v in raw_items if v is not None]

    cache_key = _build_cache_key(url, req_params)
    if use_cache:
        with _CACHE_LOCK:
            state = _get_session_state(session)
            hit = state.get_cache.get(cache_key)
            if hit is not None:
                state.get_cache.move_to_end(cache_key)
                return hit

    for attempt in range(2):
        call_params = list(req_params)
        if needs_crumb:
            crumb = _get_session_crumb(session, timeout=timeout, force=(attempt > 0))
            if crumb:
                call_params.append(("crumb", crumb))

        resp = session.get(url, params=call_params, timeout=timeout)
        status = int(getattr(resp, "status_code", 0) or 0)
        text = str(getattr(resp, "text", "") or "")

        if is_rate_limit_status(status, text):
            raise YFRateLimitError(text or f"HTTP {status} Too Many Requests")
        if needs_crumb and attempt == 0 and status in (401, 403):
            with _CACHE_LOCK:
                _get_session_state(session).crumb = None
            continue
        if status == 404 and allow_404:
            return status, text
        if status >= 400:
            raise YFDataException(f"HTTP {status} for {url}: {text[:240]}", status_code=status)

        if use_cache:
            with _CACHE_LOCK:
                _cache_put(_get_session_state(session), cache_key, (status, text))
        return status, text

    raise YFDataException(f"Exhausted crumb retries for GET {url}")


def session_post_json(
    session: Any,
    url: str,
    *,
    params: Sequence[tuple[str, str]] | Mapping[str, Any] | None = None,
    json_body: Any = None,
    needs_crumb: bool = True,
    timeout: float | None = 15.0,
) -> tuple[int, str]:
    """Execute HTTP POST JSON via a caller-supplied Python `requests`-like `session`."""
    req_params: list[tuple[str, str]] = []
    if params:
        raw_items = list(params.items()) if isinstance(params, Mapping) else list(params)
        req_params = [(str(k), str(v)) for k, v in raw_items if v is not None]

    for attempt in range(2):
        call_params = list(req_params)
        if needs_crumb:
            crumb = _get_session_crumb(session, timeout=timeout, force=(attempt > 0))
            if crumb:
                call_params.append(("crumb", crumb))

        resp = session.post(url, params=call_params, json=json_body, timeout=timeout)
        status = int(getattr(resp, "status_code", 0) or 0)
        text = str(getattr(resp, "text", "") or "")

        if is_rate_limit_status(status, text):
            raise YFRateLimitError(text or f"HTTP {status} Too Many Requests")
        if needs_crumb and attempt == 0 and status in (401, 403):
            with _CACHE_LOCK:
                _get_session_state(session).crumb = None
            continue
        if status >= 400:
            raise YFDataException(f"HTTP {status} for {url}: {text[:240]}", status_code=status)

        return status, text

    raise YFDataException(f"Exhausted crumb retries for POST {url}")

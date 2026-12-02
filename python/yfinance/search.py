from __future__ import annotations

import json
from typing import Any

from . import _core
from .data import QUERY2_BASE, session_get_text
from .exceptions import translate_core_error


class Search:
    """Drop-in `yfinance.Search` querying Yahoo `/v1/finance/search`."""

    def __init__(
        self,
        query: str,
        max_results: int = 8,
        news_count: int = 8,
        lists_count: int = 8,
        include_cb: bool = True,
        include_nav_links: bool = False,
        include_research: bool = False,
        include_cultural_assets: bool = False,
        enable_fuzzy_query: bool = False,
        recommended: int = 8,
        session: Any = None,
        proxy: str | None = None,
        timeout: float = 30,
        raise_errors: bool = True,
    ) -> None:
        del include_cb, include_nav_links, include_research, include_cultural_assets, recommended
        self.query = str(query or "")
        self._max_results = int(max_results)
        self._news_count = int(news_count)
        self._lists_count = int(lists_count)
        self._enable_fuzzy_query = bool(enable_fuzzy_query)
        self._session = session
        self._proxy = proxy
        self._timeout = float(timeout)

        self.quotes: list[dict[str, Any]] = []
        self.news: list[dict[str, Any]] = []
        self.lists: list[dict[str, Any]] = []
        self.research: list[dict[str, Any]] = []
        self.nav: list[dict[str, Any]] = []
        self.response: dict[str, Any] = {}

        try:
            self.search()
        except Exception:
            if raise_errors:
                raise

    def search(self) -> "Search":
        if self._session is None:
            try:
                raw_str = _core.fetch_search_json_py(
                    self.query,
                    self._max_results,
                    self._news_count,
                    self._lists_count,
                    self._enable_fuzzy_query,
                    int(self._timeout),
                    self._proxy,
                )
            except Exception as exc:
                raise translate_core_error(exc) from None
            parsed = json.loads(raw_str)
        else:
            url = f"{QUERY2_BASE}/v1/finance/search"
            params = [
                ("q", self.query.strip()),
                ("quotesCount", str(self._max_results)),
                ("newsCount", str(self._news_count)),
                ("listsCount", str(self._lists_count)),
                ("enableFuzzyQuery", "true" if self._enable_fuzzy_query else "false"),
            ]
            status, text = session_get_text(
                self._session,
                url,
                params=params,
                needs_crumb=False,
                use_cache=True,
                allow_404=True,
                timeout=self._timeout,
            )
            if status == 404 or not text.strip():
                parsed = {}
            else:
                parsed = json.loads(_core.parse_search_json_py(text))

        self.quotes = list(parsed.get("quotes") or [])
        self.news = list(parsed.get("news") or [])
        self.lists = list(parsed.get("lists") or [])
        self.research = list(parsed.get("research") or [])
        self.nav = list(parsed.get("nav") or [])
        self.response = dict(parsed.get("raw") or {})
        return self

    @property
    def all(self) -> dict[str, Any]:
        return {
            "quotes": self.quotes,
            "news": self.news,
            "lists": self.lists,
            "research": self.research,
            "nav": self.nav,
        }

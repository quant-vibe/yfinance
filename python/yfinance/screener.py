from __future__ import annotations

import json
from typing import Any

from . import _core
from .data import QUERY1_BASE, session_get_text, session_post_json
from .exceptions import translate_core_error
from .query import Query


def screen(
    query: str | Query,
    offset: int | None = None,
    size: int | None = None,
    count: int | None = None,
    sortField: str | None = None,  # noqa: N803
    sortAsc: bool | None = None,  # noqa: N803
    userId: str | None = None,  # noqa: N803
    userIdType: str | None = None,  # noqa: N803
    session: Any = None,
    proxy: str | None = None,
) -> dict[str, Any]:
    """Run a Yahoo Finance screener query (`EquityQuery`/`FundQuery` or predefined screener name)."""
    eff_offset = int(offset) if offset is not None else 0
    eff_size = int(size) if size is not None else (int(count) if count is not None else 25)

    # 1. Predefined screener string (GET /v1/finance/screener/predefined/saved)
    if isinstance(query, str):
        scr_id = query.strip()
        if not scr_id:
            raise ValueError("Predefined screener query name must be non-empty")

        if session is None:
            try:
                raw_str = _core.fetch_screen_predefined_json_py(
                    scr_id,
                    eff_size,
                    eff_offset,
                    sortField,
                    sortAsc,
                    15,
                    proxy,
                )
            except Exception as exc:
                raise translate_core_error(exc) from None
            return json.loads(raw_str)

        url = f"{QUERY1_BASE}/v1/finance/screener/predefined/saved"
        params: list[tuple[str, str]] = [
            ("corsDomain", "finance.yahoo.com"),
            ("formatted", "false"),
            ("lang", "en-US"),
            ("region", "US"),
            ("scrIds", scr_id),
            ("count", str(eff_size)),
            ("start", str(eff_offset)),
        ]
        if sortField:
            params.append(("sortField", str(sortField)))
        if sortAsc is not None:
            params.append(("sortType", "ASC" if sortAsc else "DESC"))
        _, text = session_get_text(
            session,
            url,
            params=params,
            needs_crumb=True,
            use_cache=False,
        )
        try:
            return json.loads(_core.parse_screener_response_json_py(text))
        except Exception as exc:
            raise translate_core_error(exc) from None

    # 2. Custom EquityQuery / FundQuery (POST /v1/finance/screener)
    if isinstance(query, Query):
        wire_dict = query.to_dict()
        quote_type = getattr(query, "quote_type", "EQUITY")
    elif isinstance(query, dict):
        wire_dict = query
        quote_type = "EQUITY"
    else:
        raise TypeError(f"query must be a Query or str, got {type(query).__name__}")

    eff_sort_field = str(sortField or "ticker")
    eff_sort_asc = bool(sortAsc) if sortAsc is not None else False
    eff_user_id = str(userId or "")
    eff_user_id_type = str(userIdType or "guid")

    if session is None:
        try:
            raw_str = _core.fetch_screen_query_json_py(
                json.dumps(wire_dict),
                eff_offset,
                eff_size,
                eff_sort_field,
                eff_sort_asc,
                quote_type,
                eff_user_id,
                eff_user_id_type,
                15,
                proxy,
            )
        except Exception as exc:
            raise translate_core_error(exc) from None
        return json.loads(raw_str)

    body_str = _core.build_screener_post_body_py(
        json.dumps(wire_dict),
        eff_offset,
        eff_size,
        eff_sort_field,
        eff_sort_asc,
        quote_type,
        eff_user_id,
        eff_user_id_type,
    )
    body = json.loads(body_str)
    url = f"{QUERY1_BASE}/v1/finance/screener"
    params = [
        ("corsDomain", "finance.yahoo.com"),
        ("formatted", "false"),
        ("lang", "en-US"),
        ("region", "US"),
    ]
    _, text = session_post_json(
        session,
        url,
        params=params,
        json_body=body,
        needs_crumb=True,
    )
    try:
        return json.loads(_core.parse_screener_response_json_py(text))
    except Exception as exc:
        raise translate_core_error(exc) from None

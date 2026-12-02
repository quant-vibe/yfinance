from __future__ import annotations

import json
from typing import Any, Sequence

from . import _core
from .exceptions import translate_core_error


class Query:
    """Base Yahoo Finance screener query AST backed by Rust validation & wire serialization."""

    quote_type: str = "EQUITY"

    def __init__(self, operator: str, operand: Sequence[Any]) -> None:
        if not isinstance(operand, (list, tuple)):
            raise TypeError("operand must be a list or tuple")
        self.operator = str(operator).strip().upper()
        self.operands = list(operand)

        wire_operands: list[Any] = []
        for item in self.operands:
            if isinstance(item, Query):
                wire_operands.append(item.to_dict())
            else:
                wire_operands.append(item)

        try:
            wire_str = _core.validate_screener_query_py(
                str(operator),
                json.dumps(wire_operands),
            )
        except Exception as exc:
            raise translate_core_error(exc) from None
        self._wire: dict[str, Any] = json.loads(wire_str)

    def to_dict(self) -> dict[str, Any]:
        return dict(self._wire)

    def __repr__(self) -> str:
        return f"{self.__class__.__name__}({self._wire!r})"


class EquityQuery(Query):
    """Yahoo Finance equity screener query (`quoteType = 'EQUITY'`)."""

    quote_type: str = "EQUITY"


class FundQuery(Query):
    """Yahoo Finance mutual-fund screener query (`quoteType = 'MUTUALFUND'`)."""

    quote_type: str = "MUTUALFUND"

from __future__ import annotations

import json
import urllib.parse
import warnings
from typing import Any

import numpy as np
import pandas as pd
import pytest
import requests
from requests.adapters import BaseAdapter
from requests.models import Response

import yfinance as yf


def _make_replay_session(
    *,
    chart_by_sym: dict[str, dict[str, Any]] | None = None,
    summary_by_sym: dict[str, dict[str, Any]] | None = None,
    options_by_sym: dict[str, dict[str, Any]] | None = None,
    financials_by_sym: dict[str, dict[str, Any]] | None = None,
    screener_post: dict[str, Any] | None = None,
    screener_predefined: dict[str, Any] | None = None,
    search_payload: dict[str, Any] | None = None,
    status_by_path: dict[str, tuple[int, str]] | None = None,
    request_log: list[dict[str, Any]] | None = None,
) -> requests.Session:
    chart_map = dict(chart_by_sym or {})
    summary_map = dict(summary_by_sym or {})
    options_map = dict(options_by_sym or {})
    fin_map = dict(financials_by_sym or {})
    status_map = dict(status_by_path or {})

    class _Adapter(BaseAdapter):
        def send(self, request, **kwargs):  # type: ignore[override]
            parsed = urllib.parse.urlparse(request.url)
            query = urllib.parse.parse_qs(parsed.query)
            body_json = None
            if request.body:
                raw = request.body.decode("utf-8") if isinstance(request.body, (bytes, bytearray)) else str(request.body)
                try:
                    body_json = json.loads(raw)
                except Exception:
                    body_json = None
            if request_log is not None:
                request_log.append(
                    {
                        "method": request.method,
                        "path": parsed.path,
                        "query": {k: v[0] if len(v) == 1 else v for k, v in query.items()},
                        "body": body_json,
                    }
                )

            resp = Response()
            resp.url = request.url
            resp.request = request
            resp.headers["Content-Type"] = "application/json"

            if "/v1/test/getcrumb" in parsed.path:
                resp.status_code = 200
                resp.headers["Content-Type"] = "text/plain"
                resp._content = b"replay-crumb-xyz"
                return resp

            for needle, (code, msg) in status_map.items():
                if needle in parsed.path:
                    resp.status_code = code
                    resp._content = json.dumps({"error": msg}).encode("utf-8")
                    return resp

            if "/v8/finance/chart/" in parsed.path:
                sym = urllib.parse.unquote(parsed.path.rsplit("/", 1)[-1]).upper()
                if sym in chart_map:
                    resp.status_code = 200
                    resp._content = json.dumps(chart_map[sym]).encode("utf-8")
                else:
                    resp.status_code = 404
                    resp._content = json.dumps({"chart": {"result": None, "error": {"code": "Not Found"}}}).encode("utf-8")
                return resp

            if "/v10/finance/quoteSummary/" in parsed.path:
                sym = urllib.parse.unquote(parsed.path.rsplit("/", 1)[-1]).upper()
                if sym in summary_map:
                    resp.status_code = 200
                    resp._content = json.dumps(summary_map[sym]).encode("utf-8")
                else:
                    resp.status_code = 404
                    resp._content = b"{}"
                return resp

            if "/v7/finance/options/" in parsed.path:
                sym = urllib.parse.unquote(parsed.path.rsplit("/", 1)[-1]).upper()
                if sym in options_map:
                    resp.status_code = 200
                    resp._content = json.dumps(options_map[sym]).encode("utf-8")
                else:
                    resp.status_code = 404
                    resp._content = b"{}"
                return resp

            if "/ws/fundamentals-timeseries/" in parsed.path:
                sym = urllib.parse.unquote(parsed.path.rsplit("/", 1)[-1]).upper()
                if sym in fin_map:
                    resp.status_code = 200
                    resp._content = json.dumps(fin_map[sym]).encode("utf-8")
                else:
                    resp.status_code = 404
                    resp._content = b"{}"
                return resp

            if parsed.path.endswith("/v1/finance/screener"):
                resp.status_code = 200
                resp._content = json.dumps(screener_post or {"finance": {"result": [{"quotes": []}], "error": None}}).encode("utf-8")
                return resp

            if parsed.path.endswith("/v1/finance/screener/predefined/saved"):
                resp.status_code = 200
                resp._content = json.dumps(screener_predefined or {"finance": {"result": [{"quotes": []}], "error": None}}).encode("utf-8")
                return resp

            if parsed.path.endswith("/v1/finance/search"):
                resp.status_code = 200
                resp._content = json.dumps(search_payload or {"quotes": [], "news": []}).encode("utf-8")
                return resp

            resp.status_code = 404
            resp._content = b"{}"
            return resp

        def close(self) -> None:
            return None

    sess = requests.Session()
    adapter = _Adapter()
    sess.mount("https://", adapter)
    sess.mount("http://", adapter)
    return sess


def _sample_chart(symbol: str = "AAPL") -> dict[str, Any]:
    return {
        "chart": {
            "result": [
                {
                    "meta": {
                        "currency": "USD",
                        "symbol": symbol,
                        "exchangeName": "NMS",
                        "instrumentType": "EQUITY",
                        "firstTradeDate": 345479400,
                        "regularMarketTime": 1730903400,
                        "exchangeTimezoneName": "America/New_York",
                        "regularMarketPrice": 204.0,
                        "previousClose": 200.0,
                        "chartPreviousClose": 200.0,
                        "regularMarketVolume": 45_000_000,
                        "regularMarketDayHigh": 205.5,
                        "regularMarketDayLow": 199.5,
                        "priceHint": 2,
                    },
                    "timestamp": [1730730600, 1730817000, 1730903400],
                    "events": {
                        "dividends": {"1730817000": {"amount": 0.25, "date": 1730817000}},
                        "splits": {
                            "1730903400": {
                                "date": 1730903400,
                                "numerator": 2,
                                "denominator": 1,
                                "splitRatio": "2:1",
                            }
                        },
                    },
                    "indicators": {
                        "quote": [
                            {
                                "open": [196.0, 198.0, 201.0],
                                "high": [199.0, 201.0, 205.5],
                                "low": [195.0, 197.0, 199.5],
                                "close": [198.0, 200.0, 204.0],
                                "volume": [40_000_000, 42_000_000, 45_000_000],
                            }
                        ],
                        "adjclose": [{"adjclose": [99.0, 100.0, 204.0]}],
                    },
                }
            ],
            "error": None,
        }
    }


def test_backend_metadata_and_zero_pandas4_warnings() -> None:
    assert yf.__backend__ == "quantvibe-yfinance-rs"
    assert yf.__version__ == "1.0.0"

    yf.data.YfData.cache_get.cache_clear()
    sess = _make_replay_session(chart_by_sym={"AAPL": _sample_chart("AAPL")})

    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        tk = yf.Ticker("AAPL", session=sess)
        df = tk.history(period="1mo", interval="1d", auto_adjust=True, actions=True)
        meta = tk.get_history_metadata()
        fi = tk.fast_info
        _ = fi["last_price"]

    bad_warnings = [
        w
        for w in caught
        if "Pandas4Warning" in w.category.__name__ or issubclass(w.category, FutureWarning)
    ]
    assert bad_warnings == [], f"Unexpected pandas deprecation warnings: {bad_warnings}"
    assert len(df) == 3
    assert list(df.columns) == ["Open", "High", "Low", "Close", "Volume", "Dividends", "Stock Splits"]
    assert df.index.name == "Date"
    assert float(df["Close"].iloc[0]) == pytest.approx(99.0)
    assert float(df["Dividends"].iloc[1]) == pytest.approx(0.25)
    assert float(df["Stock Splits"].iloc[2]) == pytest.approx(2.0)
    assert meta["currency"] == "USD"
    assert fi["last_price"] == pytest.approx(204.0)
    assert fi.previous_close == pytest.approx(200.0)
    assert fi.get("regularMarketTime") is None
    with pytest.raises(KeyError):
        _ = fi["regularMarketTime"]


def test_history_unadjusted_keepna_and_intraday_timestamps() -> None:
    yf.data.YfData.cache_get.cache_clear()
    payload = _sample_chart("SPY")
    payload["chart"]["result"][0]["indicators"]["quote"][0]["close"][1] = None
    payload["chart"]["result"][0]["indicators"]["quote"][0]["open"][1] = None
    payload["chart"]["result"][0]["indicators"]["quote"][0]["high"][1] = None
    payload["chart"]["result"][0]["indicators"]["quote"][0]["low"][1] = None
    payload["chart"]["result"][0]["indicators"]["quote"][0]["volume"][1] = None
    payload["chart"]["result"][0]["indicators"]["adjclose"][0]["adjclose"][1] = None
    payload["chart"]["result"][0]["events"] = {}

    sess = _make_replay_session(chart_by_sym={"SPY": payload})
    tk = yf.Ticker("SPY", session=sess)

    df_keep = tk.history(period="5d", interval="1d", auto_adjust=False, actions=False, keepna=True)
    assert "Adj Close" in df_keep.columns
    assert len(df_keep) == 3
    assert np.isnan(df_keep["Close"].iloc[1])

    df_drop = tk.history(period="5d", interval="1d", auto_adjust=False, actions=False, keepna=False)
    assert len(df_drop) == 2

    df_1m = tk.history(period="5d", interval="1m", prepost=True, actions=False)
    assert df_1m.index.name == "Datetime"
    assert df_1m.index[0].hour != 0 or df_1m.index[0].minute != 0


def test_download_single_and_multi_ticker_layouts() -> None:
    yf.data.YfData.cache_get.cache_clear()
    sess = _make_replay_session(
        chart_by_sym={
            "AAPL": _sample_chart("AAPL"),
            "MSFT": _sample_chart("MSFT"),
        }
    )

    df_single_mi = yf.download("AAPL", period="5d", session=sess, progress=False)
    assert isinstance(df_single_mi.columns, pd.MultiIndex)
    assert ("Close", "AAPL") in df_single_mi.columns

    df_single_flat = yf.download("AAPL", period="5d", session=sess, multi_level_index=False)
    assert not isinstance(df_single_flat.columns, pd.MultiIndex)
    assert "Close" in df_single_flat.columns

    df_multi = yf.download(["AAPL", "MSFT"], period="5d", session=sess, group_by="ticker")
    assert isinstance(df_multi.columns, pd.MultiIndex)
    assert ("AAPL", "Close") in df_multi.columns
    assert ("MSFT", "Close") in df_multi.columns


def test_equity_query_and_screen_post_and_predefined() -> None:
    yf.data.YfData.cache_get.cache_clear()
    q = yf.EquityQuery(
        "and",
        [
            yf.EquityQuery("is-in", ["exchange", "NMS", "NYQ"]),
            yf.EquityQuery("gte", ["intradaymarketcap", 2_000_000_000.0]),
            yf.EquityQuery("btwn", ["percentchange", -3.5, 7.5]),
        ],
    )
    wire = q.to_dict()
    assert wire["operator"] == "AND"
    assert wire["operands"][0]["operator"] == "OR"
    assert wire["operands"][0]["operands"][0] == {"operator": "EQ", "operands": ["exchange", "NMS"]}

    req_log: list[dict[str, Any]] = []
    sess = _make_replay_session(
        screener_post={"finance": {"result": [{"quotes": [{"symbol": "NVDA", "regularMarketPrice": 140.0}]}], "error": None}},
        screener_predefined={"finance": {"result": [{"quotes": [{"symbol": "AAPL", "regularMarketPrice": 210.0}]}], "error": None}},
        request_log=req_log,
    )

    res = yf.screen(q, offset=250, size=250, sortField="intradaymarketcap", sortAsc=False, session=sess)
    assert res["quotes"][0]["symbol"] == "NVDA"
    post_reqs = [r for r in req_log if r["path"].endswith("/v1/finance/screener")]
    assert len(post_reqs) == 1
    assert post_reqs[0]["body"]["offset"] == 250
    assert post_reqs[0]["body"]["sortType"] == "DESC"

    res_pre = yf.screen("day_gainers", count=25, session=sess)
    assert res_pre["quotes"][0]["symbol"] == "AAPL"


def test_options_financials_info_search_news_and_holders() -> None:
    yf.data.YfData.cache_get.cache_clear()
    summary = {
        "quoteSummary": {
            "result": [
                {
                    "assetProfile": {"sector": "Technology", "industry": "Semiconductors"},
                    "price": {
                        "shortName": "NVIDIA Corp",
                        "regularMarketPrice": {"raw": 140.0},
                        "marketCap": {"raw": 3_400_000_000_000},
                    },
                    "financialData": {
                        "totalRevenue": {"raw": 130_000_000_000},
                        "grossMargins": {"raw": 0.75},
                    },
                    "upgradeDowngradeHistory": {
                        "history": [
                            {
                                "epochGradeDate": 1760000000,
                                "firm": "Goldman Sachs",
                                "toGrade": "Buy",
                                "fromGrade": "Buy",
                                "action": "main",
                                "currentPriceTarget": 165.0,
                                "priorPriceTarget": 150.0,
                            }
                        ]
                    },
                    "insiderTransactions": {
                        "transactions": [
                            {
                                "filerName": "Jensen Huang",
                                "filerRelation": "CEO",
                                "transactionText": "Sale at price 140",
                                "shares": {"raw": 100_000},
                                "value": {"raw": 14_000_000},
                                "startDate": {"raw": 1760000000},
                            }
                        ]
                    },
                    "institutionOwnership": {
                        "ownershipList": [
                            {
                                "organization": "Vanguard Group",
                                "pctHeld": {"raw": 0.085},
                                "position": {"raw": 2_000_000_000},
                                "value": {"raw": 280_000_000_000},
                                "reportDate": {"raw": 1759190400},
                            }
                        ]
                    },
                    "calendarEvents": {
                        "earnings": {
                            "earningsDate": [{"raw": 1770000000}],
                            "earningsAverage": {"raw": 0.89},
                        }
                    },
                    "earningsHistory": {
                        "history": [
                            {
                                "quarter": {"raw": 1759190400},
                                "epsEstimate": {"raw": 0.75},
                                "epsActual": {"raw": 0.81},
                                "surprisePercent": {"raw": 0.08},
                            }
                        ]
                    },
                }
            ]
        }
    }
    options = {
        "optionChain": {
            "result": [
                {
                    "expirationDates": [1797552000],
                    "quote": {"symbol": "NVDA", "regularMarketPrice": 140.0},
                    "options": [
                        {
                            "calls": [
                                {
                                    "contractSymbol": "NVDA261218C00140000",
                                    "strike": 140.0,
                                    "bid": 12.0,
                                    "ask": 12.4,
                                    "lastPrice": 12.2,
                                    "impliedVolatility": 0.45,
                                    "inTheMoney": True,
                                }
                            ],
                            "puts": [
                                {
                                    "contractSymbol": "NVDA261218P00140000",
                                    "strike": 140.0,
                                    "bid": 10.1,
                                    "ask": 10.5,
                                    "lastPrice": 10.3,
                                    "impliedVolatility": 0.46,
                                    "inTheMoney": False,
                                }
                            ],
                        }
                    ],
                }
            ],
            "error": None,
        }
    }
    financials = {
        "timeseries": {
            "result": [
                {
                    "meta": {"type": ["annualTotalRevenue"]},
                    "annualTotalRevenue": [
                        {"asOfDate": "2025-01-31", "reportedValue": {"raw": 130_500_000_000.0}}
                    ],
                },
                {
                    "meta": {"type": ["annualNetIncome"]},
                    "annualNetIncome": [
                        {"asOfDate": "2025-01-31", "reportedValue": {"raw": 72_800_000_000.0}}
                    ],
                },
            ]
        }
    }
    search = {
        "quotes": [{"symbol": "NVDA", "shortname": "NVIDIA Corp", "quoteType": "EQUITY"}],
        "news": [
            {
                "uuid": "news-1",
                "title": "NVIDIA unveils new GPU architecture",
                "publisher": "Reuters",
                "link": "https://example.com/nvda",
                "providerPublishTime": 1760000000,
            }
        ],
    }

    sess = _make_replay_session(
        chart_by_sym={"NVDA": _sample_chart("NVDA")},
        summary_by_sym={"NVDA": summary},
        options_by_sym={"NVDA": options},
        financials_by_sym={"NVDA": financials},
        search_payload=search,
    )
    tk = yf.Ticker("NVDA", session=sess)

    assert tk.info["sector"] == "Technology"
    assert tk.info["grossMargins"] == pytest.approx(0.75)
    assert tk.options == ("2026-12-18",)
    chain = tk.option_chain("2026-12-18")
    assert float(chain.calls["strike"].iloc[0]) == pytest.approx(140.0)
    assert float(chain.puts["bid"].iloc[0]) == pytest.approx(10.1)

    fin = tk.financials
    assert "Total Revenue" in fin.index
    assert float(fin.loc["Total Revenue"].iloc[0]) == pytest.approx(130_500_000_000.0)

    news = tk.news
    assert len(news) == 1
    assert news[0]["content"]["title"] == "NVIDIA unveils new GPU architecture"

    srch = yf.Search("NVIDIA", max_results=5, session=sess)
    assert srch.quotes[0]["symbol"] == "NVDA"

    assert len(tk.upgrades_downgrades) == 1
    assert tk.upgrades_downgrades["Firm"].iloc[0] == "Goldman Sachs"
    assert len(tk.insider_transactions) == 1
    assert tk.insider_transactions["Insider"].iloc[0] == "Jensen Huang"
    assert len(tk.institutional_holders) == 1
    assert tk.institutional_holders["Holder"].iloc[0] == "Vanguard Group"
    assert len(tk.earnings_dates) == 2


def test_rate_limit_429_and_server_500_fail_closed() -> None:
    yf.data.YfData.cache_get.cache_clear()
    sess_429 = _make_replay_session(
        status_by_path={
            "/v8/finance/chart/": (429, "429 Too Many Requests"),
            "/v1/finance/screener": (429, "429 Too Many Requests"),
        }
    )
    with pytest.raises(yf.YFRateLimitError) as e_chart:
        yf.Ticker("AAPL", session=sess_429).history(period="5d")
    assert e_chart.value.status_code == 429

    with pytest.raises(yf.YFRateLimitError) as e_fi:
        _ = yf.Ticker("AAPL", session=sess_429).fast_info["last_price"]
    assert e_fi.value.status_code == 429

    with pytest.raises(yf.YFRateLimitError) as e_scr:
        yf.screen("day_gainers", session=sess_429)
    assert e_scr.value.status_code == 429

    sess_500 = _make_replay_session(status_by_path={"/v1/finance/screener": (500, "Upstream HTTP failure")})
    with pytest.raises(yf.YFDataException) as e_500:
        yf.screen("day_gainers", session=sess_500)
    assert e_500.value.status_code == 500


def test_exchange_tz_date_bounds_second_precision_and_repair_cache_bypass() -> None:
    yf.data.YfData.cache_get.cache_clear()
    req_log: list[dict[str, Any]] = []
    sess = _make_replay_session(chart_by_sym={"SPY": _sample_chart("SPY")}, request_log=req_log)

    df = yf.download("SPY", start="2025-03-03", end="2025-04-12", session=sess, progress=False)
    chart_reqs = [r for r in req_log if "/v8/finance/chart/SPY" in r["path"]]
    assert len(chart_reqs) == 1
    assert int(chart_reqs[0]["query"]["period1"]) == int(
        pd.Timestamp("2025-03-03", tz="America/New_York").timestamp()
    )
    assert df.index.dtype == np.dtype("datetime64[s]")

    # Calling history(..., repair=True) with identical start/end must bypass the GET cache
    _ = yf.Ticker("SPY", session=sess).history(start="2025-03-03", end="2025-04-12", repair=True)
    chart_reqs_after = [r for r in req_log if "/v8/finance/chart/SPY" in r["path"]]
    assert len(chart_reqs_after) == 2


def test_fast_info_lazy_shares_and_market_cap_with_gbp_subunit() -> None:
    yf.data.YfData.cache_get.cache_clear()
    req_log: list[dict[str, Any]] = []
    barc_chart = _sample_chart("BARC.L")
    barc_chart["chart"]["result"][0]["meta"]["currency"] = "GBp"
    barc_chart["chart"]["result"][0]["meta"]["regularMarketPrice"] = 417.0
    barc_summary = {
        "quoteSummary": {
            "result": [
                {
                    "defaultKeyStatistics": {"sharesOutstanding": {"raw": 13_246_372_687}},
                    "price": {"marketCap": {"raw": 55_237_373_952.0}},
                }
            ]
        }
    }
    sess = _make_replay_session(
        chart_by_sym={"BARC.L": barc_chart},
        summary_by_sym={"BARC.L": barc_summary},
        request_log=req_log,
    )
    tk = yf.Ticker("BARC.L", session=sess)
    fi = tk.fast_info

    # Accessing last_price alone must NOT trigger a quoteSummary request.
    assert fi["last_price"] == pytest.approx(417.0)
    assert [r for r in req_log if "/v10/finance/quoteSummary/" in r["path"]] == []

    # Accessing market_cap / shares lazily hydrates from quoteSummary in major currency.
    assert fi["shares"] == 13_246_372_687
    assert fi["market_cap"] == pytest.approx(55_237_373_952.0)
    assert len([r for r in req_log if "/v10/finance/quoteSummary/" in r["path"]]) == 1


def test_dst_bounds_per_symbol_tz_invalid_interval_calendar_and_pretty_false() -> None:
    import datetime as dt
    import gc

    yf.data.YfData.cache_get.cache_clear()
    req_log: list[dict[str, Any]] = []
    summary = {
        "quoteSummary": {
            "result": [
                {
                    "calendarEvents": {
                        "dividendDate": {"raw": 1794787200},
                        "exDividendDate": {"raw": 1794441600},
                        "earnings": {"earningsDate": [{"raw": 1801170000}]},
                    }
                }
            ]
        }
    }
    financials = {
        "timeseries": {
            "result": [
                {
                    "meta": {"type": ["annualTotalRevenue"]},
                    "annualTotalRevenue": [
                        {"asOfDate": "2025-09-30", "reportedValue": {"raw": 415_000_000_000.0}}
                    ],
                }
            ]
        }
    }
    sess = _make_replay_session(
        chart_by_sym={"AAPL": _sample_chart("AAPL"), "0700.HK": _sample_chart("0700.HK")},
        summary_by_sym={"AAPL": summary},
        financials_by_sym={"AAPL": financials},
        request_log=req_log,
    )

    # 1. DST spring-forward (nonexistent) & fall-back (ambiguous) timestamps must not crash.
    tk = yf.Ticker("AAPL", session=sess)
    df_dst1 = tk.history(start="2024-03-10 02:30:00", end="2024-03-15", raise_errors=True)
    df_dst2 = tk.history(start="2024-11-03 01:30:00", end="2024-11-10", raise_errors=True)
    assert len(df_dst1) == 3
    assert len(df_dst2) == 3

    # 2. Calendar dates must be Python datetime.date objects (matching upstream yfinance).
    cal = tk.calendar
    assert isinstance(cal["Dividend Date"], dt.date)
    assert isinstance(cal["Ex-Dividend Date"], dt.date)
    assert isinstance(cal["Earnings Date"][0], dt.date)

    # 3. pretty=False must return raw camelCase metric names.
    fin_raw = tk.get_income_stmt(freq="yearly", pretty=False)
    assert "TotalRevenue" in fin_raw.index

    # 4. Invalid interval in download() must fail fast with YFInvalidPeriodError.
    with pytest.raises(yf.YFInvalidPeriodError):
        yf.download("AAPL", period="5d", interval="bogus", session=sess, progress=False)
    with pytest.raises(yf.YFInvalidPeriodError):
        yf.download("AAPL", period="5d", interval="bogus", progress=False)

    # 5. Multi-timezone download() must localize start/end per symbol's exchange timezone.
    req_log.clear()
    _ = yf.download(["0700.HK", "AAPL"], start="2026-11-26", end="2026-12-02", session=sess, progress=False)
    hk_req = next(r for r in req_log if "/v8/finance/chart/0700.HK" in r["path"])
    us_req = next(r for r in req_log if "/v8/finance/chart/AAPL" in r["path"])
    assert int(hk_req["query"]["period1"]) == int(pd.Timestamp("2026-11-26", tz="Asia/Hong_Kong").timestamp())
    assert int(us_req["query"]["period1"]) == int(pd.Timestamp("2026-11-26", tz="America/New_York").timestamp())

    # 6. WeakKeyDictionary session cache must release GC'd sessions without leaking.
    from yfinance import data as yf_data

    ephemeral = _make_replay_session(chart_by_sym={"AAPL": _sample_chart("AAPL")})
    yf_data.session_get_text(ephemeral, "https://query2.finance.yahoo.com/v8/finance/chart/AAPL", use_cache=True)
    assert ephemeral in yf_data._SESSION_STATES
    del ephemeral
    gc.collect()
    assert len(yf_data._SESSION_STATES) == 1  # only `sess` remains

    # 7. Unreachable proxy must fail closed rather than silently bypassing the proxy.
    with pytest.raises(yf.YFDataException):
        yf.Ticker("AAPL", proxy="http://127.0.0.1:1").history(period="5d", timeout=2, raise_errors=True)



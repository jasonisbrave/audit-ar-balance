from __future__ import annotations

import difflib
import json
import re
from datetime import date, datetime
from pathlib import Path
from typing import Any

import pandas as pd

from . import __version__
from .io import read_ledger, write_result

TOOL_ID = "ar-balance-composition"
TOOL_NAME = "往来科目余额构成"

PARAMS: list[dict[str, Any]] = [
    {
        "name": "account",
        "label": "科目编码/名称",
        "desc": "如 1122；按前缀匹配",
        "type": "string",
        "required": False,
    },
    {
        "name": "counterparty",
        "label": "往来单位",
        "desc": "单位名称；可传列表",
        "type": "string",
        "required": False,
    },
    {
        "name": "period_start",
        "label": "期间开始",
        "desc": "YYYY-MM-DD；缺省取账表最早日期",
        "type": "date",
        "required": False,
    },
    {
        "name": "period_end",
        "label": "期间结束",
        "desc": "YYYY-MM-DD；缺省取账表最晚日期",
        "type": "date",
        "required": False,
    },
    {
        "name": "as_of",
        "label": "账龄基准日",
        "desc": "缺省为期间结束",
        "type": "date",
        "required": False,
    },
    {
        "name": "opening_mode",
        "label": "期初口径",
        "desc": "auto/provided/none",
        "type": "enum",
        "options": ["auto", "provided", "none"],
        "required": False,
    },
    {
        "name": "opening_balance",
        "label": "期初余额",
        "desc": "opening_mode=provided 时使用",
        "type": "number",
        "required": False,
    },
    {
        "name": "method",
        "label": "核销口径",
        "desc": "fifo/explicit（指定核销优先）",
        "type": "enum",
        "options": ["fifo", "explicit"],
        "required": False,
    },
    {
        "name": "aging_buckets",
        "label": "账龄区间（天）",
        "desc": "默认 [365,730,1095]",
        "type": "array",
        "required": False,
    },
    {
        "name": "tolerance",
        "label": "容差",
        "desc": "默认 0.01",
        "type": "number",
        "required": False,
    },
    {
        "name": "sheet",
        "label": "工作表",
        "desc": "Excel sheet 名；缺省第一个",
        "type": "string",
        "required": False,
    },
    {
        "name": "columns",
        "label": "列映射",
        "desc": "可选：{标准字段: 实际列名}",
        "type": "object",
        "required": False,
    },
]


def _parse_date(value: Any) -> date | None:
    if value in (None, ""):
        return None
    parsed = pd.to_datetime(value, errors="coerce")
    if pd.isna(parsed):
        return None
    return parsed.date()


def _normalize_name(value: Any) -> str:
    text = str(value or "").strip().lower()
    text = re.sub(r"\s+", "", text)
    text = re.sub(r"[（）()【】\[\]·.,，、:：]", "", text)
    for suffix in ("股份有限公司", "有限责任公司", "有限公司", "公司", "集团"):
        if text.endswith(suffix):
            text = text[: -len(suffix)]
            break
    return text


def _name_matches(value: Any, wanted: Any) -> bool:
    if not wanted:
        return True
    candidates = wanted if isinstance(wanted, (list, tuple, set)) else [wanted]
    actual = _normalize_name(value)
    if not actual:
        return False
    for candidate in candidates:
        expected = _normalize_name(candidate)
        if not expected:
            continue
        if actual == expected or expected in actual or actual in expected:
            return True
        if difflib.SequenceMatcher(None, actual, expected).ratio() >= 0.85:
            return True
    return False


def _bucket(age: int, bounds: list[int]) -> str:
    bounds = sorted(int(x) for x in (bounds or [365, 730, 1095]) if int(x) > 0)
    if not bounds:
        bounds = [365, 730, 1095]
    previous = 0
    for index, bound in enumerate(bounds):
        if age <= bound:
            return f"{previous}-{bound}天" if index == 0 else f"{previous + 1}-{bound}天"
        previous = bound
    return f"{previous + 1}天以上"


def _consume(
    layers: list[dict[str, Any]],
    amount: float,
    *,
    contract_no: str,
    explicit: bool,
    tolerance: float,
) -> float:
    remaining = amount
    if explicit and contract_no:
        for layer in layers:
            if remaining <= tolerance:
                break
            if layer["contract_no"] == contract_no and layer["remaining"] > tolerance:
                take = min(layer["remaining"], remaining)
                layer["remaining"] = round(layer["remaining"] - take, 2)
                remaining = round(remaining - take, 2)
    for layer in layers:
        if remaining <= tolerance:
            break
        if layer["remaining"] <= tolerance:
            continue
        take = min(layer["remaining"], remaining)
        layer["remaining"] = round(layer["remaining"] - take, 2)
        remaining = round(remaining - take, 2)
    return round(remaining, 2)


def compute(rows: list[dict[str, Any]], params: dict[str, Any]) -> dict[str, Any]:
    tolerance = float(params.get("tolerance", 0.01) or 0.01)
    account = str(params.get("account") or "").strip()
    counterparty = params.get("counterparty")
    currency = str(params.get("currency") or "").strip()
    method = str(params.get("method") or "fifo").strip()
    explicit = method == "explicit"
    opening_mode = str(params.get("opening_mode") or "auto").strip()

    dates = [row["date"] for row in rows if not row.get("opening") and row["date"].year > 1970]
    period_start = _parse_date(params.get("period_start")) or (min(dates) if dates else date.today())
    period_end = _parse_date(params.get("period_end")) or (max(dates) if dates else period_start)
    as_of = _parse_date(params.get("as_of")) or period_end

    included: list[dict[str, Any]] = []
    opening_rows: list[dict[str, Any]] = []
    exceptions: list[dict[str, Any]] = []

    def add_exception(kind: str, message: str, **details: Any) -> None:
        exceptions.append({"kind": kind, "message": message, **details})

    for row in rows:
        if row.get("opening"):
            if account and row.get("account") and not str(row["account"]).startswith(account):
                continue
            if not _name_matches(row.get("counterparty"), counterparty):
                continue
            opening_rows.append(row)
            continue
        if row["date"] < period_start or row["date"] > period_end:
            continue
        if account and row.get("account") and not str(row["account"]).startswith(account):
            continue
        if not _name_matches(row.get("counterparty"), counterparty):
            continue
        if currency and row.get("currency") != currency:
            continue
        included.append(row)

    currencies = {str(row.get("currency") or "CNY") for row in included}
    if not currency and len(currencies) > 1:
        add_exception("multi_currency", "多币种未指定 currency，FIFO 可能跨币种", currencies=sorted(currencies))
    if not included and not opening_rows:
        add_exception(
            "no_rows",
            "没有匹配的明细行；请检查科目/单位/期间/列映射",
            account=account,
            counterparty=counterparty,
            period_start=period_start.isoformat(),
            period_end=period_end.isoformat(),
        )

    opening_amount = 0.0
    if opening_mode != "none":
        if opening_mode == "provided":
            opening_amount = round(float(params.get("opening_balance") or 0), 2)
        else:
            opening_amount = round(
                sum(float(row["debit"]) - float(row["credit"]) for row in opening_rows),
                2,
            )
    if opening_amount < -tolerance:
        add_exception(
            "opening_credit",
            "期初为贷方余额（资产类异常/预收性质），不生成借方层",
            amount=opening_amount,
        )

    layers: list[dict[str, Any]] = []
    opening_date = period_start
    if opening_rows:
        candidate_dates = [row["date"] for row in opening_rows if row["date"].year > 1970]
        if candidate_dates:
            opening_date = min(candidate_dates)
    if opening_amount > tolerance:
        layers.append(
            {
                "date": opening_date,
                "original": opening_amount,
                "remaining": opening_amount,
                "voucher": "期初",
                "summary": "期初/上年结转",
                "contract_no": "",
                "currency": "CNY",
            }
        )

    total_debit = 0.0
    total_credit = 0.0
    for row in sorted(included, key=lambda item: (item["date"], item.get("voucher", ""))):
        debit = round(float(row.get("debit") or 0), 2)
        credit = round(float(row.get("credit") or 0), 2)
        if debit < -tolerance:
            add_exception("red_letter", "借方为负数，按贷方处理", voucher=row.get("voucher"), amount=debit)
            credit += -debit
            debit = 0.0
        if credit < -tolerance:
            add_exception("red_letter", "贷方为负数，按借方处理", voucher=row.get("voucher"), amount=credit)
            debit += -credit
            credit = 0.0
        if debit > tolerance and credit > tolerance:
            add_exception(
                "both_sides",
                "同一行同时有借方与贷方，按先借后贷处理",
                voucher=row.get("voucher"),
                debit=debit,
                credit=credit,
            )
        total_debit += debit
        total_credit += credit
        if debit > tolerance:
            layers.append(
                {
                    "date": row["date"],
                    "original": debit,
                    "remaining": debit,
                    "voucher": row.get("voucher", ""),
                    "summary": row.get("summary", ""),
                    "contract_no": row.get("contract_no", ""),
                    "currency": row.get("currency", "CNY"),
                }
            )
        if credit > tolerance:
            remaining = _consume(
                layers,
                credit,
                contract_no=str(row.get("contract_no") or ""),
                explicit=explicit,
                tolerance=tolerance,
            )
            if remaining > tolerance:
                add_exception(
                    "credit_excess",
                    "贷方大于可核销借方（预收/贷方余额），未强行生成负账龄",
                    date=row["date"].isoformat(),
                    voucher=row.get("voucher", ""),
                    amount=remaining,
                )

    total_debit = round(total_debit, 2)
    total_credit = round(total_credit, 2)
    ending_balance = round(opening_amount + total_debit - total_credit, 2)
    layer_sum = round(sum(layer["remaining"] for layer in layers if layer["remaining"] > tolerance), 2)
    reconciled = abs(layer_sum - ending_balance) <= max(tolerance, 0.05)

    bounds = params.get("aging_buckets") or [365, 730, 1095]
    composition: list[dict[str, Any]] = []
    aging: dict[str, float] = {}
    for layer in layers:
        remaining = round(float(layer["remaining"]), 2)
        if remaining <= tolerance:
            continue
        age = max(0, (as_of - layer["date"]).days)
        bucket = _bucket(age, bounds)
        composition.append(
            {
                "date": layer["date"].isoformat(),
                "voucher": layer["voucher"],
                "summary": layer["summary"],
                "original_amount": round(float(layer["original"]), 2),
                "remaining": remaining,
                "age_days": age,
                "bucket": bucket,
                "contract_no": layer["contract_no"],
                "currency": layer["currency"],
            }
        )
        aging[bucket] = round(aging.get(bucket, 0.0) + remaining, 2)

    if not reconciled and not any(item["kind"] == "credit_excess" for item in exceptions):
        add_exception(
            "reconcile_mismatch",
            "层剩余合计与期末余额不一致",
            layer_sum=layer_sum,
            ending_balance=ending_balance,
        )

    status = "success"
    fatal_kinds = {"invalid_date", "credit_excess", "reconcile_mismatch", "opening_credit", "multi_currency", "no_rows"}
    if any(item["kind"] in fatal_kinds for item in exceptions):
        status = "partial"

    return {
        "status": status,
        "summary": {
            "account": account,
            "counterparty": counterparty if isinstance(counterparty, str) else list(counterparty or []),
            "period_start": period_start.isoformat(),
            "period_end": period_end.isoformat(),
            "as_of": as_of.isoformat(),
            "opening_balance": opening_amount,
            "debit_total": total_debit,
            "credit_total": total_credit,
            "ending_balance": ending_balance,
            "layer_sum": layer_sum,
            "reconciled": reconciled,
            "layer_count": len(composition),
            "exception_count": len(exceptions),
            "method": method,
        },
        "composition": composition,
        "aging": aging,
        "exceptions": exceptions,
    }


def _sheets(payload: dict[str, Any], params: dict[str, Any], inputs: list[dict[str, Any]]) -> dict[str, pd.DataFrame]:
    summary = payload["summary"]
    meta_rows = [
        {"项目": "工具", "值": f"{TOOL_NAME} ({TOOL_ID}) v{__version__}"},
        {"项目": "生成时间", "值": payload.get("generated_at", "")},
        {"项目": "参数", "值": json.dumps(params, ensure_ascii=False)},
        {"项目": "源文件", "值": json.dumps(inputs, ensure_ascii=False)},
        {"项目": "状态", "值": payload.get("status", "")},
    ]
    composition = pd.DataFrame(payload["composition"])
    if composition.empty:
        composition = pd.DataFrame(columns=["date", "voucher", "summary", "original_amount", "remaining", "age_days", "bucket", "contract_no", "currency"])
    aging = pd.DataFrame(
        [{"账龄区间": key, "金额": value} for key, value in payload["aging"].items()]
    )
    reconciliation = pd.DataFrame(
        [
            {"项目": "期初余额", "金额": summary["opening_balance"]},
            {"项目": "本期借方", "金额": summary["debit_total"]},
            {"项目": "本期贷方", "金额": summary["credit_total"]},
            {"项目": "期末余额", "金额": summary["ending_balance"]},
            {"项目": "层剩余合计", "金额": summary["layer_sum"]},
            {"项目": "勾稽", "金额": "一致" if summary["reconciled"] else "不一致"},
        ]
    )
    exceptions = pd.DataFrame(payload["exceptions"])
    if exceptions.empty:
        exceptions = pd.DataFrame(columns=["kind", "message"])
    return {
        "说明": pd.DataFrame(meta_rows),
        "构成明细": composition,
        "账龄汇总": aging,
        "勾稽": reconciliation,
        "异常": exceptions,
    }


def run(job: dict[str, Any]) -> dict[str, Any]:
    params = dict(job.get("params") or {})
    inputs = list(job.get("inputs") or [])
    ledger_input = next((item for item in inputs if item.get("kind") in (None, "", "ledger")), None)
    if not ledger_input:
        raise ValueError("job.inputs 需要一个 ledger 输入")
    path = Path(str(ledger_input["path"]))
    if not path.is_file():
        raise ValueError(f"账表不存在：{path}")
    rows = read_ledger(path, sheet=params.get("sheet"), columns=params.get("columns"))
    result = compute(rows, params)
    payload = {
        "job_id": job.get("job_id", ""),
        "tool": TOOL_ID,
        "tool_version": __version__,
        "generated_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "status": result["status"],
        "inputs": inputs,
        "params": params,
        "summary": result["summary"],
        "composition": result["composition"],
        "aging": result["aging"],
        "exceptions": result["exceptions"],
        "outputs": [],
    }
    out_dir = Path(str(job.get("out_dir") or "."))
    write_result(out_dir, payload, _sheets(payload, params, inputs))
    return {
        "status": payload["status"],
        "summary": payload["summary"],
        "result_path": str(out_dir / "result.json"),
        "outputs": payload["outputs"],
    }


def selfcheck() -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    try:
        import openpyxl  # noqa: F401

        checks.append({"name": "openpyxl", "ok": True})
    except Exception as exc:  # noqa: BLE001
        checks.append({"name": "openpyxl", "ok": False, "error": str(exc)})
    sample = [
        {"date": date(2024, 3, 1), "voucher": "期初", "summary": "期初", "debit": 800000, "credit": 0, "counterparty": "甲公司", "account": "1122", "contract_no": "", "currency": "CNY", "opening": True},
        {"date": date(2024, 6, 15), "voucher": "记-1", "summary": "销售", "debit": 1200000, "credit": 0, "counterparty": "甲公司", "account": "1122", "contract_no": "", "currency": "CNY", "opening": False},
        {"date": date(2025, 1, 10), "voucher": "记-2", "summary": "收回", "debit": 0, "credit": 500000, "counterparty": "甲公司", "account": "1122", "contract_no": "", "currency": "CNY", "opening": False},
    ]
    result = compute(sample, {"account": "1122", "as_of": "2025-12-31"})
    expected = 1500000.0
    ok = abs(result["summary"]["ending_balance"] - expected) <= 0.01 and result["summary"]["reconciled"]
    checks.append({"name": "fifo_sample", "ok": ok, "ending_balance": result["summary"]["ending_balance"]})
    return {"ok": all(item["ok"] for item in checks), "checks": checks}


def describe() -> dict[str, Any]:
    return {
        "id": TOOL_ID,
        "name": TOOL_NAME,
        "version": __version__,
        "input_kinds": ["ledger"],
        "params": PARAMS,
        "outputs": ["result.xlsx", "result.json"],
        "network": "none",
    }

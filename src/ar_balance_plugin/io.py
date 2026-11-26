from __future__ import annotations

import hashlib
import json
from datetime import date, datetime
from pathlib import Path
from typing import Any

import pandas as pd


ALIASES: dict[str, tuple[str, ...]] = {
    "date": ("date", "日期", "交易日期", "记账日期", "发生日期", "entry_date"),
    "voucher": ("voucher", "凭证号", "凭证编号", "voucher_no"),
    "summary": ("summary", "摘要", "说明", "备注"),
    "debit": ("debit", "借方", "借方金额", "借记"),
    "credit": ("credit", "贷方", "贷方金额", "贷记"),
    "amount": ("amount", "金额", "发生额"),
    "direction": ("direction", "方向", "借贷", "收支"),
    "counterparty": ("counterparty", "往来单位", "对方单位", "单位名称", "客户名称", "供应商名称"),
    "account": ("account", "科目", "科目编码", "account_code"),
    "contract_no": ("contract_no", "合同号", "发票号", "合同/发票号", "合同编号"),
    "currency": ("currency", "币种"),
    "opening": ("opening_flag", "期初", "是否期初", "opening"),
}


def _pick_column(df: pd.DataFrame, key: str, columns: dict[str, str] | None) -> str | None:
    if columns and key in columns and columns[key]:
        candidate = str(columns[key])
        if candidate in df.columns:
            return candidate
    for alias in ALIASES.get(key, ()):
        if alias in df.columns:
            return alias
    return None


def _to_number(value: Any) -> float:
    if value is None or (isinstance(value, float) and pd.isna(value)):
        return 0.0
    if isinstance(value, (int, float)):
        return float(value)
    text = str(value).strip()
    if not text or text.lower() in {"nan", "none", "null"}:
        return 0.0
    negative = text.startswith("(") and text.endswith(")")
    text = text.strip("()").replace(",", "").replace("，", "").replace(" ", "")
    text = text.replace("¥", "").replace("￥", "").replace("元", "")
    try:
        number = float(text)
    except ValueError:
        return 0.0
    return -number if negative else number


def _to_date(value: Any) -> date | None:
    if value is None or (isinstance(value, float) and pd.isna(value)):
        return None
    if isinstance(value, datetime):
        return value.date()
    if isinstance(value, date):
        return value
    parsed = pd.to_datetime(value, errors="coerce")
    if pd.isna(parsed):
        return None
    return parsed.date()


def _is_true(value: Any) -> bool:
    if isinstance(value, bool):
        return value
    text = str(value).strip().lower()
    return text in {"1", "true", "yes", "y", "是", "期初", "opening"}


def read_ledger(path: Path, sheet: str | None = None, columns: dict[str, str] | None = None) -> list[dict[str, Any]]:
    suffix = path.suffix.lower()
    if suffix == ".csv":
        df = pd.read_csv(path, dtype=object, keep_default_na=False)
    elif suffix in (".xlsx", ".xls"):
        df = pd.read_excel(path, sheet_name=sheet or 0, dtype=object, keep_default_na=False)
    else:
        raise ValueError(f"不支持的账表格式：{suffix}（当前支持 .xlsx/.xls/.csv）")

    if df.empty:
        return []

    date_col = _pick_column(df, "date", columns)
    if not date_col:
        raise ValueError("找不到日期列（date/日期/交易日期/记账日期）")
    debit_col = _pick_column(df, "debit", columns)
    credit_col = _pick_column(df, "credit", columns)
    amount_col = _pick_column(df, "amount", columns)
    direction_col = _pick_column(df, "direction", columns)
    if not (debit_col and credit_col) and not (amount_col and direction_col):
        raise ValueError("找不到借/贷列，也找不到金额+方向列")

    voucher_col = _pick_column(df, "voucher", columns)
    summary_col = _pick_column(df, "summary", columns)
    counterparty_col = _pick_column(df, "counterparty", columns)
    account_col = _pick_column(df, "account", columns)
    contract_col = _pick_column(df, "contract_no", columns)
    currency_col = _pick_column(df, "currency", columns)
    opening_col = _pick_column(df, "opening", columns)

    rows: list[dict[str, Any]] = []
    for _, raw in df.iterrows():
        day = _to_date(raw.get(date_col))
        opening = _is_true(raw.get(opening_col)) if opening_col else False
        if day is None and not opening:
            continue
        debit = _to_number(raw.get(debit_col)) if debit_col else 0.0
        credit = _to_number(raw.get(credit_col)) if credit_col else 0.0
        if not (debit_col and credit_col):
            amount = _to_number(raw.get(amount_col))
            direction = str(raw.get(direction_col, "")).strip()
            if direction in {"借", "借方", "收入", "收款", "流入"}:
                debit = amount
            else:
                credit = amount
        if day is None:
            day = date(1970, 1, 1)
        rows.append(
            {
                "date": day,
                "voucher": str(raw.get(voucher_col, "") or "").strip() if voucher_col else "",
                "summary": str(raw.get(summary_col, "") or "").strip() if summary_col else "",
                "debit": debit,
                "credit": credit,
                "counterparty": str(raw.get(counterparty_col, "") or "").strip() if counterparty_col else "",
                "account": str(raw.get(account_col, "") or "").strip() if account_col else "",
                "contract_no": str(raw.get(contract_col, "") or "").strip() if contract_col else "",
                "currency": (str(raw.get(currency_col, "") or "").strip() if currency_col else "") or "CNY",
                "opening": opening,
            }
        )
    return rows


def write_result(out_dir: Path, payload: dict[str, Any], sheets: dict[str, pd.DataFrame]) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    xlsx_path = out_dir / "result.xlsx"
    with pd.ExcelWriter(xlsx_path, engine="openpyxl") as writer:
        for name, frame in sheets.items():
            frame.to_excel(writer, sheet_name=name[:31], index=False)
    payload.setdefault("outputs", []).append(
        {
            "kind": "xlsx",
            "path": xlsx_path.name,
            "sha256": sha256_file(xlsx_path),
        }
    )
    (out_dir / "result.json").write_text(
        json.dumps(payload, ensure_ascii=False, indent=2, default=str) + "\n",
        encoding="utf-8",
    )
    return xlsx_path


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()

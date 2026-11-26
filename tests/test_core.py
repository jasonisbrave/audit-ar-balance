from __future__ import annotations

from datetime import date

from ar_balance_plugin.core import compute


def demo_rows():
    def row(day, voucher, debit, credit, opening=False, contract=""):
        return {
            "date": day,
            "voucher": voucher,
            "summary": voucher,
            "debit": debit,
            "credit": credit,
            "counterparty": "杭州晨曦科技有限公司",
            "account": "1122",
            "contract_no": contract,
            "currency": "CNY",
            "opening": opening,
        }

    return [
        row(date(2024, 3, 1), "期初", 800000, 0, opening=True),
        row(date(2024, 6, 15), "记-1201", 1200000, 0),
        row(date(2024, 9, 20), "记-1350", 600000, 0),
        row(date(2025, 1, 10), "记-0012", 0, 500000),
        row(date(2025, 3, 5), "记-0301", 900000, 0),
        row(date(2025, 5, 18), "记-0520", 0, 700000),
        row(date(2025, 8, 9), "记-0811", 0, 300000),
    ]


PARAMS = {
    "account": "1122",
    "counterparty": "杭州晨曦科技有限公司",
    "period_start": "2024-01-01",
    "period_end": "2025-12-31",
    "as_of": "2025-12-31",
    "method": "fifo",
    "opening_mode": "auto",
    "aging_buckets": [365, 730, 1095],
}


def test_demo_fifo_reconciles_and_layers():
    result = compute(demo_rows(), PARAMS)
    summary = result["summary"]
    assert summary["opening_balance"] == 800000
    assert summary["debit_total"] == 2700000
    assert summary["credit_total"] == 1500000
    assert summary["ending_balance"] == 2000000
    assert summary["layer_sum"] == 2000000
    assert summary["reconciled"] is True
    assert [item["remaining"] for item in result["composition"]] == [500000, 600000, 900000]
    assert sum(result["aging"].values()) == 2000000
    assert result["status"] == "success"


def test_credit_excess_is_exception_not_negative_layer():
    rows = [
        {
            "date": date(2025, 1, 1),
            "voucher": "借",
            "summary": "",
            "debit": 100,
            "credit": 0,
            "counterparty": "甲公司",
            "account": "1122",
            "contract_no": "",
            "currency": "CNY",
            "opening": False,
        },
        {
            "date": date(2025, 2, 1),
            "voucher": "贷",
            "summary": "",
            "debit": 0,
            "credit": 150,
            "counterparty": "甲公司",
            "account": "1122",
            "contract_no": "",
            "currency": "CNY",
            "opening": False,
        },
    ]
    result = compute(rows, {"period_start": "2025-01-01", "period_end": "2025-12-31"})
    kinds = {item["kind"] for item in result["exceptions"]}
    assert "credit_excess" in kinds
    assert result["summary"]["reconciled"] is False
    assert result["composition"] == []
    assert result["summary"]["layer_sum"] == 0
    assert result["status"] == "partial"


def test_red_letter_flips_direction():
    rows = [
        {
            "date": date(2025, 1, 1),
            "voucher": "红字",
            "summary": "",
            "debit": -100,
            "credit": 0,
            "counterparty": "甲公司",
            "account": "1122",
            "contract_no": "",
            "currency": "CNY",
            "opening": False,
        }
    ]
    result = compute(rows, {"period_start": "2025-01-01", "period_end": "2025-12-31"})
    assert result["summary"]["credit_total"] == 100
    assert any(item["kind"] == "red_letter" for item in result["exceptions"])


def test_no_rows_is_partial():
    result = compute(
        demo_rows(),
        {
            "account": "9999",
            "period_start": "2024-01-01",
            "period_end": "2025-12-31",
        },
    )
    assert result["status"] == "partial"
    assert any(item["kind"] == "no_rows" for item in result["exceptions"])
    assert result["summary"]["ending_balance"] == 0


def test_explicit_contract_first():
    def row(day, debit, credit, contract):
        return {
            "date": day,
            "voucher": contract or "v",
            "summary": "",
            "debit": debit,
            "credit": credit,
            "counterparty": "甲公司",
            "account": "1122",
            "contract_no": contract,
            "currency": "CNY",
            "opening": False,
        }

    rows = [
        row(date(2025, 1, 1), 100, 0, "A"),
        row(date(2025, 1, 2), 200, 0, "B"),
        row(date(2025, 2, 1), 0, 200, "B"),
    ]
    result = compute(
        rows,
        {
            "period_start": "2025-01-01",
            "period_end": "2025-12-31",
            "method": "explicit",
        },
    )
    assert result["summary"]["reconciled"] is True
    assert len(result["composition"]) == 1
    assert result["composition"][0]["contract_no"] == "A"
    assert result["composition"][0]["remaining"] == 100

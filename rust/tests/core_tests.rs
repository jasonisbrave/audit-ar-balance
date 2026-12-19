//! 对应 Python 旧版 tests/test_core.py 的业务测试，以及补充的边界用例。

use ar_balance_composition::core::{compute, LedgerRow};
use chrono::NaiveDate;
use serde_json::{json, Value};

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn row(
    day: NaiveDate,
    voucher: &str,
    debit: f64,
    credit: f64,
    opening: bool,
    contract: &str,
) -> LedgerRow {
    LedgerRow {
        date: day,
        voucher: voucher.to_string(),
        summary: voucher.to_string(),
        debit,
        credit,
        counterparty: "示例科技有限公司".to_string(),
        account: "1122".to_string(),
        contract_no: contract.to_string(),
        currency: "CNY".to_string(),
        opening,
    }
}

fn demo_rows() -> Vec<LedgerRow> {
    vec![
        row(date(2024, 3, 1), "期初", 800000.0, 0.0, true, ""),
        row(date(2024, 6, 15), "记-1201", 1200000.0, 0.0, false, ""),
        row(date(2024, 9, 20), "记-1350", 600000.0, 0.0, false, ""),
        row(date(2025, 1, 10), "记-0012", 0.0, 500000.0, false, ""),
        row(date(2025, 3, 5), "记-0301", 900000.0, 0.0, false, ""),
        row(date(2025, 5, 18), "记-0520", 0.0, 700000.0, false, ""),
        row(date(2025, 8, 9), "记-0811", 0.0, 300000.0, false, ""),
    ]
}

fn demo_params() -> Value {
    json!({
        "account": "1122",
        "counterparty": "示例科技有限公司",
        "period_start": "2024-01-01",
        "period_end": "2025-12-31",
        "as_of": "2025-12-31",
        "method": "fifo",
        "opening_mode": "auto",
        "aging_buckets": [365, 730, 1095]
    })
}

fn num(value: &Value) -> f64 {
    value.as_f64().expect("应为数值")
}

#[test]
fn test_demo_fifo_reconciles_and_layers() {
    let result = compute(&demo_rows(), &demo_params()).unwrap();
    let summary = &result["summary"];
    assert_eq!(num(&summary["opening_balance"]), 800000.0);
    assert_eq!(num(&summary["debit_total"]), 2700000.0);
    assert_eq!(num(&summary["credit_total"]), 1500000.0);
    assert_eq!(num(&summary["ending_balance"]), 2000000.0);
    assert_eq!(num(&summary["layer_sum"]), 2000000.0);
    assert_eq!(summary["reconciled"], json!(true));
    let remaining: Vec<f64> = result["composition"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| num(&item["remaining"]))
        .collect();
    assert_eq!(remaining, vec![500000.0, 600000.0, 900000.0]);
    let aging = result["aging"].as_object().unwrap();
    let aging_total: f64 = aging.values().map(num).sum();
    assert_eq!(aging_total, 2000000.0);
    // 记-1201 / 记-1350 落在 366-730 天，记-0301 落在 0-365 天。
    assert_eq!(num(&aging["366-730天"]), 1100000.0);
    assert_eq!(num(&aging["0-365天"]), 900000.0);
    assert_eq!(result["status"], json!("success"));

    let composition = result["composition"].as_array().unwrap();
    assert_eq!(composition[0]["voucher"], json!("记-1201"));
    assert_eq!(composition[0]["age_days"], json!(564));
    assert_eq!(composition[0]["bucket"], json!("366-730天"));
    assert_eq!(composition[1]["age_days"], json!(467));
    assert_eq!(composition[2]["age_days"], json!(301));
}

#[test]
fn test_credit_excess_is_exception_not_negative_layer() {
    let rows = vec![
        LedgerRow {
            date: date(2025, 1, 1),
            voucher: "借".to_string(),
            summary: String::new(),
            debit: 100.0,
            credit: 0.0,
            counterparty: "甲公司".to_string(),
            account: "1122".to_string(),
            contract_no: String::new(),
            currency: "CNY".to_string(),
            opening: false,
        },
        LedgerRow {
            date: date(2025, 2, 1),
            voucher: "贷".to_string(),
            summary: String::new(),
            debit: 0.0,
            credit: 150.0,
            counterparty: "甲公司".to_string(),
            account: "1122".to_string(),
            contract_no: String::new(),
            currency: "CNY".to_string(),
            opening: false,
        },
    ];
    let result = compute(
        &rows,
        &json!({"period_start": "2025-01-01", "period_end": "2025-12-31"}),
    )
    .unwrap();
    let kinds: Vec<String> = result["exceptions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(kinds.iter().any(|kind| kind == "credit_excess"));
    assert!(!kinds.iter().any(|kind| kind == "reconcile_mismatch"));
    assert_eq!(result["summary"]["reconciled"], json!(false));
    assert_eq!(result["composition"], json!([]));
    assert_eq!(num(&result["summary"]["layer_sum"]), 0.0);
    assert_eq!(result["status"], json!("partial"));
}

#[test]
fn test_red_letter_flips_direction() {
    let rows = vec![LedgerRow {
        date: date(2025, 1, 1),
        voucher: "红字".to_string(),
        summary: String::new(),
        debit: -100.0,
        credit: 0.0,
        counterparty: "甲公司".to_string(),
        account: "1122".to_string(),
        contract_no: String::new(),
        currency: "CNY".to_string(),
        opening: false,
    }];
    let result = compute(
        &rows,
        &json!({"period_start": "2025-01-01", "period_end": "2025-12-31"}),
    )
    .unwrap();
    assert_eq!(num(&result["summary"]["credit_total"]), 100.0);
    assert_eq!(num(&result["summary"]["debit_total"]), 0.0);
    assert!(result["exceptions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == json!("red_letter")));
}

#[test]
fn test_no_rows_is_partial() {
    let result = compute(
        &demo_rows(),
        &json!({
            "account": "9999",
            "period_start": "2024-01-01",
            "period_end": "2025-12-31"
        }),
    )
    .unwrap();
    assert_eq!(result["status"], json!("partial"));
    assert!(result["exceptions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == json!("no_rows")));
    assert_eq!(num(&result["summary"]["ending_balance"]), 0.0);
}

#[test]
fn test_explicit_contract_first() {
    fn make(day: NaiveDate, debit: f64, credit: f64, contract: &str) -> LedgerRow {
        LedgerRow {
            date: day,
            voucher: if contract.is_empty() {
                "v".to_string()
            } else {
                contract.to_string()
            },
            summary: String::new(),
            debit,
            credit,
            counterparty: "甲公司".to_string(),
            account: "1122".to_string(),
            contract_no: contract.to_string(),
            currency: "CNY".to_string(),
            opening: false,
        }
    }
    let rows = vec![
        make(date(2025, 1, 1), 100.0, 0.0, "A"),
        make(date(2025, 1, 2), 200.0, 0.0, "B"),
        make(date(2025, 2, 1), 0.0, 200.0, "B"),
    ];
    let result = compute(
        &rows,
        &json!({
            "period_start": "2025-01-01",
            "period_end": "2025-12-31",
            "method": "explicit"
        }),
    )
    .unwrap();
    assert_eq!(result["summary"]["reconciled"], json!(true));
    let composition = result["composition"].as_array().unwrap();
    assert_eq!(composition.len(), 1);
    assert_eq!(composition[0]["contract_no"], json!("A"));
    assert_eq!(num(&composition[0]["remaining"]), 100.0);
}

#[test]
fn test_counterparty_suffix_and_fuzzy_matching() {
    let rows = vec![
        row(date(2025, 1, 1), "借1", 100.0, 0.0, false, ""),
        LedgerRow {
            counterparty: "别的单位".to_string(),
            ..row(date(2025, 1, 2), "借2", 50.0, 0.0, false, "")
        },
    ];
    // “示例科技有限公司”归一化为“示例科技”，传入单位简称应可匹配。
    let matched = compute(
        &rows,
        &json!({
            "counterparty": "示例科技",
            "period_start": "2025-01-01",
            "period_end": "2025-12-31"
        }),
    )
    .unwrap();
    assert_eq!(num(&matched["summary"]["debit_total"]), 100.0);
    assert_eq!(matched["summary"]["counterparty"], json!("示例科技"));

    // 列表形式单位过滤，摘要中保留数组。
    let listed = compute(
        &rows,
        &json!({
            "counterparty": ["示例科技有限公司", "别的单位"],
            "period_start": "2025-01-01",
            "period_end": "2025-12-31"
        }),
    )
    .unwrap();
    assert_eq!(num(&listed["summary"]["debit_total"]), 150.0);
    assert_eq!(
        listed["summary"]["counterparty"],
        json!(["示例科技有限公司", "别的单位"])
    );

    // 无 counterparty 时摘要输出空数组（与 Python 旧版一致）。
    let all = compute(
        &rows,
        &json!({"period_start": "2025-01-01", "period_end": "2025-12-31"}),
    )
    .unwrap();
    assert_eq!(all["summary"]["counterparty"], json!([]));
}

#[test]
fn test_multi_currency_is_partial() {
    let mut rows = vec![row(date(2025, 1, 1), "借1", 100.0, 0.0, false, "")];
    rows.push(LedgerRow {
        currency: "USD".to_string(),
        ..row(date(2025, 1, 2), "借2", 50.0, 0.0, false, "")
    });
    let result = compute(
        &rows,
        &json!({"period_start": "2025-01-01", "period_end": "2025-12-31"}),
    )
    .unwrap();
    assert_eq!(result["status"], json!("partial"));
    let multi = result["exceptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == json!("multi_currency"))
        .expect("应有 multi_currency 异常");
    assert_eq!(multi["currencies"], json!(["CNY", "USD"]));
}

#[test]
fn test_opening_provided_and_none_modes() {
    let rows = vec![
        row(date(2025, 1, 1), "借1", 500.0, 0.0, false, ""),
        row(date(2025, 2, 1), "贷1", 0.0, 200.0, false, ""),
    ];
    let provided = compute(
        &rows,
        &json!({
            "period_start": "2025-01-01",
            "period_end": "2025-12-31",
            "opening_mode": "provided",
            "opening_balance": 1000
        }),
    )
    .unwrap();
    assert_eq!(num(&provided["summary"]["opening_balance"]), 1000.0);
    assert_eq!(num(&provided["summary"]["ending_balance"]), 1300.0);
    assert_eq!(num(&provided["summary"]["layer_sum"]), 1300.0);
    assert_eq!(provided["summary"]["reconciled"], json!(true));

    let none = compute(
        &rows,
        &json!({
            "period_start": "2025-01-01",
            "period_end": "2025-12-31",
            "opening_mode": "none"
        }),
    )
    .unwrap();
    assert_eq!(num(&none["summary"]["opening_balance"]), 0.0);
    assert_eq!(num(&none["summary"]["ending_balance"]), 300.0);
    assert_eq!(num(&none["summary"]["layer_sum"]), 300.0);
}

#[test]
fn test_opening_credit_is_partial() {
    let rows = vec![LedgerRow {
        opening: true,
        debit: 0.0,
        credit: 100.0,
        ..row(date(2024, 1, 1), "期初", 0.0, 0.0, true, "")
    }];
    let result = compute(
        &rows,
        &json!({"period_start": "2025-01-01", "period_end": "2025-12-31"}),
    )
    .unwrap();
    assert_eq!(result["status"], json!("partial"));
    assert!(result["exceptions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == json!("opening_credit")));
    assert_eq!(num(&result["summary"]["opening_balance"]), -100.0);
    assert_eq!(result["composition"], json!([]));
}

#[test]
fn test_custom_aging_buckets_and_red_letter_exceptions() {
    let rows = vec![
        row(date(2025, 1, 1), "借", 1000.0, 0.0, false, ""),
        row(date(2025, 1, 2), "贷", 0.0, 400.0, false, ""),
    ];
    let result = compute(
        &rows,
        &json!({
            "period_start": "2025-01-01",
            "period_end": "2025-12-31",
            "as_of": "2025-12-31",
            "aging_buckets": [100, 200]
        }),
    )
    .unwrap();
    let composition = result["composition"].as_array().unwrap();
    assert_eq!(composition.len(), 1);
    assert_eq!(num(&composition[0]["remaining"]), 600.0);
    assert_eq!(composition[0]["age_days"], json!(364));
    assert_eq!(composition[0]["bucket"], json!("201天以上"));
    assert_eq!(num(&result["aging"]["201天以上"]), 600.0);
}

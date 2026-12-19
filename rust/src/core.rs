//! 往来科目余额构成：业务计算与 describe/selfcheck/run。

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use chrono::{Datelike, Local, NaiveDate};
use serde_json::{json, Map, Value};

use crate::io::{read_ledger, write_result};
use crate::util::{is_truthy, object, parse_date_string, value_to_py_str};
use crate::util::round2;
use crate::{TOOL_ID, TOOL_NAME, VERSION};

/// 明细账/序时账中的一行。
#[derive(Debug, Clone)]
pub struct LedgerRow {
    pub date: NaiveDate,
    pub voucher: String,
    pub summary: String,
    pub debit: f64,
    pub credit: f64,
    pub counterparty: String,
    pub account: String,
    pub contract_no: String,
    pub currency: String,
    pub opening: bool,
}

fn iso(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

fn param_text(params: &Value, key: &str, default: &str) -> String {
    match params.get(key) {
        Some(value) if is_truthy(value) => value_to_py_str(value).trim().to_string(),
        _ => default.to_string(),
    }
}

fn param_date(params: &Value, key: &str) -> Option<NaiveDate> {
    match params.get(key) {
        Some(Value::String(text)) => parse_date_string(text),
        _ => None,
    }
}

fn number_like(value: &Value) -> Result<f64, String> {
    match value {
        Value::Null => Ok(0.0),
        Value::Bool(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number
            .as_f64()
            .ok_or_else(|| "数值超出范围".to_string()),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(0.0)
            } else {
                trimmed
                    .parse::<f64>()
                    .map_err(|_| format!("无法将字符串转换为数字：{}", text))
            }
        }
        _ => Err("参数必须是数字".to_string()),
    }
}

fn int_like(value: &Value) -> Result<i64, String> {
    match value {
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                Ok(value)
            } else if let Some(value) = number.as_u64() {
                Ok(value as i64)
            } else {
                Ok(number.as_f64().unwrap_or(0.0) as i64)
            }
        }
        Value::Bool(flag) => Ok(if *flag { 1 } else { 0 }),
        Value::String(text) => {
            let trimmed = text.trim();
            if let Ok(value) = trimmed.parse::<i64>() {
                Ok(value)
            } else {
                trimmed
                    .parse::<f64>()
                    .map(|value| value as i64)
                    .map_err(|_| format!("无法将字符串转换为整数：{}", text))
            }
        }
        _ => Err("账龄区间必须是整数".to_string()),
    }
}

/// 对应 Python `_normalize_name`。
fn normalize_name(value: &str) -> String {
    let lowered = value.trim().to_lowercase();
    let cleaned: String = lowered
        .chars()
        .filter(|ch| {
            !ch.is_whitespace()
                && !matches!(
                    ch,
                    '（' | '）'
                        | '('
                        | ')'
                        | '【'
                        | '】'
                        | '['
                        | ']'
                        | '·'
                        | '.'
                        | ','
                        | '，'
                        | '、'
                        | ':'
                        | '：'
                )
        })
        .collect();
    for suffix in ["股份有限公司", "有限责任公司", "有限公司", "公司", "集团"] {
        if cleaned.ends_with(suffix) {
            return cleaned[..cleaned.len() - suffix.len()].to_string();
        }
    }
    cleaned
}

fn find_longest_match(
    a: &[char],
    b: &[char],
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
) -> (usize, usize, usize) {
    let mut positions: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, ch) in b.iter().enumerate().take(bhi).skip(blo) {
        positions.entry(*ch).or_default().push(j);
    }
    let mut best_i = alo;
    let mut best_j = blo;
    let mut best_size = 0usize;
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for i in alo..ahi {
        let mut new_j2len: HashMap<usize, usize> = HashMap::new();
        if let Some(list) = positions.get(&a[i]) {
            for &j in list {
                let k = j2len.get(&j.wrapping_sub(1)).copied().unwrap_or(0) + 1;
                new_j2len.insert(j, k);
                if k > best_size {
                    best_i = i + 1 - k;
                    best_j = j + 1 - k;
                    best_size = k;
                }
            }
        }
        j2len = new_j2len;
    }
    (best_i, best_j, best_size)
}

fn matching_chars(a: &[char], b: &[char]) -> usize {
    let mut queue = vec![(0usize, a.len(), 0usize, b.len())];
    let mut total = 0usize;
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = find_longest_match(a, b, alo, ahi, blo, bhi);
        if k == 0 {
            continue;
        }
        total += k;
        if alo < i && blo < j {
            queue.push((alo, i, blo, j));
        }
        if i + k < ahi && j + k < bhi {
            queue.push((i + k, ahi, j + k, bhi));
        }
    }
    total
}

/// 对应 difflib.SequenceMatcher(None, a, b).ratio()（短字符串无 autojunk 影响）。
fn similarity_ratio(a: &str, b: &str) -> f64 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() && b_chars.is_empty() {
        return 1.0;
    }
    let matched = matching_chars(&a_chars, &b_chars);
    2.0 * matched as f64 / (a_chars.len() + b_chars.len()) as f64
}

/// 对应 Python `_name_matches`。
fn name_matches(value: &str, wanted: &Value) -> bool {
    if !is_truthy(wanted) {
        return true;
    }
    let candidates: Vec<String> = match wanted {
        Value::Array(items) => items.iter().map(value_to_py_str).collect(),
        other => vec![value_to_py_str(other)],
    };
    let actual = normalize_name(value);
    if actual.is_empty() {
        return false;
    }
    for candidate in candidates {
        let expected = normalize_name(&candidate);
        if expected.is_empty() {
            continue;
        }
        if actual == expected
            || actual.contains(&expected)
            || expected.contains(&actual)
            || similarity_ratio(&actual, &expected) >= 0.85
        {
            return true;
        }
    }
    false
}

/// 对应 Python `_bucket`。
fn bucket_name(age: i64, bounds: &[i64]) -> String {
    let mut previous = 0i64;
    for (index, bound) in bounds.iter().enumerate() {
        if age <= *bound {
            if index == 0 {
                return format!("{}-{}天", previous, bound);
            }
            return format!("{}-{}天", previous + 1, bound);
        }
        previous = *bound;
    }
    format!("{}天以上", previous + 1)
}

fn parse_bounds(params: &Value) -> Result<Vec<i64>, String> {
    let default = vec![365i64, 730, 1095];
    match params.get("aging_buckets") {
        Some(value) if is_truthy(value) => {
            let items = value
                .as_array()
                .ok_or_else(|| "aging_buckets 必须是数组".to_string())?;
            let mut bounds = Vec::new();
            for item in items {
                let bound = int_like(item)?;
                if bound > 0 {
                    bounds.push(bound);
                }
            }
            if bounds.is_empty() {
                Ok(default)
            } else {
                bounds.sort_unstable();
                Ok(bounds)
            }
        }
        _ => Ok(default),
    }
}

struct Layer {
    date: NaiveDate,
    original: f64,
    remaining: f64,
    voucher: String,
    summary: String,
    contract_no: String,
    currency: String,
}

/// 对应 Python `_consume`：指定核销优先，再按 FIFO。
fn consume_layers(
    layers: &mut [Layer],
    amount: f64,
    contract_no: &str,
    explicit: bool,
    tolerance: f64,
) -> f64 {
    let mut remaining = amount;
    if explicit && !contract_no.is_empty() {
        for layer in layers.iter_mut() {
            if remaining <= tolerance {
                break;
            }
            if layer.contract_no == contract_no && layer.remaining > tolerance {
                let take = layer.remaining.min(remaining);
                layer.remaining = round2(layer.remaining - take);
                remaining = round2(remaining - take);
            }
        }
    }
    for layer in layers.iter_mut() {
        if remaining <= tolerance {
            break;
        }
        if layer.remaining <= tolerance {
            continue;
        }
        let take = layer.remaining.min(remaining);
        layer.remaining = round2(layer.remaining - take);
        remaining = round2(remaining - take);
    }
    round2(remaining)
}

fn push_exception(
    exceptions: &mut Vec<Value>,
    kind: &str,
    message: &str,
    details: Vec<(&str, Value)>,
) {
    let mut pairs: Vec<(&str, Value)> = vec![
        ("kind", Value::String(kind.to_string())),
        ("message", Value::String(message.to_string())),
    ];
    pairs.extend(details);
    exceptions.push(object(pairs));
}

fn summary_counterparty(wanted: &Value) -> Value {
    match wanted {
        Value::String(_) => wanted.clone(),
        Value::Array(_) => wanted.clone(),
        Value::Null => Value::Array(Vec::new()),
        Value::Object(map) => Value::Array(
            map.keys()
                .map(|key| Value::String(key.clone()))
                .collect::<Vec<_>>(),
        ),
        _ => Value::Array(Vec::new()),
    }
}

/// 核心计算：把期末余额拆成逐笔构成，输出账龄、勾稽与异常。
///
/// `rows` 为明细账/序时账行，`params` 为 run 参数对象。
pub fn compute(rows: &[LedgerRow], params: &Value) -> Result<Value, String> {
    let tolerance = match params.get("tolerance") {
        Some(value) if is_truthy(value) => number_like(value)?,
        _ => 0.01,
    };
    let tolerance = if tolerance == 0.0 { 0.01 } else { tolerance };
    let account = param_text(params, "account", "");
    let counterparty = params.get("counterparty").cloned().unwrap_or(Value::Null);
    let currency = param_text(params, "currency", "");
    let method = param_text(params, "method", "fifo");
    let explicit = method == "explicit";
    let opening_mode = param_text(params, "opening_mode", "auto");

    let effective_dates: Vec<NaiveDate> = rows
        .iter()
        .filter(|row| !row.opening && row.date.year() > 1970)
        .map(|row| row.date)
        .collect();
    let period_start = param_date(params, "period_start")
        .or_else(|| effective_dates.iter().min().copied())
        .unwrap_or_else(|| Local::now().date_naive());
    let period_end = param_date(params, "period_end")
        .or_else(|| effective_dates.iter().max().copied())
        .unwrap_or(period_start);
    let as_of = param_date(params, "as_of").unwrap_or(period_end);

    let mut included: Vec<&LedgerRow> = Vec::new();
    let mut opening_rows: Vec<&LedgerRow> = Vec::new();
    let mut exceptions: Vec<Value> = Vec::new();

    for row in rows {
        if row.opening {
            if !account.is_empty()
                && !row.account.is_empty()
                && !row.account.starts_with(&account)
            {
                continue;
            }
            if !name_matches(&row.counterparty, &counterparty) {
                continue;
            }
            opening_rows.push(row);
            continue;
        }
        if row.date < period_start || row.date > period_end {
            continue;
        }
        if !account.is_empty() && !row.account.is_empty() && !row.account.starts_with(&account) {
            continue;
        }
        if !name_matches(&row.counterparty, &counterparty) {
            continue;
        }
        if !currency.is_empty() && row.currency != currency {
            continue;
        }
        included.push(row);
    }

    let mut currencies: BTreeSet<String> = BTreeSet::new();
    for row in &included {
        let code = if row.currency.is_empty() {
            "CNY".to_string()
        } else {
            row.currency.clone()
        };
        currencies.insert(code);
    }
    if currency.is_empty() && currencies.len() > 1 {
        push_exception(
            &mut exceptions,
            "multi_currency",
            "多币种未指定 currency，FIFO 可能跨币种",
            vec![(
                "currencies",
                Value::Array(
                    currencies
                        .iter()
                        .map(|code| Value::String(code.clone()))
                        .collect(),
                ),
            )],
        );
    }
    if included.is_empty() && opening_rows.is_empty() {
        push_exception(
            &mut exceptions,
            "no_rows",
            "没有匹配的明细行；请检查科目/单位/期间/列映射",
            vec![
                ("account", Value::String(account.clone())),
                ("counterparty", summary_counterparty(&counterparty)),
                ("period_start", Value::String(iso(period_start))),
                ("period_end", Value::String(iso(period_end))),
            ],
        );
    }

    let mut opening_amount = 0.0f64;
    if opening_mode != "none" {
        if opening_mode == "provided" {
            let raw = match params.get("opening_balance") {
                Some(value) if is_truthy(value) => number_like(value)?,
                _ => 0.0,
            };
            opening_amount = round2(raw);
        } else {
            let total: f64 = opening_rows
                .iter()
                .map(|row| row.debit - row.credit)
                .sum();
            opening_amount = round2(total);
        }
    }
    if opening_amount < -tolerance {
        push_exception(
            &mut exceptions,
            "opening_credit",
            "期初为贷方余额（资产类异常/预收性质），不生成借方层",
            vec![("amount", Value::from(opening_amount))],
        );
    }

    let mut layers: Vec<Layer> = Vec::new();
    let mut opening_date = period_start;
    if !opening_rows.is_empty() {
        if let Some(min_date) = opening_rows
            .iter()
            .filter(|row| row.date.year() > 1970)
            .map(|row| row.date)
            .min()
        {
            opening_date = min_date;
        }
    }
    if opening_amount > tolerance {
        layers.push(Layer {
            date: opening_date,
            original: opening_amount,
            remaining: opening_amount,
            voucher: "期初".to_string(),
            summary: "期初/上年结转".to_string(),
            contract_no: String::new(),
            currency: "CNY".to_string(),
        });
    }

    let mut sorted = included.clone();
    sorted.sort_by(|a, b| {
        (a.date, a.voucher.as_str()).cmp(&(b.date, b.voucher.as_str()))
    });

    let mut total_debit = 0.0f64;
    let mut total_credit = 0.0f64;
    for row in sorted {
        let mut debit = round2(row.debit);
        let mut credit = round2(row.credit);
        if debit < -tolerance {
            push_exception(
                &mut exceptions,
                "red_letter",
                "借方为负数，按贷方处理",
                vec![
                    ("voucher", Value::String(row.voucher.clone())),
                    ("amount", Value::from(debit)),
                ],
            );
            credit += -debit;
            debit = 0.0;
        }
        if credit < -tolerance {
            push_exception(
                &mut exceptions,
                "red_letter",
                "贷方为负数，按借方处理",
                vec![
                    ("voucher", Value::String(row.voucher.clone())),
                    ("amount", Value::from(credit)),
                ],
            );
            debit += -credit;
            credit = 0.0;
        }
        if debit > tolerance && credit > tolerance {
            push_exception(
                &mut exceptions,
                "both_sides",
                "同一行同时有借方与贷方，按先借后贷处理",
                vec![
                    ("voucher", Value::String(row.voucher.clone())),
                    ("debit", Value::from(debit)),
                    ("credit", Value::from(credit)),
                ],
            );
        }
        total_debit += debit;
        total_credit += credit;
        if debit > tolerance {
            layers.push(Layer {
                date: row.date,
                original: debit,
                remaining: debit,
                voucher: row.voucher.clone(),
                summary: row.summary.clone(),
                contract_no: row.contract_no.clone(),
                currency: row.currency.clone(),
            });
        }
        if credit > tolerance {
            let remaining = consume_layers(
                &mut layers,
                credit,
                &row.contract_no,
                explicit,
                tolerance,
            );
            if remaining > tolerance {
                push_exception(
                    &mut exceptions,
                    "credit_excess",
                    "贷方大于可核销借方（预收/贷方余额），未强行生成负账龄",
                    vec![
                        ("date", Value::String(iso(row.date))),
                        ("voucher", Value::String(row.voucher.clone())),
                        ("amount", Value::from(remaining)),
                    ],
                );
            }
        }
    }

    total_debit = round2(total_debit);
    total_credit = round2(total_credit);
    let ending_balance = round2(opening_amount + total_debit - total_credit);
    let layer_sum = round2(
        layers
            .iter()
            .filter(|layer| layer.remaining > tolerance)
            .map(|layer| layer.remaining)
            .sum::<f64>(),
    );
    let reconciled = (layer_sum - ending_balance).abs() <= tolerance.max(0.05);

    let has_composition =
        layers.iter().any(|layer| round2(layer.remaining) > tolerance);
    let bounds = if has_composition {
        parse_bounds(params)?
    } else {
        vec![365i64, 730, 1095]
    };

    let mut composition: Vec<Value> = Vec::new();
    let mut aging: Map<String, Value> = Map::new();
    for layer in &layers {
        let remaining = round2(layer.remaining);
        if remaining <= tolerance {
            continue;
        }
        let age = (as_of - layer.date).num_days().max(0);
        let bucket = bucket_name(age, &bounds);
        composition.push(object(vec![
            ("date", Value::String(iso(layer.date))),
            ("voucher", Value::String(layer.voucher.clone())),
            ("summary", Value::String(layer.summary.clone())),
            ("original_amount", Value::from(round2(layer.original))),
            ("remaining", Value::from(remaining)),
            ("age_days", Value::from(age)),
            ("bucket", Value::String(bucket.clone())),
            ("contract_no", Value::String(layer.contract_no.clone())),
            ("currency", Value::String(layer.currency.clone())),
        ]));
        let previous = aging
            .get(&bucket)
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0);
        aging.insert(bucket, Value::from(round2(previous + remaining)));
    }

    if !reconciled
        && !exceptions
            .iter()
            .any(|item| item.get("kind").and_then(|kind| kind.as_str()) == Some("credit_excess"))
    {
        push_exception(
            &mut exceptions,
            "reconcile_mismatch",
            "层剩余合计与期末余额不一致",
            vec![
                ("layer_sum", Value::from(layer_sum)),
                ("ending_balance", Value::from(ending_balance)),
            ],
        );
    }

    let fatal_kinds = [
        "invalid_date",
        "credit_excess",
        "reconcile_mismatch",
        "opening_credit",
        "multi_currency",
        "no_rows",
    ];
    let status = if exceptions.iter().any(|item| {
        item.get("kind")
            .and_then(|kind| kind.as_str())
            .map(|kind| fatal_kinds.contains(&kind))
            .unwrap_or(false)
    }) {
        "partial"
    } else {
        "success"
    };

    let layer_count = composition.len();
    let exception_count = exceptions.len();
    Ok(object(vec![
        ("status", Value::String(status.to_string())),
        (
            "summary",
            object(vec![
                ("account", Value::String(account)),
                ("counterparty", summary_counterparty(&counterparty)),
                ("period_start", Value::String(iso(period_start))),
                ("period_end", Value::String(iso(period_end))),
                ("as_of", Value::String(iso(as_of))),
                ("opening_balance", Value::from(opening_amount)),
                ("debit_total", Value::from(total_debit)),
                ("credit_total", Value::from(total_credit)),
                ("ending_balance", Value::from(ending_balance)),
                ("layer_sum", Value::from(layer_sum)),
                ("reconciled", Value::Bool(reconciled)),
                ("layer_count", Value::from(layer_count)),
                ("exception_count", Value::from(exception_count)),
                ("method", Value::String(method)),
            ]),
        ),
        ("composition", Value::Array(composition)),
        ("aging", Value::Object(aging)),
        ("exceptions", Value::Array(exceptions)),
    ]))
}

fn params_spec() -> Value {
    let spec = |name: &str, label: &str, desc: &str, kind: &str, extra: Vec<(&str, Value)>| {
        let mut pairs: Vec<(&str, Value)> = vec![
            ("name", Value::String(name.to_string())),
            ("label", Value::String(label.to_string())),
            ("desc", Value::String(desc.to_string())),
            ("type", Value::String(kind.to_string())),
            ("required", Value::Bool(false)),
        ];
        pairs.extend(extra);
        object(pairs)
    };
    Value::Array(vec![
        spec("account", "科目编码/名称", "如 1122；按前缀匹配", "string", vec![]),
        spec("counterparty", "往来单位", "单位名称；可传列表", "string", vec![]),
        spec(
            "period_start",
            "期间开始",
            "YYYY-MM-DD；缺省取账表最早日期",
            "date",
            vec![],
        ),
        spec(
            "period_end",
            "期间结束",
            "YYYY-MM-DD；缺省取账表最晚日期",
            "date",
            vec![],
        ),
        spec("as_of", "账龄基准日", "缺省为期间结束", "date", vec![]),
        spec(
            "opening_mode",
            "期初口径",
            "auto/provided/none",
            "enum",
            vec![(
                "options",
                Value::Array(vec![
                    Value::String("auto".to_string()),
                    Value::String("provided".to_string()),
                    Value::String("none".to_string()),
                ]),
            )],
        ),
        spec(
            "opening_balance",
            "期初余额",
            "opening_mode=provided 时使用",
            "number",
            vec![],
        ),
        spec(
            "method",
            "核销口径",
            "fifo/explicit（指定核销优先）",
            "enum",
            vec![(
                "options",
                Value::Array(vec![
                    Value::String("fifo".to_string()),
                    Value::String("explicit".to_string()),
                ]),
            )],
        ),
        spec(
            "aging_buckets",
            "账龄区间（天）",
            "默认 [365,730,1095]",
            "array",
            vec![],
        ),
        spec("tolerance", "容差", "默认 0.01", "number", vec![]),
        spec("sheet", "工作表", "Excel sheet 名；缺省第一个", "string", vec![]),
        spec(
            "columns",
            "列映射",
            "可选：{标准字段: 实际列名}",
            "object",
            vec![],
        ),
    ])
}

/// 对应 Python `describe`。
pub fn describe() -> Value {
    object(vec![
        ("id", Value::String(TOOL_ID.to_string())),
        ("name", Value::String(TOOL_NAME.to_string())),
        ("version", Value::String(VERSION.to_string())),
        (
            "input_kinds",
            Value::Array(vec![Value::String("ledger".to_string())]),
        ),
        ("params", params_spec()),
        (
            "outputs",
            Value::Array(vec![
                Value::String("result.xlsx".to_string()),
                Value::String("result.json".to_string()),
            ]),
        ),
        ("network", Value::String("none".to_string())),
    ])
}

/// 对应 Python `selfcheck`。
pub fn selfcheck() -> Value {
    let mut checks: Vec<Value> = Vec::new();
    checks.push(object(vec![
        ("name", Value::String("excel_backend".to_string())),
        ("ok", Value::Bool(true)),
        (
            "backend",
            Value::String("calamine + rust_xlsxwriter".to_string()),
        ),
    ]));
    let sample = vec![
        LedgerRow {
            date: NaiveDate::from_ymd_opt(2024, 3, 1).unwrap(),
            voucher: "期初".to_string(),
            summary: "期初".to_string(),
            debit: 800000.0,
            credit: 0.0,
            counterparty: "甲公司".to_string(),
            account: "1122".to_string(),
            contract_no: String::new(),
            currency: "CNY".to_string(),
            opening: true,
        },
        LedgerRow {
            date: NaiveDate::from_ymd_opt(2024, 6, 15).unwrap(),
            voucher: "记-1".to_string(),
            summary: "销售".to_string(),
            debit: 1200000.0,
            credit: 0.0,
            counterparty: "甲公司".to_string(),
            account: "1122".to_string(),
            contract_no: String::new(),
            currency: "CNY".to_string(),
            opening: false,
        },
        LedgerRow {
            date: NaiveDate::from_ymd_opt(2025, 1, 10).unwrap(),
            voucher: "记-2".to_string(),
            summary: "收回".to_string(),
            debit: 0.0,
            credit: 500000.0,
            counterparty: "甲公司".to_string(),
            account: "1122".to_string(),
            contract_no: String::new(),
            currency: "CNY".to_string(),
            opening: false,
        },
    ];
    let params = json!({"account": "1122", "as_of": "2025-12-31"});
    match compute(&sample, &params) {
        Ok(result) => {
            let ending = result["summary"]["ending_balance"].as_f64().unwrap_or(0.0);
            let reconciled = result["summary"]["reconciled"].as_bool().unwrap_or(false);
            checks.push(object(vec![
                ("name", Value::String("fifo_sample".to_string())),
                (
                    "ok",
                    Value::Bool((ending - 1_500_000.0).abs() <= 0.01 && reconciled),
                ),
                ("ending_balance", Value::from(ending)),
            ]));
        }
        Err(error) => {
            checks.push(object(vec![
                ("name", Value::String("fifo_sample".to_string())),
                ("ok", Value::Bool(false)),
                ("error", Value::String(error)),
            ]));
        }
    }
    let ok = checks
        .iter()
        .all(|check| check.get("ok").and_then(|v| v.as_bool()).unwrap_or(false));
    object(vec![("ok", Value::Bool(ok)), ("checks", Value::Array(checks))])
}

fn normalize_display_path(path: &Path) -> String {
    let mut text = path.to_string_lossy().to_string();
    if cfg!(windows) {
        text = text.replace('/', "\\");
        while text.starts_with(".\\") {
            text = text[2..].to_string();
        }
        if text == "." {
            text.clear();
        }
    } else {
        while text.starts_with("./") {
            text = text[2..].to_string();
        }
        if text == "." {
            text.clear();
        }
    }
    text
}

fn result_path_display(out_dir: &str, file: &str) -> String {
    let joined = std::path::Path::new(out_dir).join(file);
    let mut text = normalize_display_path(&joined);
    if text.is_empty() {
        text = file.to_string();
    }
    text
}

/// 对应 Python `run`：读取账表、计算、写出 result.xlsx/result.json。
pub fn run(job: &Value) -> Result<Value, String> {
    let job_obj = job.as_object().ok_or_else(|| "job 必须是对象".to_string())?;
    let params = match job_obj.get("params") {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(value) if is_truthy(value) => return Err("params 必须是对象".to_string()),
        _ => Value::Object(Map::new()),
    };
    let inputs: Vec<Value> = match job_obj.get("inputs") {
        Some(value) if is_truthy(value) => value
            .as_array()
            .ok_or_else(|| "job.inputs 必须是数组".to_string())?
            .clone(),
        _ => Vec::new(),
    };
    let ledger_input = inputs.iter().find(|item| match item.get("kind") {
        None | Some(Value::Null) => true,
        Some(Value::String(kind)) => kind.is_empty() || kind == "ledger",
        _ => false,
    });
    let ledger = ledger_input.ok_or_else(|| "job.inputs 需要一个 ledger 输入".to_string())?;
    let path_value = ledger
        .get("path")
        .ok_or_else(|| "ledger 输入缺少 path".to_string())?;
    let path_text = match path_value {
        Value::String(text) => text.clone(),
        other => value_to_py_str(other),
    };
    let path = std::path::Path::new(&path_text);
    if !path.is_file() {
        return Err(format!("账表不存在：{}", path_text));
    }
    let rows = read_ledger(path, params.get("sheet"), params.get("columns"))?;
    let result = compute(&rows, &params)?;

    let job_id = job_obj
        .get("job_id")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let generated_at = Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    let mut payload = object(vec![
        ("job_id", job_id),
        ("tool", Value::String(TOOL_ID.to_string())),
        ("tool_version", Value::String(VERSION.to_string())),
        ("generated_at", Value::String(generated_at)),
        ("status", result["status"].clone()),
        ("inputs", Value::Array(inputs.clone())),
        ("params", params.clone()),
        ("summary", result["summary"].clone()),
        ("composition", result["composition"].clone()),
        ("aging", result["aging"].clone()),
        ("exceptions", result["exceptions"].clone()),
        ("outputs", Value::Array(Vec::new())),
    ]);

    let out_dir_text = match job_obj.get("out_dir") {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(value) if is_truthy(value) => value_to_py_str(value),
        _ => ".".to_string(),
    };
    let out_dir = std::path::Path::new(&out_dir_text);
    write_result(out_dir, &mut payload)?;
    let result_path = result_path_display(&out_dir_text, "result.json");
    let outputs = payload
        .get("outputs")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    Ok(object(vec![
        ("status", payload["status"].clone()),
        ("summary", payload["summary"].clone()),
        ("result_path", Value::String(result_path)),
        ("outputs", outputs),
    ]))
}

//! 账表读取（.xlsx/.xls/.csv）与结果输出（result.xlsx/result.json）。

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use calamine::{open_workbook_auto, Data, Reader};
use chrono::NaiveDate;
use rust_xlsxwriter::{Workbook, Worksheet, XlsxError};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::core::LedgerRow;
use crate::util::{
    excel_serial_to_date, is_truthy, object, parse_date_string, py_dumps, value_to_py_str,
};
use crate::{TOOL_ID, TOOL_NAME, VERSION};

/// 标准字段到候选列名的别名（与 Python 旧版一致）。
fn aliases(key: &str) -> &'static [&'static str] {
    match key {
        "date" => &["date", "日期", "交易日期", "记账日期", "发生日期", "entry_date"],
        "voucher" => &["voucher", "凭证号", "凭证编号", "voucher_no"],
        "summary" => &["summary", "摘要", "说明", "备注"],
        "debit" => &["debit", "借方", "借方金额", "借记"],
        "credit" => &["credit", "贷方", "贷方金额", "贷记"],
        "amount" => &["amount", "金额", "发生额"],
        "direction" => &["direction", "方向", "借贷", "收支"],
        "counterparty" => &[
            "counterparty",
            "往来单位",
            "对方单位",
            "单位名称",
            "客户名称",
            "供应商名称",
        ],
        "account" => &["account", "科目", "科目编码", "account_code"],
        "contract_no" => &["contract_no", "合同号", "发票号", "合同/发票号", "合同编号"],
        "currency" => &["currency", "币种"],
        "opening" => &["opening_flag", "期初", "是否期初", "opening"],
        _ => &[],
    }
}

#[derive(Debug, Clone, PartialEq)]
enum CellValue {
    Empty,
    String(String),
    Number(f64),
    Bool(bool),
    Date(NaiveDate),
}

struct RawTable {
    headers: Vec<String>,
    rows: Vec<Vec<CellValue>>,
}

fn format_number_general(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e16 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

fn cell_to_raw_str(cell: Option<&CellValue>) -> String {
    match cell {
        None | Some(CellValue::Empty) => String::new(),
        Some(CellValue::String(s)) => s.clone(),
        Some(CellValue::Number(n)) => format_number_general(*n),
        Some(CellValue::Bool(b)) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(CellValue::Date(d)) => d.format("%Y-%m-%d").to_string(),
    }
}

/// 对应 Python `str(value or "").strip()`：数值 0、False、空串都视为空。
fn cell_to_optional_text(cell: Option<&CellValue>) -> String {
    match cell {
        None | Some(CellValue::Empty) => String::new(),
        Some(CellValue::String(s)) => s.trim().to_string(),
        Some(CellValue::Number(n)) => {
            if *n == 0.0 {
                String::new()
            } else {
                format_number_general(*n)
            }
        }
        Some(CellValue::Bool(b)) => {
            if *b {
                "True".to_string()
            } else {
                String::new()
            }
        }
        Some(CellValue::Date(d)) => d.format("%Y-%m-%d").to_string(),
    }
}

/// 对应 Python `_to_number`：空/NaN/None/null 为 0，支持千分位、货币符号、括号负数。
fn parse_number_text(raw: &str) -> f64 {
    let text = raw.trim();
    if text.is_empty() {
        return 0.0;
    }
    let lower = text.to_lowercase();
    if matches!(lower.as_str(), "nan" | "none" | "null") {
        return 0.0;
    }
    let negative = text.starts_with('(') && text.ends_with(')');
    let trimmed = text.trim_matches(|c| c == '(' || c == ')');
    let cleaned: String = trimmed
        .chars()
        .filter(|c| {
            *c != ','
                && *c != '，'
                && !c.is_whitespace()
                && *c != '¥'
                && *c != '￥'
                && *c != '元'
        })
        .collect();
    match cleaned.parse::<f64>() {
        Ok(number) => {
            if negative {
                -number
            } else {
                number
            }
        }
        Err(_) => 0.0,
    }
}

fn cell_to_number(cell: Option<&CellValue>) -> f64 {
    match cell {
        None | Some(CellValue::Empty) => 0.0,
        Some(CellValue::Number(n)) => *n,
        Some(CellValue::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(CellValue::String(s)) => parse_number_text(s),
        Some(CellValue::Date(_)) => 0.0,
    }
}

fn cell_to_date(cell: Option<&CellValue>) -> Option<NaiveDate> {
    match cell {
        Some(CellValue::Date(d)) => Some(*d),
        Some(CellValue::String(s)) => parse_date_string(s),
        Some(CellValue::Number(n)) => excel_serial_to_date(*n),
        _ => None,
    }
}

/// 对应 Python `_is_true`。
fn cell_is_true(cell: Option<&CellValue>) -> bool {
    match cell {
        None | Some(CellValue::Empty) => false,
        Some(CellValue::Bool(b)) => *b,
        Some(CellValue::String(s)) => {
            let text = s.trim().to_lowercase();
            matches!(
                text.as_str(),
                "1" | "true" | "yes" | "y" | "是" | "期初" | "opening"
            )
        }
        Some(CellValue::Number(n)) => {
            let text = format_number_general(*n);
            matches!(text.as_str(), "1")
        }
        Some(CellValue::Date(_)) => false,
    }
}

fn row_is_empty(row: &[CellValue]) -> bool {
    row.iter().all(|cell| match cell {
        CellValue::Empty => true,
        CellValue::String(s) => s.trim().is_empty(),
        _ => false,
    })
}

fn data_to_cell(data: &Data) -> CellValue {
    match data {
        Data::Empty => CellValue::Empty,
        Data::String(s) => CellValue::String(s.clone()),
        Data::Float(f) => CellValue::Number(*f),
        Data::Int(i) => CellValue::Number(*i as f64),
        Data::Bool(b) => CellValue::Bool(*b),
        Data::DateTime(dt) => match dt.as_datetime() {
            Some(datetime) => CellValue::Date(datetime.date()),
            None => CellValue::Empty,
        },
        Data::DateTimeIso(s) => match parse_date_string(s) {
            Some(date) => CellValue::Date(date),
            None => CellValue::String(s.clone()),
        },
        Data::DurationIso(s) => CellValue::String(s.clone()),
        Data::Error(e) => CellValue::String(e.to_string()),
    }
}

fn decode_csv_bytes(bytes: &[u8]) -> Result<String, String> {
    let bytes = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    };
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.to_string());
    }
    let (decoded, _, had_errors) = encoding_rs::GB18030.decode(bytes);
    if had_errors {
        return Err("CSV 编码无法识别（支持 UTF-8 与 GB18030）".to_string());
    }
    Ok(decoded.into_owned())
}

fn read_csv_table(path: &Path) -> Result<RawTable, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取账表失败：{}", e))?;
    let text = decode_csv_bytes(&bytes)?;
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(text.as_bytes());
    let headers_record = reader
        .headers()
        .map_err(|e| format!("CSV 表头解析失败：{}", e))?
        .clone();
    let headers: Vec<String> = headers_record.iter().map(|s| s.to_string()).collect();
    if headers.is_empty() {
        return Err("账表为空或没有表头".to_string());
    }
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|e| format!("CSV 解析失败：{}", e))?;
        let row: Vec<CellValue> = record
            .iter()
            .map(|field| {
                if field.is_empty() {
                    CellValue::Empty
                } else {
                    CellValue::String(field.to_string())
                }
            })
            .collect();
        rows.push(row);
    }
    Ok(RawTable { headers, rows })
}

fn read_excel_table(path: &Path, sheet: Option<&Value>) -> Result<RawTable, String> {
    let mut workbook =
        open_workbook_auto(path).map_err(|e| format!("读取 Excel 失败：{}", e))?;
    let sheet_names = workbook.sheet_names();
    if sheet_names.is_empty() {
        return Err("工作簿中没有工作表".to_string());
    }
    let sheet_name = match sheet {
        None | Some(Value::Null) => sheet_names[0].clone(),
        Some(Value::String(s)) if s.is_empty() => sheet_names[0].clone(),
        Some(Value::String(s)) => {
            if sheet_names.iter().any(|name| name == s) {
                s.clone()
            } else {
                return Err(format!("找不到工作表：{}", s));
            }
        }
        Some(Value::Number(n)) => {
            let idx = n.as_i64().ok_or_else(|| "sheet 索引无效".to_string())?;
            if idx < 0 {
                return Err(format!("找不到工作表索引：{}", idx));
            }
            sheet_names
                .get(idx as usize)
                .cloned()
                .ok_or_else(|| format!("找不到工作表索引：{}", idx))?
        }
        Some(_) => return Err("sheet 必须是工作表名或索引".to_string()),
    };
    let range = workbook
        .worksheet_range(&sheet_name)
        .map_err(|e| format!("读取工作表失败：{}", e))?;
    let raw_rows: Vec<Vec<CellValue>> = range
        .rows()
        .map(|row| row.iter().map(data_to_cell).collect())
        .collect();
    let header_idx = match raw_rows.iter().position(|row| !row_is_empty(row)) {
        Some(idx) => idx,
        None => return Err("账表为空或没有表头".to_string()),
    };
    let headers: Vec<String> = raw_rows[header_idx]
        .iter()
        .enumerate()
        .map(|(idx, cell)| {
            let name = cell_to_raw_str(Some(cell));
            if name.is_empty() {
                format!("Unnamed: {}", idx)
            } else {
                name
            }
        })
        .collect();
    let rows: Vec<Vec<CellValue>> = raw_rows.into_iter().skip(header_idx + 1).collect();
    Ok(RawTable { headers, rows })
}

type ColumnMap = Map<String, Value>;

fn resolve_mapping(columns: Option<&Value>) -> Result<Option<&ColumnMap>, String> {
    match columns {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err("columns 必须是对象（标准字段 → 实际列名）".to_string()),
    }
}

fn pick_column(
    headers: &[String],
    key: &str,
    mapping: Option<&ColumnMap>,
) -> Option<usize> {
    if let Some(map) = mapping {
        if let Some(value) = map.get(key) {
            if is_truthy(value) {
                let candidate = value_to_py_str(value);
                if let Some(idx) = headers.iter().position(|header| header == &candidate) {
                    return Some(idx);
                }
            }
        }
    }
    for alias in aliases(key) {
        if let Some(idx) = headers.iter().position(|header| header == alias) {
            return Some(idx);
        }
    }
    None
}

fn cell_at(row: &[CellValue], idx: Option<usize>) -> Option<&CellValue> {
    idx.and_then(|i| row.get(i))
}

fn table_to_rows(mut table: RawTable, columns: Option<&Value>) -> Result<Vec<LedgerRow>, String> {
    if table.headers.is_empty() {
        return Err("账表为空或没有表头".to_string());
    }
    table.rows.retain(|row| !row_is_empty(row));
    if table.rows.is_empty() {
        // 与 Python 旧版一致：只有表头、没有数据行的账表返回空行列表。
        return Ok(Vec::new());
    }
    let mapping = resolve_mapping(columns)?;
    let headers = &table.headers;

    let date_col = match pick_column(headers, "date", mapping) {
        Some(idx) => idx,
        None => return Err("找不到日期列（date/日期/交易日期/记账日期）".to_string()),
    };
    let debit_col = pick_column(headers, "debit", mapping);
    let credit_col = pick_column(headers, "credit", mapping);
    let amount_col = pick_column(headers, "amount", mapping);
    let direction_col = pick_column(headers, "direction", mapping);
    if !(debit_col.is_some() && credit_col.is_some())
        && !(amount_col.is_some() && direction_col.is_some())
    {
        return Err("找不到借/贷列，也找不到金额+方向列".to_string());
    }

    let voucher_col = pick_column(headers, "voucher", mapping);
    let summary_col = pick_column(headers, "summary", mapping);
    let counterparty_col = pick_column(headers, "counterparty", mapping);
    let account_col = pick_column(headers, "account", mapping);
    let contract_col = pick_column(headers, "contract_no", mapping);
    let currency_col = pick_column(headers, "currency", mapping);
    let opening_col = pick_column(headers, "opening", mapping);

    let has_both_amount_cols = debit_col.is_some() && credit_col.is_some();
    let mut rows = Vec::new();
    for raw in &table.rows {
        let day = cell_to_date(cell_at(raw, Some(date_col)));
        let opening = opening_col
            .and_then(|idx| raw.get(idx))
            .map(|cell| cell_is_true(Some(cell)))
            .unwrap_or(false);
        if day.is_none() && !opening {
            continue;
        }
        let mut debit = cell_to_number(cell_at(raw, debit_col));
        let mut credit = cell_to_number(cell_at(raw, credit_col));
        if !has_both_amount_cols {
            let amount = cell_to_number(cell_at(raw, amount_col));
            let direction = cell_to_raw_str(cell_at(raw, direction_col))
                .trim()
                .to_string();
            if matches!(
                direction.as_str(),
                "借" | "借方" | "收入" | "收款" | "流入"
            ) {
                debit = amount;
            } else {
                credit = amount;
            }
        }
        let mut currency = cell_to_optional_text(cell_at(raw, currency_col));
        if currency.is_empty() {
            currency = "CNY".to_string();
        }
        rows.push(LedgerRow {
            date: day.unwrap_or_else(|| NaiveDate::from_ymd_opt(1970, 1, 1).unwrap()),
            voucher: cell_to_optional_text(cell_at(raw, voucher_col)),
            summary: cell_to_optional_text(cell_at(raw, summary_col)),
            debit,
            credit,
            counterparty: cell_to_optional_text(cell_at(raw, counterparty_col)),
            account: cell_to_optional_text(cell_at(raw, account_col)),
            contract_no: cell_to_optional_text(cell_at(raw, contract_col)),
            currency,
            opening,
        });
    }
    Ok(rows)
}

/// 读取明细账/序时账。
///
/// - `sheet`：工作表名、0 起始索引或空（第一个工作表）；
/// - `columns`：`{标准字段: 实际列名}` 可选映射。
pub fn read_ledger(
    path: &Path,
    sheet: Option<&Value>,
    columns: Option<&Value>,
) -> Result<Vec<LedgerRow>, String> {
    let suffix = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{}", ext.to_lowercase()))
        .unwrap_or_default();
    let table = match suffix.as_str() {
        ".csv" => read_csv_table(path)?,
        ".xlsx" | ".xls" => read_excel_table(path, sheet)?,
        other => {
            return Err(format!(
                "不支持的账表格式：{}（当前支持 .xlsx/.xls/.csv）",
                other
            ))
        }
    };
    table_to_rows(table, columns)
}

fn xlsx_err(err: XlsxError) -> String {
    format!("写入 result.xlsx 失败：{}", err)
}

enum WriteCell {
    Empty,
    String(String),
    Number(f64),
    Bool(bool),
}

fn to_write_cell(value: Option<&Value>) -> WriteCell {
    match value {
        None | Some(Value::Null) => WriteCell::Empty,
        Some(Value::Bool(b)) => WriteCell::Bool(*b),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.is_finite() => WriteCell::Number(f),
            _ => WriteCell::String(n.to_string()),
        },
        Some(Value::String(s)) => WriteCell::String(s.clone()),
        Some(other) => WriteCell::String(value_to_py_str(other)),
    }
}

fn write_cell(
    sheet: &mut Worksheet,
    row: u32,
    col: u16,
    cell: &WriteCell,
) -> Result<(), String> {
    match cell {
        WriteCell::Empty => Ok(()),
        WriteCell::String(text) => {
            if text.is_empty() {
                Ok(())
            } else {
                sheet.write_string(row, col, text).map_err(xlsx_err)?;
                Ok(())
            }
        }
        WriteCell::Number(number) => {
            sheet.write_number(row, col, *number).map_err(xlsx_err)?;
            Ok(())
        }
        WriteCell::Bool(flag) => {
            sheet.write_boolean(row, col, *flag).map_err(xlsx_err)?;
            Ok(())
        }
    }
}

fn write_table(
    sheet: &mut Worksheet,
    headers: &[&str],
    rows: &[Vec<WriteCell>],
) -> Result<(), String> {
    for (col, header) in headers.iter().enumerate() {
        sheet
            .write_string(0, col as u16, *header)
            .map_err(xlsx_err)?;
    }
    for (row_idx, row) in rows.iter().enumerate() {
        for (col_idx, cell) in row.iter().enumerate() {
            write_cell(sheet, (row_idx + 1) as u32, col_idx as u16, cell)?;
        }
    }
    Ok(())
}

fn build_workbook(path: &Path, payload: &Value) -> Result<(), String> {
    let mut workbook = Workbook::new();
    let meta = object(vec![
        (
            "工具",
            Value::String(format!("{} ({}) v{}", TOOL_NAME, TOOL_ID, VERSION)),
        ),
        (
            "生成时间",
            payload
                .get("generated_at")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
        ),
        (
            "参数",
            Value::String(py_dumps(
                payload.get("params").unwrap_or(&Value::Null),
            )),
        ),
        (
            "源文件",
            Value::String(py_dumps(
                payload.get("inputs").unwrap_or(&Value::Null),
            )),
        ),
        (
            "状态",
            payload
                .get("status")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
        ),
    ]);

    {
        let sheet = workbook.add_worksheet();
        sheet.set_name("说明").map_err(xlsx_err)?;
        let meta_rows: Vec<Vec<WriteCell>> = ["工具", "生成时间", "参数", "源文件", "状态"]
            .iter()
            .map(|left| {
                vec![
                    WriteCell::String(left.to_string()),
                    to_write_cell(meta.get(*left)),
                ]
            })
            .collect();
        write_table(sheet, &["项目", "值"], &meta_rows)?;
    }

    {
        let sheet = workbook.add_worksheet();
        sheet.set_name("构成明细").map_err(xlsx_err)?;
        const HEADERS: [&str; 9] = [
            "date",
            "voucher",
            "summary",
            "original_amount",
            "remaining",
            "age_days",
            "bucket",
            "contract_no",
            "currency",
        ];
        let mut rows = Vec::new();
        if let Some(items) = payload.get("composition").and_then(|v| v.as_array()) {
            for item in items {
                let row = HEADERS
                    .iter()
                    .map(|key| to_write_cell(item.get(*key)))
                    .collect();
                rows.push(row);
            }
        }
        write_table(sheet, &HEADERS, &rows)?;
    }

    {
        let sheet = workbook.add_worksheet();
        sheet.set_name("账龄汇总").map_err(xlsx_err)?;
        let mut rows = Vec::new();
        if let Some(aging) = payload.get("aging").and_then(|v| v.as_object()) {
            for (bucket, amount) in aging {
                rows.push(vec![
                    WriteCell::String(bucket.clone()),
                    to_write_cell(Some(amount)),
                ]);
            }
        }
        write_table(sheet, &["账龄区间", "金额"], &rows)?;
    }

    {
        let sheet = workbook.add_worksheet();
        sheet.set_name("勾稽").map_err(xlsx_err)?;
        let summary = payload.get("summary");
        let get = |key: &str| summary.and_then(|s| s.get(key));
        let reconciled_text = if get("reconciled").and_then(|v| v.as_bool()).unwrap_or(false)
        {
            "一致"
        } else {
            "不一致"
        };
        let items: [(&str, Option<&Value>); 6] = [
            ("期初余额", get("opening_balance")),
            ("本期借方", get("debit_total")),
            ("本期贷方", get("credit_total")),
            ("期末余额", get("ending_balance")),
            ("层剩余合计", get("layer_sum")),
            ("勾稽", None),
        ];
        let mut rows = Vec::new();
        for (label, value) in items {
            let amount = if label == "勾稽" {
                WriteCell::String(reconciled_text.to_string())
            } else {
                to_write_cell(value)
            };
            rows.push(vec![WriteCell::String(label.to_string()), amount]);
        }
        write_table(sheet, &["项目", "金额"], &rows)?;
    }

    {
        let sheet = workbook.add_worksheet();
        sheet.set_name("异常").map_err(xlsx_err)?;
        let exceptions: &[Value] = payload
            .get("exceptions")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let mut columns: Vec<String> = Vec::new();
        for item in exceptions {
            if let Some(map) = item.as_object() {
                for key in map.keys() {
                    if !columns.iter().any(|existing| existing == key) {
                        columns.push(key.clone());
                    }
                }
            }
        }
        if columns.is_empty() {
            columns.push("kind".to_string());
            columns.push("message".to_string());
        }
        let header_refs: Vec<&str> = columns.iter().map(|s| s.as_str()).collect();
        let mut rows = Vec::new();
        for item in exceptions {
            let row = columns
                .iter()
                .map(|key| to_write_cell(item.get(key)))
                .collect();
            rows.push(row);
        }
        write_table(sheet, &header_refs, &rows)?;
    }

    workbook.save(path).map_err(xlsx_err)?;
    Ok(())
}

/// 计算文件 SHA-256（十六进制小写）。
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("读取文件失败：{}", e))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("读取文件失败：{}", e))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest.iter() {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{:02x}", byte);
    }
    Ok(out)
}

/// 写出 result.xlsx 与 result.json。
///
/// 先写 xlsx 并计算 SHA-256，再追加到 `payload.outputs`，最后写 result.json。
pub fn write_result(out_dir: &Path, payload: &mut Value) -> Result<PathBuf, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| {
        format!(
            "创建输出目录失败：{}：{}",
            out_dir.display(),
            e
        )
    })?;
    let xlsx_path = out_dir.join("result.xlsx");
    build_workbook(&xlsx_path, payload)?;
    let digest = sha256_file(&xlsx_path)?;

    {
        let payload_obj = payload.as_object_mut().ok_or("payload 必须是对象")?;
        let outputs = payload_obj
            .entry("outputs".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        let outputs = outputs
            .as_array_mut()
            .ok_or("payload.outputs 必须是数组")?;
        outputs.push(object(vec![
            ("kind", Value::String("xlsx".to_string())),
            (
                "path",
                Value::String(
                    xlsx_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string(),
                ),
            ),
            ("sha256", Value::String(digest)),
        ]));
    }

    let json_path = out_dir.join("result.json");
    let text = serde_json::to_string_pretty(payload)
        .map_err(|e| format!("序列化 result.json 失败：{}", e))?;
    let mut file = File::create(&json_path)
        .map_err(|e| format!("写入 result.json 失败：{}：{}", json_path.display(), e))?;
    file.write_all(text.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .map_err(|e| format!("写入 result.json 失败：{}：{}", json_path.display(), e))?;
    Ok(xlsx_path)
}

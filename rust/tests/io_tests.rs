//! 账表读取与结果输出测试（CSV/XLSX、列映射、日期/金额解析、result.json/result.xlsx）。

use std::fs;
use std::path::Path;

use ar_balance_composition::core::run;
use ar_balance_composition::io::{read_ledger, sha256_file, write_result};
use calamine::Reader;
use chrono::NaiveDate;
use rust_xlsxwriter::Workbook;
use serde_json::{json, Value};

fn write_file(dir: &Path, name: &str, content: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, content).unwrap();
    path
}

#[test]
fn test_csv_aliases_dates_amounts_and_opening() {
    let dir = tempfile::tempdir().unwrap();
    let csv = "日期,凭证号,摘要,借方,贷方,往来单位,科目,合同号,币种,期初\n\
2024-03-01,期初,上年结转,800000,0,示例科技有限公司,1122,,CNY,是\n\
2024/6/15,记-1201,销售货款,\"1,200,000.00\",0,示例科技有限公司,1122,HT-001,,\n\
2025-01-10,记-0012,收回货款,0,\"¥500,000元\",示例科技有限公司,1122,HT-001,CNY,\n";
    let path = write_file(dir.path(), "ledger.csv", csv.as_bytes());
    let rows = read_ledger(&path, None, None).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].date, NaiveDate::from_ymd_opt(2024, 3, 1).unwrap());
    assert!(rows[0].opening);
    assert_eq!(rows[0].debit, 800000.0);
    assert_eq!(rows[0].currency, "CNY");
    assert_eq!(rows[1].date, NaiveDate::from_ymd_opt(2024, 6, 15).unwrap());
    assert_eq!(rows[1].debit, 1200000.0);
    assert_eq!(rows[1].voucher, "记-1201");
    assert_eq!(rows[1].currency, "CNY");
    assert_eq!(rows[2].credit, 500000.0);
    assert_eq!(rows[2].contract_no, "HT-001");
    assert!(!rows[2].opening);
}

#[test]
fn test_csv_amount_direction_and_column_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let csv = "发生日期,凭证编号,金额,方向,客户名称,科目编码,期初\n\
2025-01-05,记-1,\"1,000.50\",借,甲公司,1122,\n\
2025-01-06,记-2,(200),贷,甲公司,1122,1\n\
2025-01-07,记-3,\"¥300元\",收款,甲公司,1122,否\n";
    let path = write_file(dir.path(), "map.csv", csv.as_bytes());
    let columns = json!({"summary": "不存在的摘要列"});
    let rows = read_ledger(&path, None, Some(&columns)).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].date, NaiveDate::from_ymd_opt(2025, 1, 5).unwrap());
    assert_eq!(rows[0].debit, 1000.5);
    assert_eq!(rows[0].credit, 0.0);
    assert_eq!(rows[0].summary, "");
    assert_eq!(rows[1].debit, 0.0);
    assert_eq!(rows[1].credit, -200.0);
    assert!(rows[1].opening);
    assert_eq!(rows[2].debit, 300.0);
    assert_eq!(rows[2].credit, 0.0);

    // 显式列映射覆盖别名。
    let columns = json!({
        "date": "发生日期",
        "voucher": "凭证编号",
        "amount": "金额",
        "direction": "方向",
        "counterparty": "客户名称",
        "account": "科目编码",
        "opening": "期初"
    });
    let mapped = read_ledger(&path, None, Some(&columns)).unwrap();
    assert_eq!(mapped.len(), 3);
    assert_eq!(mapped[0].counterparty, "甲公司");
    assert_eq!(mapped[0].account, "1122");
}

#[test]
fn test_csv_bom_and_gbk_and_header_only() {
    let dir = tempfile::tempdir().unwrap();
    let text = "日期,摘要,借方,贷方\n2025-01-01,期初,100,0\n";
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(text.as_bytes());
    let bom_path = write_file(dir.path(), "bom.csv", &bom);
    let rows = read_ledger(&bom_path, None, None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].debit, 100.0);

    let (gbk, _, had_errors) = encoding_rs::GBK.encode(text);
    assert!(!had_errors);
    let gbk_path = write_file(dir.path(), "gbk.csv", &gbk);
    let rows = read_ledger(&gbk_path, None, None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary, "期初");

    // 与 Python 旧版一致：只有表头、无数据行时返回空列表，不校验列。
    let empty_path = write_file(dir.path(), "header_only.csv", "a,b\n".as_bytes());
    assert!(read_ledger(&empty_path, None, None).unwrap().is_empty());
}

#[test]
fn test_csv_missing_columns_and_unsupported_format() {
    let dir = tempfile::tempdir().unwrap();
    let no_debit = write_file(dir.path(), "no_debit.csv", "日期,摘要\n2025-01-01,x\n".as_bytes());
    let err = read_ledger(&no_debit, None, None).unwrap_err();
    assert!(err.contains("找不到借/贷列"), "{}", err);

    let no_date = write_file(dir.path(), "no_date.csv", "借方,贷方\n100,0\n".as_bytes());
    let err = read_ledger(&no_date, None, None).unwrap_err();
    assert!(err.contains("找不到日期列"), "{}", err);

    let unsupported = write_file(dir.path(), "ledger.txt", "hello".as_bytes());
    let err = read_ledger(&unsupported, None, None).unwrap_err();
    assert!(err.contains("不支持的账表格式：.txt"), "{}", err);
}

#[test]
fn test_xlsx_reading_sheets_and_serial_dates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.xlsx");
    {
        let mut workbook = Workbook::new();
        {
            let sheet = workbook.add_worksheet();
            sheet.set_name("明细").unwrap();
            let headers = [
                "日期", "凭证号", "摘要", "借方", "贷方", "往来单位", "科目", "合同号", "币种", "期初",
            ];
            for (col, header) in headers.iter().enumerate() {
                sheet.write_string(0, col as u16, *header).unwrap();
            }
            // 第 1 行使用 Excel 序列号 45352（2024-03-01）作为未设置日期格式的数值日期。
            sheet.write_number(1, 0, 45352.0).unwrap();
            sheet.write_string(1, 1, "期初").unwrap();
            sheet.write_string(1, 2, "上年结转").unwrap();
            sheet.write_number(1, 3, 800000.0).unwrap();
            sheet.write_number(1, 4, 0.0).unwrap();
            sheet.write_string(1, 5, "示例科技有限公司").unwrap();
            sheet.write_string(1, 6, "1122").unwrap();
            sheet.write_string(1, 7, "").unwrap();
            sheet.write_string(1, 8, "CNY").unwrap();
            sheet.write_string(1, 9, "是").unwrap();

            sheet.write_string(2, 0, "2024-06-15").unwrap();
            sheet.write_string(2, 1, "记-1201").unwrap();
            sheet.write_string(2, 2, "销售货款").unwrap();
            sheet.write_number(2, 3, 1200000.0).unwrap();
            sheet.write_number(2, 4, 0.0).unwrap();
            sheet.write_string(2, 5, "示例科技有限公司").unwrap();
            sheet.write_string(2, 6, "1122").unwrap();
            sheet.write_string(2, 7, "HT-001").unwrap();
            sheet.write_string(2, 8, "CNY").unwrap();
            sheet.write_string(2, 9, "").unwrap();
        }
        {
            let sheet = workbook.add_worksheet();
            sheet.set_name("第二表").unwrap();
            sheet.write_string(0, 0, "date").unwrap();
            sheet.write_string(0, 1, "debit").unwrap();
            sheet.write_string(0, 2, "credit").unwrap();
            sheet.write_string(1, 0, "2025-02-01").unwrap();
            sheet.write_number(1, 1, 50.0).unwrap();
            sheet.write_number(1, 2, 10.0).unwrap();
        }
        workbook.save(&path).unwrap();
    }

    let rows = read_ledger(&path, None, None).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].date, NaiveDate::from_ymd_opt(2024, 3, 1).unwrap());
    assert!(rows[0].opening);
    assert_eq!(rows[0].debit, 800000.0);
    assert_eq!(rows[0].currency, "CNY");
    assert_eq!(rows[1].date, NaiveDate::from_ymd_opt(2024, 6, 15).unwrap());
    assert_eq!(rows[1].voucher, "记-1201");
    assert_eq!(rows[1].contract_no, "HT-001");

    let sheet2 = read_ledger(&path, Some(&json!("第二表")), None).unwrap();
    assert_eq!(sheet2.len(), 1);
    assert_eq!(sheet2[0].debit, 50.0);
    assert_eq!(sheet2[0].credit, 10.0);

    let by_index = read_ledger(&path, Some(&json!(1)), None).unwrap();
    assert_eq!(by_index.len(), 1);

    let err = read_ledger(&path, Some(&json!("不存在")), None).unwrap_err();
    assert!(err.contains("找不到工作表"), "{}", err);
}

#[test]
fn test_result_outputs_sheets_json_and_sha256() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("ledger.csv");
    let csv = "日期,凭证号,摘要,借方,贷方,往来单位,科目,合同号,币种,期初\n\
2024-03-01,期初,上年结转,800000,0,示例科技有限公司,1122,,CNY,是\n\
2024-06-15,记-1201,销售货款,1200000,0,示例科技有限公司,1122,HT-001,CNY,\n\
2025-01-10,记-0012,收回货款,0,500000,示例科技有限公司,1122,HT-001,CNY,\n";
    fs::write(&input, csv.as_bytes()).unwrap();
    let out_dir = dir.path().join("out");
    let job = json!({
        "job_id": "test-001",
        "inputs": [{"kind": "ledger", "path": input.to_string_lossy()}],
        "params": {
            "account": "1122",
            "counterparty": "示例科技有限公司",
            "period_start": "2024-01-01",
            "period_end": "2025-12-31",
            "as_of": "2025-12-31",
            "method": "fifo"
        },
        "out_dir": out_dir.to_string_lossy()
    });
    let result = run(&job).unwrap();
    assert_eq!(result["status"], json!("success"));
    assert_eq!(result["summary"]["ending_balance"].as_f64().unwrap(), 1500000.0);
    assert_eq!(
        result["result_path"].as_str().unwrap(),
        out_dir.join("result.json").to_string_lossy()
    );
    let outputs = result["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0]["kind"], json!("xlsx"));
    assert_eq!(outputs[0]["path"], json!("result.xlsx"));

    let json_path = out_dir.join("result.json");
    let xlsx_path = out_dir.join("result.xlsx");
    assert!(json_path.is_file());
    assert!(xlsx_path.is_file());
    assert_eq!(
        outputs[0]["sha256"].as_str().unwrap(),
        sha256_file(&xlsx_path).unwrap()
    );

    let payload: Value = serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    for key in [
        "job_id",
        "tool",
        "tool_version",
        "generated_at",
        "status",
        "inputs",
        "params",
        "summary",
        "composition",
        "aging",
        "exceptions",
        "outputs",
    ] {
        assert!(payload.get(key).is_some(), "result.json 缺少字段 {}", key);
    }
    assert_eq!(payload["tool"], json!("ar-balance-composition"));
    assert_eq!(payload["tool_version"], json!("0.1.0"));
    assert_eq!(payload["job_id"], json!("test-001"));
    assert_eq!(payload["outputs"][0]["sha256"], outputs[0]["sha256"]);
    assert_eq!(payload["summary"]["ending_balance"].as_f64().unwrap(), 1500000.0);
    assert_eq!(payload["composition"].as_array().unwrap().len(), 2);
    assert_eq!(payload["composition"][0]["voucher"], json!("期初"));
    assert_eq!(payload["composition"][0]["remaining"].as_f64().unwrap(), 300000.0);
    assert_eq!(payload["composition"][1]["voucher"], json!("记-1201"));
    assert_eq!(payload["composition"][1]["remaining"].as_f64().unwrap(), 1200000.0);

    // 检查 result.xlsx 的表名与部分单元格。
    let mut workbook = calamine::open_workbook_auto(&xlsx_path).unwrap();
    let names = workbook.sheet_names();
    assert_eq!(
        names,
        vec![
            "说明".to_string(),
            "构成明细".to_string(),
            "账龄汇总".to_string(),
            "勾稽".to_string(),
            "异常".to_string()
        ]
    );
    let meta = workbook.worksheet_range("说明").unwrap();
    assert_eq!(meta.get((0, 0)).cloned(), Some(calamine::Data::String("项目".into())));
    assert_eq!(meta.get((1, 1)).cloned(), Some(calamine::Data::String(
        "往来科目余额构成 (ar-balance-composition) v0.1.0".into()
    )));
    let composition = workbook.worksheet_range("构成明细").unwrap();
    assert_eq!(
        composition.get((0, 0)).cloned(),
        Some(calamine::Data::String("date".into()))
    );
    assert_eq!(
        composition.get((0, 7)).cloned(),
        Some(calamine::Data::String("contract_no".into()))
    );
    assert_eq!(
        composition.get((1, 1)).cloned(),
        Some(calamine::Data::String("期初".into()))
    );
    assert_eq!(
        composition.get((2, 1)).cloned(),
        Some(calamine::Data::String("记-1201".into()))
    );
    let aging = workbook.worksheet_range("账龄汇总").unwrap();
    assert_eq!(
        aging.get((0, 0)).cloned(),
        Some(calamine::Data::String("账龄区间".into()))
    );
    let reconciliation = workbook.worksheet_range("勾稽").unwrap();
    assert_eq!(
        reconciliation.get((6, 1)).cloned(),
        Some(calamine::Data::String("一致".into()))
    );
    let exceptions = workbook.worksheet_range("异常").unwrap();
    assert_eq!(
        exceptions.get((0, 0)).cloned(),
        Some(calamine::Data::String("kind".into()))
    );
    assert_eq!(
        exceptions.get((0, 1)).cloned(),
        Some(calamine::Data::String("message".into()))
    );

    // 重复运行应覆盖旧文件。
    let result2 = run(&job).unwrap();
    assert_eq!(result2["status"], json!("success"));
}

#[test]
fn test_write_result_appends_outputs_without_mutating_other_fields() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("out");
    let mut payload = json!({
        "job_id": "x",
        "tool": "ar-balance-composition",
        "tool_version": "0.1.0",
        "generated_at": "2026-01-01T00:00:00+08:00",
        "status": "success",
        "inputs": [],
        "params": {},
        "summary": {
            "opening_balance": 0.0,
            "debit_total": 0.0,
            "credit_total": 0.0,
            "ending_balance": 0.0,
            "layer_sum": 0.0,
            "reconciled": true
        },
        "composition": [],
        "aging": {},
        "exceptions": [],
        "outputs": []
    });
    let before = payload.clone();
    write_result(&out_dir, &mut payload).unwrap();
    assert_eq!(payload["job_id"], before["job_id"]);
    assert_eq!(payload["summary"], before["summary"]);
    assert_eq!(payload["outputs"].as_array().unwrap().len(), 1);
    let digest = payload["outputs"][0]["sha256"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()));
}

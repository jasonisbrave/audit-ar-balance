//! JSON-RPC stdio 协议集成测试：直接启动编译出的二进制。

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use ar_balance_composition::io::sha256_file;
use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_ar-balance-composition");

fn run_rpc(input: &str) -> (String, String) {
    let mut child = Command::new(BIN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动二进制失败");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin.write_all(input.as_bytes()).expect("写入 stdin");
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("等待进程");
    assert!(output.status.success(), "进程退出异常：{:?}", output.status);
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn parse_lines(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("响应应为 JSON"))
        .collect()
}

#[test]
fn test_rpc_protocol_full_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = dir.path().join("ledger.csv");
    let csv = "日期,凭证号,摘要,借方,贷方,往来单位,科目,合同号,币种,期初\n\
2024-03-01,期初,上年结转,800000,0,示例科技有限公司,1122,,CNY,是\n\
2024-06-15,记-1201,销售货款,1200000,0,示例科技有限公司,1122,HT-001,CNY,\n\
2025-01-10,记-0012,收回货款,0,500000,示例科技有限公司,1122,HT-001,CNY,\n";
    fs::write(&ledger, csv.as_bytes()).unwrap();
    let out_dir = dir.path().join("out");
    let job = json!({
        "job_id": "rpc-demo",
        "inputs": [{"kind": "ledger", "path": ledger.to_string_lossy()}],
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

    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "describe"}),
        json!({"jsonrpc": "2.0", "id": "self", "method": "selfcheck", "params": null}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "unknown"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "run", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "run", "params": {"job": {"inputs": [], "params": {}}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "run", "params": {"job": {"inputs": [{"kind": "ledger", "path": dir.path().join("missing.csv").to_string_lossy()}], "params": {}}}}),
        json!({"jsonrpc": "2.0", "id": 6, "method": "run", "params": {"job": job}}),
        json!({"jsonrpc": "2.0", "id": 7, "method": "shutdown"}),
        json!({"jsonrpc": "2.0", "id": 8, "method": "describe"}),
    ];
    let mut input = String::new();
    for (idx, request) in requests.iter().enumerate() {
        if idx == 2 {
            input.push_str("not-json\n\n");
        }
        input.push_str(&serde_json::to_string(request).unwrap());
        input.push('\n');
    }
    let (stdout, stderr) = run_rpc(&input);
    assert!(stderr.is_empty(), "stderr 应为空：{}", stderr);
    let responses = parse_lines(&stdout);
    assert_eq!(responses.len(), 9, "shutdown 后应停止读取后续请求");

    let describe = &responses[0];
    assert_eq!(describe["jsonrpc"], json!("2.0"));
    assert_eq!(describe["id"], json!(1));
    let result = &describe["result"];
    assert_eq!(result["id"], json!("ar-balance-composition"));
    assert_eq!(result["name"], json!("往来科目余额构成"));
    assert_eq!(result["version"], json!("0.1.0"));
    assert_eq!(result["input_kinds"], json!(["ledger"]));
    assert_eq!(result["outputs"], json!(["result.xlsx", "result.json"]));
    assert_eq!(result["network"], json!("none"));
    let params = result["params"].as_array().unwrap();
    assert_eq!(params.len(), 12);
    let names: Vec<&str> = params
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "account",
            "counterparty",
            "period_start",
            "period_end",
            "as_of",
            "opening_mode",
            "opening_balance",
            "method",
            "aging_buckets",
            "tolerance",
            "sheet",
            "columns"
        ]
    );
    let opening_mode = &params[5];
    assert_eq!(opening_mode["type"], json!("enum"));
    assert_eq!(opening_mode["options"], json!(["auto", "provided", "none"]));
    assert_eq!(params[11]["type"], json!("object"));

    let selfcheck = &responses[1];
    assert_eq!(selfcheck["id"], json!("self"));
    assert_eq!(selfcheck["result"]["ok"], json!(true));
    let checks = selfcheck["result"]["checks"].as_array().unwrap();
    let fifo = checks
        .iter()
        .find(|item| item["name"] == json!("fifo_sample"))
        .expect("selfcheck 应包含 fifo_sample");
    assert_eq!(fifo["ok"], json!(true));
    assert_eq!(fifo["ending_balance"].as_f64().unwrap(), 1500000.0);

    let parse_error = &responses[2];
    assert_eq!(parse_error["id"], Value::Null);
    assert_eq!(parse_error["error"]["code"], json!(-32700));
    assert_eq!(parse_error["error"]["message"], json!("parse error"));
    assert!(parse_error["error"].get("data").is_none());

    let unknown = &responses[3];
    assert_eq!(unknown["id"], json!(2));
    assert_eq!(unknown["error"]["code"], json!(-32601));
    assert_eq!(unknown["error"]["message"], json!("unknown method: unknown"));
    assert_eq!(unknown["error"]["data"], Value::Null);

    let missing_job = &responses[4];
    assert_eq!(missing_job["id"], json!(3));
    assert_eq!(missing_job["error"]["code"], json!(-32602));
    assert_eq!(
        missing_job["error"]["message"],
        json!("run 需要 params.job 对象")
    );
    assert_eq!(missing_job["error"]["data"], Value::Null);

    let missing_ledger = &responses[5];
    assert_eq!(missing_ledger["id"], json!(4));
    assert_eq!(missing_ledger["error"]["code"], json!(2));
    assert_eq!(
        missing_ledger["error"]["message"],
        json!("job.inputs 需要一个 ledger 输入")
    );
    assert_eq!(missing_ledger["error"]["data"], Value::Null);

    let missing_file = &responses[6];
    assert_eq!(missing_file["id"], json!(5));
    assert_eq!(missing_file["error"]["code"], json!(2));
    assert!(missing_file["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("账表不存在："));

    let run_response = &responses[7];
    assert_eq!(run_response["id"], json!(6));
    let run_result = &run_response["result"];
    assert_eq!(run_result["status"], json!("success"));
    assert_eq!(run_result["summary"]["ending_balance"].as_f64().unwrap(), 1500000.0);
    let result_path = run_result["result_path"].as_str().unwrap();
    assert!(result_path.ends_with("result.json"), "{}", result_path);
    assert!(std::path::Path::new(result_path).is_file(), "{}", result_path);
    let xlsx_path = out_dir.join("result.xlsx");
    assert!(xlsx_path.is_file());
    let outputs = run_result["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0]["kind"], json!("xlsx"));
    assert_eq!(outputs[0]["path"], json!("result.xlsx"));
    assert_eq!(
        outputs[0]["sha256"].as_str().unwrap(),
        sha256_file(&xlsx_path).unwrap()
    );

    let shutdown = &responses[8];
    assert_eq!(shutdown["id"], json!(7));
    assert_eq!(shutdown["result"], json!({"ok": true}));
}

#[test]
fn test_rpc_shutdown_and_eof_behavior() {
    let (stdout, stderr) = run_rpc("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"shutdown\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"describe\"}\n");
    assert!(stderr.is_empty(), "{}", stderr);
    let responses = parse_lines(&stdout);
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["id"], json!(1));
    assert_eq!(responses[0]["result"], json!({"ok": true}));

    // EOF 退出且不输出额外内容。
    let (stdout, stderr) = run_rpc("");
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn test_rpc_run_business_error_codes() {
    let dir = tempfile::tempdir().unwrap();
    let unsupported = dir.path().join("ledger.txt");
    fs::write(&unsupported, "x").unwrap();
    let requests = [
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "run",
            "params": {"job": {"inputs": [{"kind": "ledger", "path": unsupported.to_string_lossy()}], "params": {}}}
        }),
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "run",
            "params": {"job": "not-object"}
        }),
        json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"}),
    ];
    let input: String = requests
        .iter()
        .map(|request| format!("{}\n", serde_json::to_string(request).unwrap()))
        .collect();
    let (stdout, stderr) = run_rpc(&input);
    assert!(stderr.is_empty(), "{}", stderr);
    let responses = parse_lines(&stdout);
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["error"]["code"], json!(2));
    assert!(responses[0]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("不支持的账表格式"));
    assert_eq!(responses[1]["error"]["code"], json!(-32602));
    assert_eq!(responses[2]["result"], json!({"ok": true}));
}

//! JSON-RPC stdio 协议：describe / selfcheck / run / shutdown。

use std::io::{self, BufRead, BufReader, Write};

use serde_json::{Map, Value};

use crate::core;
use crate::util::{is_truthy, object, value_to_py_str};

/// JSON-RPC 错误；`include_data` 对应 Python 旧版 `RpcError` 总是带 `data` 字段。
#[derive(Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
    pub include_data: bool,
}

impl RpcError {
    fn business(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
            data: None,
            include_data: true,
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        RpcError {
            code: -32603,
            message: message.into(),
            data: None,
            include_data: false,
        }
    }
}

/// 处理单个 JSON-RPC 方法。
pub fn handle(method: &str, params: &Value) -> Result<Value, RpcError> {
    match method {
        "describe" => Ok(core::describe()),
        "selfcheck" => Ok(core::selfcheck()),
        "run" => match params.get("job") {
            Some(job) if job.is_object() => core::run(job).map_err(|error| {
                if let Some(rest) = error.strip_prefix("internal:") {
                    RpcError::internal(rest.to_string())
                } else {
                    RpcError::business(2, error)
                }
            }),
            _ => Err(RpcError::business(-32602, "run 需要 params.job 对象")),
        },
        "shutdown" => Ok(object(vec![("ok", Value::Bool(true))])),
        other => Err(RpcError::business(
            -32601,
            format!("unknown method: {}", other),
        )),
    }
}

fn method_name(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "None".to_string(),
        Some(other) => value_to_py_str(other),
    }
}

fn normalized_params(value: Option<&Value>) -> Value {
    match value {
        Some(value) if is_truthy(value) => value.clone(),
        _ => Value::Object(Map::new()),
    }
}

fn write_response<W: Write>(out: &mut W, message: &Value) {
    if let Ok(text) = serde_json::to_string(message) {
        let _ = out.write_all(text.as_bytes());
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }
}

fn error_object(error: &RpcError) -> Value {
    let mut pairs: Vec<(&str, Value)> = vec![
        ("code", Value::from(error.code)),
        ("message", Value::String(error.message.clone())),
    ];
    if error.include_data {
        pairs.push(("data", error.data.clone().unwrap_or(Value::Null)));
    }
    object(pairs)
}

/// 运行 JSON-RPC stdio 服务循环，直到 shutdown 或 stdin EOF。
pub fn serve() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut reader = BufReader::new(stdin.lock());
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        buffer.clear();
        let read = match reader.read_until(b'\n', &mut buffer) {
            Ok(read) => read,
            Err(_) => break,
        };
        if read == 0 {
            break;
        }
        let raw = String::from_utf8_lossy(&buffer);
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                let response = object(vec![
                    ("jsonrpc", Value::String("2.0".to_string())),
                    ("id", Value::Null),
                    (
                        "error",
                        object(vec![
                            ("code", Value::from(-32700)),
                            ("message", Value::String("parse error".to_string())),
                        ]),
                    ),
                ]);
                write_response(&mut out, &response);
                continue;
            }
        };
        let request_id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = method_name(request.get("method"));
        let params = normalized_params(request.get("params"));
        let response = match handle(&method, &params) {
            Ok(result) => object(vec![
                ("jsonrpc", Value::String("2.0".to_string())),
                ("id", request_id),
                ("result", result),
            ]),
            Err(error) => object(vec![
                ("jsonrpc", Value::String("2.0".to_string())),
                ("id", request_id),
                ("error", error_object(&error)),
            ]),
        };
        write_response(&mut out, &response);
        if method == "shutdown" {
            break;
        }
    }
}

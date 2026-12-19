# 往来科目余额构成

独立运行的 Rust 审计小工具（JSON-RPC stdio），工具 id：`ar-balance-composition`，版本 `0.1.0`。
不依赖 Python、pandas/openpyxl，不访问网络。

- 工具契约：`plugin.json`（`api_version=1`，`protocol=jsonrpc-stdio`，`entry` 指向构建后的 Rust 二进制）
- 技能说明：`SKILL.md`
- 当前实现：`rust/`（纯 Rust）
- 旧版参考：`src/`、`tests/`、`pyproject.toml`（Python 旧版实现，保留作行为对照）
- 样例：`examples/`

## 功能

- 读取 `.xlsx` / `.xls` / `.csv` 明细账或序时账，支持日期/金额解析、列名别名与 `columns` 映射；
- 按科目、往来单位、期间、币种筛选；期初口径支持 `auto` / `provided` / `none`；
- 核销口径支持 FIFO（默认）与 `explicit`（同合同号/发票号优先核销）；
- 输出逐笔构成、账龄区间汇总、勾稽结果与异常清单；
- 生成 `result.json` 与 `result.xlsx`；xlsx 含 `说明`、`构成明细`、`账龄汇总`、`勾稽`、`异常` 五个工作表；
- JSON-RPC 方法：`describe`、`selfcheck`、`run`、`shutdown`。

## 构建

要求 Rust 工具链（依赖要求 rustc >= 1.89，edition 2021）。首次构建需从 crates.io 下载依赖。

```powershell
cd rust
cargo build --release
```

产物为 `rust\target\release\ar-balance-composition.exe`，即 `plugin.json` 中 `entry` 指向的路径。

## 运行

程序从 stdin 逐行读取 JSON-RPC 2.0 请求，向 stdout 逐行输出响应（UTF-8，每行一个 JSON）；
收到 `shutdown` 或 stdin 结束后退出。正常业务运行不向 stderr 输出内容。

```powershell
# 1. 查询工具描述
'{"jsonrpc":"2.0","id":1,"method":"describe"}' | .\rust\target\release\ar-balance-composition.exe

# 2. 自检并关闭
@(
  '{"jsonrpc":"2.0","id":2,"method":"selfcheck"}',
  '{"jsonrpc":"2.0","id":3,"method":"shutdown"}'
) | .\rust\target\release\ar-balance-composition.exe

# 3. 运行样例 job（在仓库根目录执行；结果写入 examples\out）
Get-Content -Raw -Encoding UTF8 .\examples\run_request.json | .\rust\target\release\ar-balance-composition.exe
```

样例 job 对象见 `examples\demo_job.json`（与 `examples\run_request.json` 中的 `params.job` 相同），
样例账表为 `examples\demo_ledger.csv`。运行成功后 `examples\out\result.json` 的 `status` 为 `success`，
`summary.ending_balance` 与 `summary.layer_sum` 均为 `2000000.0`，`reconciled` 为 `true`。

`run` 的 job 结构：

```json
{
  "job_id": "可选，原样写入结果",
  "inputs": [{"kind": "ledger", "path": "账表路径"}],
  "params": {
    "account": "1122",
    "counterparty": "单位名称或列表",
    "period_start": "2024-01-01",
    "period_end": "2025-12-31",
    "as_of": "2025-12-31",
    "opening_mode": "auto",
    "method": "fifo",
    "aging_buckets": [365, 730, 1095],
    "tolerance": 0.01,
    "sheet": "可选：工作表名或 0 起始索引",
    "columns": {"标准字段": "实际列名"}
  },
  "out_dir": "输出目录，缺省 ."
}
```

`inputs` 中第一个 `kind` 为 `ledger`、空或省略的输入会被作为账表；`path` 相对当前工作目录解析。

## 测试

```powershell
cd rust
cargo test
```

覆盖范围：

- `tests/core_tests.rs`：对应 Python 旧版 `tests/test_core.py` 的 5 个业务用例，以及单位名称匹配、多币种、期初口径、红字/自定义账龄等补充用例；
- `tests/io_tests.rs`：CSV（UTF-8/GBK/BOM、金额与日期解析、列映射、金额+方向）、XLSX（多工作表、序列号日期）、`result.json` / `result.xlsx` 结构与 SHA-256；
- `tests/rpc_tests.rs`：启动编译产物验证 `describe` / `selfcheck` / `run` / `shutdown`、错误码、parse error 与 shutdown 后退出。

## 协议与输出

### JSON-RPC 方法

| method | 参数 | 结果 |
|---|---|---|
| `describe` | 无 | 工具 id/name/version、12 个 params 定义、输出文件名、`network: "none"` |
| `selfcheck` | 无 | `{"ok": bool, "checks": [...]}`，含 `excel_backend` 与 `fifo_sample` |
| `run` | `params.job` 对象 | `{"status", "summary", "result_path", "outputs"}` |
| `shutdown` | 无 | `{"ok": true}`，响应后进程退出 |

错误响应保持 `{"jsonrpc":"2.0","id":...,"error":{"code":...,"message":...,"data":null}}` 结构：
`-32700` JSON 解析失败、`-32601` 未知方法、`-32602` `run` 缺少对象类型的 `params.job`、
`2` 业务/账表错误（找不到输入、账表不存在、格式不支持、缺列等）。

### result.json

顶层字段：`job_id`、`tool`、`tool_version`、`generated_at`、`status`、`inputs`、`params`、
`summary`、`composition`、`aging`、`exceptions`、`outputs`。

- `summary`：`account`、`counterparty`、`period_start`、`period_end`、`as_of`、`opening_balance`、
  `debit_total`、`credit_total`、`ending_balance`、`layer_sum`、`reconciled`、`layer_count`、
  `exception_count`、`method`；
- `composition`：逐笔剩余层（`date`、`voucher`、`summary`、`original_amount`、`remaining`、
  `age_days`、`bucket`、`contract_no`、`currency`）；
- `aging`：账龄区间到金额的映射；
- `exceptions`：`kind`、`message` 及明细字段；kind 包括 `no_rows`、`multi_currency`、
  `opening_credit`、`red_letter`、`both_sides`、`credit_excess`、`reconcile_mismatch`；
- `outputs`：`[{"kind":"xlsx","path":"result.xlsx","sha256":"..."}]`。

失败类异常（`no_rows`、`multi_currency`、`opening_credit`、`credit_excess`、`reconcile_mismatch` 等）
会使 `status` 为 `partial`；红字与单行双边异常不改变 `status`。

### result.xlsx

`说明`（工具/生成时间/参数/源文件/状态）、`构成明细`、`账龄汇总`、`勾稽`、`异常` 五个工作表。
输出只写目标目录，不修改源账表。

## 与 Python 旧版的差异

- 运行时不同：当前版本为纯 Rust 独立二进制，不依赖 Python/pandas/openpyxl；Python 旧版仅作参考保留。
- `selfcheck` 后端检查由 `openpyxl` 改为 `excel_backend`（`calamine + rust_xlsxwriter`），`fifo_sample` 检查保持一致。
- 业务算法（过滤、FIFO/指定核销、账龄、勾稽、异常与 `status` 判定）按旧版逐项移植，`result.json` 字段与层级不变。
- xlsx 写入库不同，xlsx 文件字节及 `sha256` 自然不同；`generated_at` 与 `outputs[0].sha256` 也会随每次运行变化。
- 日期解析覆盖常见格式（`YYYY-MM-DD`、`YYYY/M/D`、`YYYY.M.D`、`YYYYMMDD`、`YYYY年M月D日` 以及带时间或 RFC 3339 的写法）；
  pandas 能解析的非常规本地化格式可能解析失败并按旧逻辑跳过。
- Excel 数值型日期单元格按 1900 日期序列号解析；CSV 日期按文本解析。

## 已知限制

- 仅支持 `.xlsx` / `.xls` / `.csv`，不读取 `.xlsb` / `.ods`；
- `.xls` 由 calamine 读取；自动化测试覆盖 `.xlsx` 与 `.csv`，仓库未附 `.xls` 样例；
- CSV 支持 UTF-8（可带 BOM）与 GB18030/GBK；不支持自定义分隔符、多字符分隔符或 UTF-16；
- 金额按 `f64` 计算并舍入到 2 位（ties-to-even，与 Python `round` 对齐），不修改源账表；
- 多币种未指定 `currency` 时仅报异常、不做跨币种抵扣；贷方超冲不生成负账龄；
- `plugin.sig` 是旧的签名包信息，`plugin.json` 的 `entry` 更新后需由维护者按发布流程重新签名；代码本身不验证或生成签名。

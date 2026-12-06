# doctor_gui 自动化测试设计

日期：2026-12-07
状态：已确认（两层范围评审通过；CLI 对等层暂缓）
关联：`docs/plans/2026-12-06-doctor-gui-design.md`

## 目标与范围

为 doctor_gui 建立可重复运行的自动化测试，覆盖两层：

1. **① jobs.rs 单元测试**：管线纯逻辑（参数装载、去重排序、复用、截断、中断、预览）。
2. **② 无头 UI 测试**：面板实体的异步接线（点击 → 线程派发 → 轮询 → 完成态）与校验反馈。

**暂缓（可选日后补）**：③ CLI 字节级对等测试（子进程跑 doctor_cli 比对产物）。
现状 doctor_core 的 extract/translate/map 无测试、doctor_cli 无测试，③ 价值高，
但本轮明确不做。

**非目标**：rfd 原生对话框交互（阻塞模态、无法自动化，仅做按钮存在性冒烟）；
真实后端（openai/hy2-mt）联调；像素级渲染比对。

## 基础设施决策

- **不拆 lib**：doctor_gui 保持纯 bin crate，测试写在各源文件的
  `#[cfg(test)] mod tests`（zed/gpui 生态惯例）。可直接测私有函数
  （`build_params`、`parse_field`、`load_reusable` 等），无需放开公共 API。
- **依赖**（`doctor_gui/Cargo.toml`）：
  - `[dev-dependencies] gpui-kit = { version = "0.12.0", features = ["test-support"] }`
    —— `cargo test` 时 feature 统一自动启用 test-support；普通构建二进制不受影响。
    gpui-kit 的 `test` 模块提供 `TestWindowExt`（按 ID click/press/input/find）、
    `ElementSnapshot`、`TestAppContextExt::wait_for`；`#[gpui_kit::test]` 宏提供
    带确定性测试时钟的 `TestAppContext`。
  - `[dev-dependencies] tempfile = "3"` —— 测试产物写独立临时目录，用例可并行。
- **异步测试机制**：面板的 `std::thread` worker 实时运行；`cx.spawn` 轮询任务
  基于 `background_executor().timer()`，在测试模式下由 `wait_for` 推进测试时钟
  （每 10ms 一拍）确定性驱动。测试内**不使用 sleep**，超时统一 5s（测试时钟）。
- **fixture**：
  - extract 用 `samples/ryu.json`（已跟踪、84KB 真实 rustdoc JSON），
    `include_bytes!("../../samples/ryu.json")` 引入，避免复制漂移。
  - translate/map 的小 units.jsonl / translations.jsonl 用 serde_json 在测试内
    内联生成（3~5 条），不提交文件。
  - 所有输出路径指向 `tempfile::TempDir`，用例间零污染。

## ① jobs.rs 单元测试清单

位置：`doctor_gui/src/jobs.rs` 尾部 `#[cfg(test)] mod tests`。

| 目标 | 用例 | 断言要点 |
|---|---|---|
| `run_extract` | ryu.json 真实解析 | units 数 > 0；两次运行顺序确定性一致 |
| `run_extract` | 同内容复制两份（不同文件名） | 按 id 去重，产物减半 |
| `run_extract` | 不存在的 json 路径 | `Err` 且消息含路径上下文 |
| `load_reusable` | ok / error / ok 三条 | 只复用两条 ok 记录 |
| `build_translator` | backend = "unknown" | `Err("unknown backend: ...")` |
| `build_translator` | backend = "mock" | 构造成功 |
| `run_translate`（mock） | 3 条内联 units | 输出全 ok；message 精确等于 CLI 格式 `translated 3, reused 0, failed 0 -> out` |
| `run_translate` | `limit = 2` | 仅翻译前 2 条 |
| `run_translate` | existing 含 ok 记录 | message 的 reused 计数正确 |
| `run_translate` | **预置 cancel = true** | message 含"已中断"；已完成记录已 flush 落盘（中断语义确定性覆盖） |
| `run_map` | 正常输入 | preview ≤ 50；message 格式 `wrote N entries -> out` |

跳过并注明：`OPENAI_API_KEY` 环境变量回落（碰进程环境、易 flaky，逻辑一行不值）。

## ② 无头 UI 测试清单

位置：各面板源文件的 `#[cfg(test)] mod tests`（harness 可抽到共享测试辅助模块）。

| # | 用例 | 操作 → 断言 |
|---|---|---|
| 1 | Extract 全流程 | `set_value` 填 ryu.json fixture + 临时 out → `click("extract-start")` → `wait_for(running==false && !lines.is_empty())` → 输出文件存在且非空。**覆盖线程派发/轮询/done 分支/notify 全链路** |
| 2 | Extract 校验 | 空字段 `click("extract-start")` → `panel.error` 精确匹配 CLI 风格消息 |
| 3 | Translate mock 全流程 | 内联 3 条 units → `click("translate-start")`（默认 mock）→ 完成断言 message 与输出记录数 |
| 4 | 高级选项开关 | `click("translate-advanced")` → `advanced_open` 翻转 |
| 5 | Map 全流程 | 先跑 translate 产物 → 填 map → `click("map-start")` → preview 非空且 ≤50 |
| 6 | 浏览按钮冒烟 | `find(浏览按钮 id)` 存在（不触发 rfd） |
| 7 |（可选）侧栏切换 | 构建 `RustDoctor` → `click(SidebarMenuItem("Translate"))` → `current_view` 切换 |

**竞态说明**：「运行中点取消」的 UI 时序断言易 flaky；中断语义已由 ① 层
预置 cancel 确定性覆盖。UI 层至多做宽松断言（点取消后终态 message 含
"已中断"或正常摘要），列为低优先级、可不做。

## 运行与工程约束

- 命令：`cargo test -p doctor_gui`（workspace `default-members` **不加**
  doctor_gui——避免根目录裸 `cargo build` 连带构建 GUI；如需裸 `cargo test`
  全覆盖，改 `Cargo.toml` 一行即可，本轮不动）。
- 既有约束不回退：`cargo clippy -p doctor_gui -- -W clippy::pedantic` 保持零警告；
  doctor_cli / doctor_core 不改。
- 测试须全部通过 mock 后端或纯本地文件操作，**绝不触碰真实网络后端**。

## 实施顺序

1. `Cargo.toml` 加 dev-dependencies（gpui-kit test-support、tempfile）。
2. ① 层：jobs.rs 单测（先跑通，无需 GUI harness）。
3. ② 层：测试辅助 harness（建窗、填值、wait_for 封装）→ 用例 1/2/3 → 4/5/6 →（可选 7）。
4. 全量 `cargo test -p doctor_gui` + pedantic clippy 复核，README 补测试命令说明。
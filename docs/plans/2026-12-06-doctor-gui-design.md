# doctor_gui 设计文档（与 doctor_cli 全量对标）

日期：2026-12-06
状态：已确认（三节评审通过；冒烟测试仅用 mock 后端）

## 目标

为 `doctor_core` 提供一个 gpui-kit GUI，功能完整对标 `doctor_cli` 的
extract / translate / map 三个命令（所有选项均可暴露），不修改 CLI 与 core。

## 架构

- 根实体 `RustDoctor`：仅持有 `current_view`、侧栏折叠状态和三个子面板实体
  （`Option<Entity<...>>`，渲染时懒创建）。无跨面板共享状态。
- 每个面板是独立实体，自持全部表单状态；每个输入框一个 `Entity<InputState>`。
- 工作流手动接力：extract → translate → map（与 CLI 一致，不做一键 run）。
- 路径字段 = 可编辑文本输入 + 「浏览」按钮（rfd 原生对话框，目录/文件两种模式）；
  rfd 取消 = 静默不回填。

## 异步与取消

- 阻塞工作跑在 `std::thread`；通过 `Arc<Mutex<Snapshot>>` 回传进度，
  前台 `cx.spawn` 任务用 `background_executor().timer()` 轮询刷新，UI 永不阻塞。
- translate 支持取消：共享 `Arc<AtomicBool>`，worker 在条目边界停止、flush 已完成
  记录，返回与 CLI 一致的 "interrupted; saved W translation records -> out"。
  （CLI 的"第二次 Ctrl+C 立即退出"语义不适用 GUI。）
- extract / map 为单发任务，无取消按钮。

## 面板表单

### Extract
- 来源模式单选：rustdoc JSON 文件 | JSON 目录（对应 `--json` / `--json-dir`，互斥）
- 输出 units.jsonl（必填）、内置文档目录 keyword_docs.rs 所在 core/src（可选，`--builtin-docs`）
- 结果行与 CLI 相同格式：`extracted N translation units -> out`

### Translate
- units / out 必填，existing 可选（仅复用 status=="ok" 记录，与 CLI 一致）
- backend 单选 mock | openai | hy2-mt；limit 可选数字
- 高级选项（Collapsible，受控开合）：prefix（默认【译】）、endpoint、model、
  api-key、temperature（0.2）、max-tokens（4096）、max-chars（6000）
- 运行中显示 Progress + `written/total` + 当前路径 + translated/reused/failed 计数，
  可取消；结束后显示 CLI 同款结果行
- api-key 留空时回落 `OPENAI_API_KEY` 环境变量（与 CLI 一致）

### Map
- translations / out 必填；生成后在面板内预览前 50 条 source→translation
  （含状态与路径），结果行 `wrote N entries -> out`

## 错误处理

- core 的 `Result<_, String>` 以错误样式 Alert 展示（带路径上下文）
- 启动前校验：路径为空、数字非法 → 阻断并提示（消息对齐 CLI，如 invalid --temperature）

## 验证

1. `cargo clippy -p doctor_gui` 零警告
2. GUI 任务函数与 CLI 在同一 rustdoc JSON 上产出字节级一致的文件
   （extract→translate mock→map，用 samples/serde_json.json）
3. 人工冒烟：仅 mock 后端（不用真实 endpoint）

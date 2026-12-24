# rustdoctor

> Rust doctor? No, rustdoc-tor

一个实验性的 Rust rustdoc 文档本地化工具。支持自动化翻译、增量更新，并与 rustdoc 配合生成文档 HTML。

已翻译的 crate 中文文档在线预览：[rustdoctor.freedev.app](https://rustdoctor.freedev.app/)

![tracing 中文文档效果](assets/tracing_doc_zh-cn.png)

*截图来自早期实验，基于 tracing 库 v0.1.44，使用 Hy-MT3-30B-A3B 翻译。*

## 工作原理

由于 Rust 的文档规则较为复杂，直接从源代码中解析哪些是需要本地化的部分相对复杂。不过，好在 rustdoc 正在支持 JSON 后端（[rust-lang/rust#76578](https://github.com/rust-lang/rust/issues/76578)），并且与用于生成文档页的  HTML 后端共享同一 clean AST。但由于暂不支持从 JSON 生成 HTML，而从 HTML 中解析需要本地化的部分也很脆弱和复杂（[rustdoc-html 测试套件 - Rust 编译器开发指南](https://rustc-dev-guide.rust-lang.org/rustdoc-internals/rustdoc-html-test-suite.html#caveats)）。所以不得不为 rustdoc 打小小的补丁，实现在 HTML 渲染前替换 AST 中的文档字符串：

```mermaid
flowchart LR
    A[rustdoc JSON] -->|extract| B[units.jsonl]
    B -->|translate| C[translations.jsonl]
    C -->|map| D[translations.map.json]
    D -->|RUSTDOCTOR_TRANSLATIONS| E[patched rustdoc]
    E --> F[中文 HTML]
```

当前，翻译只发生在文档字符串上，翻译单元的提取以及生成页面结构、代码高亮等仍由 rustdoc 完成，翻译者只需要维护我们 JSONL 格式的译文文件和最终的 map 映射文件。

## 当前状态

| 部分 | 状态 |
|---|---|
| `doctor_cli` | 可用命令：extract / translate / eval / map / check-html / run / debug / project（init/sync/translate/status/review/map） |
| `doctor_core` | 可用：提取、Markdown 保护、翻译后端、map、结构性检查、依赖 crate 翻译项目与人工审阅 |
| `doctor_gui` | ⚠️WIP：实现性可用，基于 gpui-kit 实现界面，还在开发中 |
| 翻译后端 | `openai` / `hy2-mt` 可接入本地或远程 OpenAI 兼容服务；`mock` 用于测试 |
| benchmark | ⚠️WIP：实验性可用，L0 结构 gate + chrF++ 回归信号，还在实验中 |

已知限制见[下文](#已知限制)。

## 特性

- **从 rustdoc JSON 提取**：支持单个 JSON 或目录批量提取，按 unit id 去重。
- **Markdown 保护**：代码块、inline code、链接、图片、HTML、脚注、引用定义、标题属性自动替换成占位符，翻译后再还原。
- **标题锚点保留**：翻译标题时按 rustdoc 同款规则计算原英文标题锚点并注入显式 ID；配合 patched rustdoc，`[text](#english-anchor)` 在译文页面仍能跳转（重复标题也会按 `foo`、`foo-1` 规则去重）。
- **代码块注释翻译**：只扫描 Rust 风格代码块（`rust`、`ignore`、`compile_fail`、`should_panic`、`no_run`、`test_harness`、`edition*` 或无语言标记），逐条翻译自然语言注释；不翻译代码本身、字符串字面量和非 Rust 代码块，保留注释符、缩进与 fence。
- **长文档切分**：按 UTF-8 字符边界切分，支持传入 `--max-chars` 控制单次请求大小。
- **格式校验与重试**：检查占位符是否缺失、越界或重复；块级占位符不允许重复，inline 占位符允许重复；空译文或结构损坏时自动重试一次。
- **增量翻译**：翻译时支持传入 `--existing` 复用已正常翻译的译文；中断前会保存已完成译文。
- **依赖翻译项目**：`project init/sync/translate/status/review/map` 管理 root 与依赖 crate 的增量翻译、跨版本翻译复用、共享 `manual/<crate_name>.jsonl` 人工修订和单 map 合成；支持冲突报告、`--strict` 校验与人工审阅状态机。
- **HTML 检查**：`check-html` 检查重复 id、页内/跨页锚点与缺失相对链接，支持 percent-encoded fragment 和源码行号范围，忽略 `script`/`style` 内容。
- **多种翻译后端**：`mock`、`openai`、`hy2-mt` 等，并易于拓展。

## 环境要求

- Rust 1.85 及以上。
- 如果要生成翻译后的文档 HTML，需要使用我们打了补丁的 rustdoc；如果想自行从 Rust 源码构建，还需要 Python、C++ 工具链等，具体要求以 Rust 官方 bootstrap 文档为准。
- 一个 OpenAI 兼容的翻译服务。本地推荐 llama.cpp；也可以使用远程 LLM API。

## 快速开始

### 1. 构建 CLI

在仓库根目录：

```bash
cargo build -p doctor_cli
cargo run -p doctor_cli -- --help
```

### 2. 测试是否跑通

使用 `samples/ryu.json` 小样本测试跑通（11 个翻译单元）：

```bash
cargo run -p doctor_cli -- extract --json samples/ryu.json --out out/ryu-units.jsonl
cargo run -p doctor_cli -- translate --units out/ryu-units.jsonl --out out/ryu-tr.jsonl --backend mock
cargo run -p doctor_cli -- map --translations out/ryu-tr.jsonl --out out/ryu-map.json
```

使用 `mock` 后端会在每个自然语言行前加 `【译】`，用来确认提取、切分、还原和 map 流程。

### 3. 生成 HTML 文档

生成 HTML 文档需要我们打了补丁的 rustdoc。

有两种方法获取：

1. 使用预编译产物
2. 从源码自行构建（大概需要 18 G 左右的空间）

#### 使用预编译产物

从 release 下载 [预编译的 rustdoc](https://github.com/SandmeyerX/rust/release)

```bash
$env:CARGO_BUILD_RUSTDOC='path/to/rustdoc'
$env:RUSTDOCTOR_TRANSLATIONS='out/ryu-map.json'

cargo doc --open
```

#### 从源码自行构建

```bash
git clone https://github.com/SandmeyerX/rust.git
cd rust
uv run x.py setup tools
uv run x.py build rustdoc
```

构建产物在 `build/<host>/stage2/bin/rustdoc`。

用 `run` 一条命令跑完全翻译流程：

```bash
cargo run -p doctor_cli -- run \
  --rustdoc /abs/path/to/rust/build/<host>/stage2/bin/rustdoc \
  --source /abs/path/to/ryu/src/lib.rs \
  --crate-name ryu \
  --out-dir out/ryu \
  --backend mock \
  -- --sysroot /abs/path/to/rust/build/<host>/stage2
```

如果 rustdoc 能自己找到 sysroot，可以去掉 `--` 后面的参数；带依赖的 crate 需要把 `--extern` 等参数也放在 `--` 后面。

也可以手动执行：

```bash
# 用 patched rustdoc 生成 HTML 时读取 map
export RUSTDOCTOR_TRANSLATIONS=out/ryu-map.json
/path/to/rustdoc --crate-name ryu --edition 2024 --crate-type lib /path/to/ryu/src/lib.rs -o out/ryu/html
```

当 `RUSTDOCTOR_TRANSLATIONS` 未设置、文件不存在或 JSON 解析失败时，rustdoc 会退回英文原文。

### 4. （可选）连接真实模型

以 llama.cpp 和 Hy-MT3-7B 为例：

```bash
llama-server -m Hy-MT3-7B-Q4_K_M.gguf -c 4096 --jinja --parallel 1 -ngl all -fa on -fit off --port 8080
```

速度参考：在我的 RTX 4060 8GB 设备上，7B Q4_K_M 量化模型全量 offload，翻译 tracing 库（含依赖，1150 个翻译单元）约 1.2–1.5h。

另开一个终端：

```bash
cargo run -p doctor_cli -- translate \
  --units out/ryu-units.jsonl \
  --out out/ryu-hy.jsonl \
  --backend hy2-mt \
  --endpoint http://127.0.0.1:8080/v1/chat/completions
```

对于 Hy-MT 系列的模型，建议使用 `hy2-mt` 后端，专门优化了提示词和参数设置；

对于其他模型，使用 `openai` 后端，适合通用 OpenAI 兼容接口：

```bash
export OPENAI_API_KEY=...
cargo run -p doctor_cli -- translate \
  --units out/ryu-units.jsonl \
  --out out/ryu-openai.jsonl \
  --backend openai \
  --endpoint https://api.openai.com/v1/chat/completions \
  --model your-model-name
```

支持通过环境变量设置 API Key：

```powershell
$env:OPENAI_API_KEY = "..."
```

中断后继续翻译时加上此参数来复用已翻译译文：

```bash
--existing out/ryu-hy.jsonl
```

## 依赖 crate 翻译项目

旧的文件式流程（`extract / translate / map`）适合单 crate 实验；需要同时维护 root 与依赖 crate、在版本升级时复用译文、并安全地管理人工修订时，使用 `project` 流程。项目目录通常包含 `manifest.json`、`crates/<crate_key>/{units.jsonl,auto.jsonl}`，以及按 crate 名共享的 `manual/<crate_name>.jsonl`。

### 1. 初始化与同步

```bash
cargo run -p doctor_cli -- project init \
  --manifest-path <Cargo.toml> \
  --package <package-spec> \
  --out out/my-project \
  [--deps auto|all|list|none] \
  [--dep <name[@version]>]... \
  [--features <a,b>] \
  [--target-dir out/my-project/target]
```

- 默认 `--deps auto`：通过 `Use -> paths -> external_crates` 闭包自动发现可重导出的依赖；有歧义或漏发现时用 `--deps all` 或 `--deps list --dep <name[@version]>` 兜底。
- 已有项目用 `project sync --project out/my-project` 重新解析依赖图并增量同步；`--force` 强制重新生成并提取 rustdoc JSON。
- `sync` 只更新 `manifest.json`、变化的 `units.jsonl` 和过滤后的 `auto.jsonl`，永不写入或复制 `manual/<crate_name>.jsonl`。
- 如果 shell 中还保留着用于 HTML 文档的 `RUSTDOCTOR_TRANSLATIONS`，执行 `project init/sync` 或 `run` 的 JSON 提取前请先清除，避免旧 map 污染提取出的原文。

### 2. 自动翻译与状态查看

```bash
cargo run -p doctor_cli -- project translate \
  --project out/my-project \
  --backend hy2-mt \
  --endpoint http://127.0.0.1:8080/v1/chat/completions \
  [--crate <name[@version]|crate_key>]... \
  [--force] [--limit N]

cargo run -p doctor_cli -- project status --project out/my-project [--json] [--all-crates]
```

`project translate` 默认跳过已有有效 manual 的条目，以及当前 `(item_id, source_hash)` 已有 `status=ok` 自动译文的条目；`--force` 重新生成自动译文，但仍绝不修改 manual 文件。同一次运行中相同原文只调用一次模型；失败记录会以 `status=error` 保存，下次默认重试。

### 3. 人工审阅与修订

```bash
# 列出 active / stale / obsolete / conflict / pending / error 条目（默认 --state all 并输出摘要）
cargo run -p doctor_cli -- project review list \
  --project out/my-project \
  [--crate <name[@version]|crate_key>] \
  [--state active|stale|obsolete|conflict|pending|error|all] \
  [--json]

# 写入或更新当前 unit 的人工译文；支持 --translation-file、--stdin 或 --accept-auto
cargo run -p doctor_cli -- project review set \
  --project out/my-project \
  --crate <name[@version]|crate_key> \
  --item <path-or-item_id> \
  [--kind <kind>] \
  --translation "人工修订译文" \
  [--note "审阅备注"]

# 删除当前 source_hash 的记录，或通过 --source-hash 删除指定历史版本
cargo run -p doctor_cli -- project review clear \
  --project out/my-project \
  --crate <name[@version]|crate_key> \
  --item <path-or-item_id> \
  [--kind <kind>] \
  [--source-hash sha256:...]
```

- `--item` 可以是 `item_id`，也可以是当前 units 中的 `path`。同一 path 对应多个 unit（例如 `function` 与 `method`）时必须加 `--kind`，否则报错并列出候选。
- `--translation-file` 按 UTF-8 读取文件，只去掉末尾单个换行，保留其余内容；`--stdin` 同样读取标准输入并去掉末尾单个换行。空白译文会被拒绝，输入来源必须且只能指定一个。
- `--accept-auto` 要求当前条目存在匹配 `(item_id, source_hash)` 且 `status=ok` 的自动译文，把它复制进 manual 记录以表示人工认可；自动记录为 `error` 或缺失时会报错。
- `review set/clear` 以 `(item_id, source_hash)` 为键原子写入共享的 `manual/<crate_name>.jsonl`，不同 crate 版本和 feature variant 共享同一份人工文件；`--crate` 只决定用哪个版本/variant 的当前 unit 定位记录。
- `list` 中 `pending/error` 按条目有效状态判断（manual 优先，其次 `status=ok` 的 auto）；`active/stale/obsolete/conflict` 按当前 active crate 的 units 视角分类 manual 记录。`stale` 表示 item 仍在但原文 hash 已变化，`obsolete` 表示 item 已不存在，旧记录都会保留但不会进入 map。
- manual 文件出现同 key 不同译文的冲突（`conflict`）或非法 `source_hash` 时，错误信息会给出文件、行号和修复建议。存在冲突时 `review set/clear` 会拒绝覆盖；请先按下述方式修复：删除重复行/非法记录，或把重复行改成相同译文（也可用 `review clear --source-hash` 删除历史记录后再写入新译文）。

### 4. 合成 map 并用 patched rustdoc 生成中文文档

```bash
cargo run -p doctor_cli -- project map \
  --project out/my-project \
  [--out out/my-project/translations.map.json] \
  [--strict]
```

- 省略 `--out` 时写入 `<project>/translations.map.json`。
- 只合并 active crate 中当前有效的人工/自动译文；manual 优先于 auto。
- `--strict` 在存在未解决的 auto 冲突、manual 冲突、`stale` manual 或没有有效译文的 active unit 时退出码为 1，打印错误数量、明细和修复建议，并且不覆盖已有目标 map 文件。
- map 的 key 是原文，因此相同原文共享同一译文；auto 冲突默认按 root 优先及 `(crate_key, item_id)` 确定性选择并打印警告。

把项目生成的 map 交给 patched rustdoc：

```bash
# bash
export RUSTDOCTOR_TRANSLATIONS="$PWD/out/my-project/translations.map.json"
export CARGO_BUILD_RUSTDOC="/path/to/patched/rustdoc"
cargo doc --no-deps
```

```powershell
# PowerShell
$env:RUSTDOCTOR_TRANSLATIONS = (Resolve-Path 'out/my-project/translations.map.json').Path
$env:CARGO_BUILD_RUSTDOC = 'D:\path\to\patched\rustdoc.exe'
cargo doc --no-deps
```

也可以把 `RUSTDOCTOR_TRANSLATIONS` 指向 map 后直接调用 patched rustdoc 的 CLI。生成完成后执行结构检查：

```bash
cargo run -p doctor_cli -- check-html --html target/doc
```

当前版本不提供额外的 `project render` 或 `project export` 命令；文档渲染直接由 patched rustdoc 读取 map 完成。

## CLI 命令

所有命令都通过 `cargo run -p doctor_cli -- <command>` 调用。

### extract

从 rustdoc JSON 提取翻译单元。

```bash
cargo run -p doctor_cli -- extract \
  (--json <crate.json> | --json-dir <dir>) \
  --out <units.jsonl> \
  [--builtin-docs <rust/library/core/src>]
```

- `--json`：单个 `rustdoc_types::Crate` JSON。
- `--json-dir`：读取目录下的 `*.json`（不递归），逐个提取并按 unit id 去重。
- `--builtin-docs`：解析文档的 `keywords` 和 `attributes` 部分，当提取 std 文档时应当使用该参数。

也可以手动提取（需要 nightly 工具链）：

```bash
cargo +nightly doc -Z unstable-options --output-format json --package <crate> --target-dir out/json
```

### translate

```bash
cargo run -p doctor_cli -- translate \
  --units <units.jsonl> \
  --out <translations.jsonl> \
  [--backend mock|openai|hy2-mt] \
  [--existing <translations.jsonl>] \
  [--limit N] \
  [--max-chars N] \
  [--endpoint URL] \
  [--model NAME] \
  [--api-key KEY] \
  [--temperature F] \
  [--max-tokens N] \
  [--prefix TEXT]
```

| 参数 | 默认值 | 说明 |
|---|---|---|
| `--backend` | `mock` | `mock` / `openai` / `hy2-mt` |
| `--existing` | 无 | 复用已有 `status=ok` 的译文，按 source 匹配 |
| `--limit` | 全部 | 只翻译前 N 条，便于测试 |
| `--max-chars` | `6000` | 单次请求的最大字符数；长文档超出该值自动切分 |
| `--endpoint` | `http://127.0.0.1:8080/v1/chat/completions` | OpenAI 兼容接口 |
| `--model` | `local` | `openai` 后端使用的模型名 |
| `--api-key` | `OPENAI_API_KEY` | LLM API Key，也可以使用环境变量 |
| `--temperature` | `0.2` | `openai` 后端参数 |
| `--max-tokens` | `4096` | `openai` 后端参数 |
| `--prefix` | `【译】` | `mock` 后端参数 |

### map

把译文记录转换成 rustdoc 读取的原文-译文映射：

```bash
cargo run -p doctor_cli -- map \
  --translations out/ryu-hy.jsonl \
  --out out/ryu-map.json
```

只写入 `status=ok`、`source` 非空且译文非空的记录，并按 key 排序后原子写入。map 的 key 是原文，value 是译文。

### check-html

检查 rustdoc 生成的 HTML 目录：

```bash
cargo run -p doctor_cli -- check-html --html out/ryu/html
```

- 检查重复 `id`、缺失的页内/跨页 fragment、缺失的相对链接目标。
- 支持 percent-encoded fragment、源码页行号范围（如 `#1-2`），并忽略 `script`/`style` 内的内容。
- 单 crate 直接生成 HTML 时根部通常没有 `index.html`，`help.html`/`settings.html` 中指向 `./index.html` 的返回链接会被视为可选，不报错。
- 用 `cargo rustdoc` 生成时，`--html` 应指向包含 `<crate>/` 与 `src/` 的 `target/doc`，而不是 `target/doc/<crate>`，否则源码页的 `../src/...` 链接会落到扫描根目录之外。
- 有 error 时退出码为 1，可直接用于生成文档后的验证。

使用 patched rustdoc 生成 HTML 后建议执行一次：

```bash
cargo run -p doctor_cli -- check-html --html out/ryu/html
```

### project

依赖 crate 翻译项目命令组，完整流程见[依赖 crate 翻译项目](#依赖-crate-翻译项目)：

```text
rustdoctor project <init|sync|translate|status|review|map> [options]

project init ... --manifest-path <Cargo.toml> --package <package-spec> --out <project-dir>
project sync ... --project <project-dir> [--force]
project translate ... --project <project-dir> --backend mock|openai|hy2-mt
project status ... --project <project-dir> [--json] [--all-crates]
project review list ... --project <project-dir> [--crate <spec>] [--state <state>] [--json]
project review set ... --project <project-dir> --crate <spec> --item <path-or-item_id>
  (--translation <text> | --translation-file <file> | --stdin | --accept-auto) [--note <text>]
project review clear ... --project <project-dir> --crate <spec> --item <path-or-item_id>
  [--source-hash <hash>]
project map ... --project <project-dir> [--out <map.json>] [--strict]
```

`project map` 默认输出 `<project>/translations.map.json`，可将其赋给 `RUSTDOCTOR_TRANSLATIONS` 供 patched rustdoc 使用。`project review` 是 `manual/<crate_name>.jsonl` 的推荐写入入口，支持人工校对、接受自动译文和清理历史记录。

### eval

```bash
cargo run -p doctor_cli -- eval \
  --translations out/ryu-hy.jsonl \
  [--out out/ryu-eval.json] \
  [--markdown out/ryu-eval.md]
```

有 error 时退出码为 1，可以直接作为 CI gate。warning 不影响通过。

### run

一次性执行完整流程：

```bash
cargo run -p doctor_cli -- run \
  --rustdoc <rustdoc> \
  --source <lib.rs> \
  --crate-name <name> \
  --out-dir <dir> \
  [--edition 2021] \
  [--backend mock|openai|hy2-mt] \
  [-- <额外的 rustdoc 参数>]
```

它会在 `<out-dir>` 下生成 `json/`、`units.jsonl`、`translations.jsonl`、`translations.map.json` 和 `html/`。目前固定 `--crate-type lib`，只适合库 crate；`--` 后面的参数会同时传给 JSON 和 HTML 两次 rustdoc 调用。

注意：`run` 的 JSON 提取会继承当前 shell 的 `RUSTDOCTOR_TRANSLATIONS`。如果你之前为手动 HTML 构建设置过它，先清除该变量，否则 JSON 里可能已经是旧译文。

### debug

```bash
cargo run -p doctor_cli -- debug --json samples/ryu.json --limit 3
```

打印提取出的 path、span、mask 后的文本和占位符数量，用来排查提取/保护问题。

## 翻译单元与文件格式

`extract` 输出 JSONL，每行为一个翻译单元：

```json
{"id":"8e84b460a6c4963f","path":"<ryu::buffer::Buffer as From<T>>::from","kind":"function","signature":"fn from(t: T) -> T","source":"Returns the argument unchanged.","span":"...:790:5","crate_name":"ryu","crate_version":"1.0.23"}
...
```

每个翻译单元包含了待译原文以及翻译可能需要的上下文信息。

`translate` 输出 JSONL，每行为一条翻译记录：

```json
{"id":"8e84b460a6c4963f","path":"...","kind":"function","source":"Returns the argument unchanged.","translation":"返回参数本身。","status":"ok"}
...
```

失败记录会将 `translation` 设为待译原文，并将 `status` 设为 `error`。

如果不想使用模型自动翻译，也可以直接编辑 `translations.jsonl` 里的 `translation` 字段手动翻译。

`map` 输出原文-译文的映射：

```json
{
  "Returns the argument unchanged.": "返回参数本身。",
  ...
}
```

## Benchmark v0

注意：该部分代码由 LLM 生成，未经过人类的审查。

`bench/v0` 是一个 **回归 gate + 相似度检查**：

- `doctor_cli eval` 做 L0 硬约束检查：代码块、链接 URL、引用定义、inline code、标题层级、块级骨架、表格形状、占位符泄漏等；任何 error 都会让该 unit 失败。
- `bench/scripts/chrf.py` 计算 chrF++，对比 30B 模型生成的 silver reference。

当前快照（tracing 库，2026-12-04）：

| 系统 | core L0 | challenge L0 | chrF++ vs silver |
|---|---:|---:|---:|
| 30B（silver） | 30/30 | 0/5 | 100（按定义） |
| 7B | 30/30 | 0/5 | 91.40 [88.01, 93.14] |

```bash
# 结构 gate
cargo run -p doctor_cli -- eval \
  --translations out/smoke_7b.jsonl \
  --out out/eval_smoke_7b.json \
  --markdown out/eval_smoke_7b.md

# chrF++ vs silver
uv run bench/scripts/chrf.py \
  --hyp out/smoke_7b.jsonl \
  --ref bench/v0/silver_refs.jsonl \
  --out out/chrf_smoke_7b.json \
  --bootstrap 10000
```

详见 [bench/v0/README.md](bench/v0/README.md) 和 [benchmark v0 设计](docs/plans/2026-12-04-translation-benchmark-v0-design.md)。

## 已知限制

- **GUI 还不成熟**：`doctor_gui` 目前正在开发中。
- **对原文部分的提取仍不完整**：主要来自 `alloc` 的 primitive inherent impl（`to_vec`、`sort`、`flatten` 等）和 `std::io::Error`、`Option`/`Result` 等 re-export/inline 后的文档片段差异。
- **代码块注释仅覆盖 Rust 代码块**：非 Rust 代码块、字符串字面量、代码本身均保持原文；注释翻译依赖模型保持单行/块注释结构，结构异常时会保留原注释。
- **标题锚点需要 patched rustdoc**：医生工具会为无显式 id 的标题注入原英文锚点 `{#slug}`；未打补丁的 rustdoc 不启用 `ENABLE_HEADING_ATTRIBUTES` 时会把 `{#slug}` 当作普通文本显示。
- **重导出的外部项需要单独提取依赖文档**：rustdoc JSON 的 `index` 只包含当前 crate 的 item；像 `argon2` 重导出的 `password_hash::{PasswordHasher, PasswordVerifier, CustomizedPasswordHasher}` 与 `phc::PasswordHash`，需要为定义它们的依赖 crate 生成 rustdoc JSON（feature 与目标 crate 保持一致），`extract` 后把翻译合并进同一个 map，否则这些页面会保持英文。
- **搜索功能仍是英文**：搜索索引没有本地化，不能搜索其他语言。
- **benchmark 暂未可用**：如果你熟悉如何为翻译质量构建 benchmark，我们非常乐意接受你的 PR！

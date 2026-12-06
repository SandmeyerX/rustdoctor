# rustdoctor

> Rust doctor? No, rustdoc-tor

一个实验性的 rustdoc 文档本地化工具。它从 rustdoc JSON 提取文档文本，保留 Markdown 结构后交给翻译引擎，再把“原文 → 译文”映射注入打过补丁的 rustdoc，生成中文 HTML。

项目目前是个人原型：CLI 能跑通 ryu、serde_json、tracing 和 std 的流程；GUI 只有界面骨架；真实模型的译文覆盖还不完整。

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
| `doctor_cli` | 可用命令：extract / translate / eval / map / run / debug |
| `doctor_core` | 可用：提取、Markdown 保护、翻译后端、map、L0 检查 |
| `doctor_gui` | ⚠️WIP：基于 gpui-kit 实现界面，还在开发中，不能实际使用 |
| 翻译后端 | `openai` / `hy2-mt` 可接入本地或远程 OpenAI 兼容服务；`mock` 用于测试 |
| benchmark | ⚠️WIP：L0 结构 gate + chrF++ 回归信号，还在实验中，不能实际使用 |

已知限制见[下文](#已知限制)。

## 特性

- **从 rustdoc JSON 提取**：支持单个 JSON 或目录批量提取，按 unit id 去重。
- **keyword / attribute 文档**：rustdoc JSON 不包含 `keyword_docs.rs` / `attribute_docs.rs`，`extract --builtin-docs` 会直接解析这两个源文件；std 当前可多提取 62 条。
- **Markdown 保护**：代码块、inline code、链接、图片、HTML、脚注、裸 URL、引用定义、标题属性会被替换成占位符，翻译后再还原。
- **长文档切分**：按 UTF-8 字符边界切分，避免切开占位符；支持传入 `--max-chars` 控制单次请求大小。
- **格式校验与重试**：检查占位符是否缺失、越界或重复；块级占位符不允许重复，inline 占位符允许重复；当格式损坏时自动重试一次。
- **增量翻译**：翻译时支持传入 `--existing` 复用已正常翻译的译文。
- **多种翻译后端**：`mock`、`openai`、`hy2-mt` 等，欢迎拓展。

## 环境要求

- Rust 1.85 及以上。
- 如果要生成翻译后的 std HTML，需要能构建 Rust 源码的 patched rustdoc：Python 3、`uv`、C++ 工具链等，具体要求以 Rust 官方 bootstrap 文档为准。
- 一个 OpenAI 兼容的翻译服务。本地推荐 llama.cpp 的 `llama-server`；也可以接远程 API。

## 快速开始

### 1. 构建 CLI

在仓库根目录：

```bash
cargo build -p doctor_cli
cargo run -p doctor_cli -- --help
```

### 2. 用 mock 跑通 ryu

`samples/ryu.json` 是仓库里自带的小样本（11 个翻译单元）：

```bash
cargo run -p doctor_cli -- extract --json samples/ryu.json --out out/ryu-units.jsonl
cargo run -p doctor_cli -- translate --units out/ryu-units.jsonl --out out/ryu-tr.jsonl --backend mock
cargo run -p doctor_cli -- map --translations out/ryu-tr.jsonl --out out/ryu-map.json
```

使用 `mock` 后端会在每个自然语言行前加 `【译】`，用来确认提取、切分、还原和 map 流程。

### 3. 连接真实模型

以 llama.cpp 和 Hy-MT3-7B 为例：

```bash
llama-server -m Hy-MT3-7B-Q4_K_M.gguf -c 4096 --jinja --parallel 1 -ngl all -fa on -fit off --port 8080
```

速度参考：在我的 RTX 4060 8GB 设备上，7B Q4_K_M 模型全量 offload，翻译 tracing 库（含依赖，1150 个翻译单元）约 1.2–1.5h。

另开一个终端：

```bash
cargo run -p doctor_cli -- translate \
  --units out/ryu-units.jsonl \
  --out out/ryu-hy.jsonl \
  --backend hy2-mt \
  --endpoint http://127.0.0.1:8080/v1/chat/completions
```

`hy2-mt` 使用为 Hy-MT2/Hy-MT3 调整过的单条 user prompt；`openai` 使用 system + user prompt，适合通用 OpenAI 兼容接口：

```bash
export OPENAI_API_KEY=...
cargo run -p doctor_cli -- translate \
  --units out/ryu-units.jsonl \
  --out out/ryu-openai.jsonl \
  --backend openai \
  --endpoint https://api.openai.com/v1/chat/completions \
  --model your-model-name
```

PowerShell 设置环境变量：

```powershell
$env:OPENAI_API_KEY = "..."
```

中断后继续翻译时加上：

```bash
--existing out/ryu-hy.jsonl
```

### 4. 生成 HTML

需要 patched rustdoc。它维护在单独的 fork 中：

```bash
git clone https://github.com/SandmeyerX/rust.git
cd rust
uv run x.py setup tools
uv run x.py build rustdoc
```

在 `rust/` 目录下，产物是 `build/<host>/stage2/bin/rustdoc`（Windows 为 `rustdoc.exe`）；从外层仓库根目录看是 `rust/build/<host>/stage2/bin/rustdoc`。

用 `run` 一条命令跑完 JSON → extract → translate → map → HTML：

```bash
cargo run -p doctor_cli -- run \
  --rustdoc /abs/path/to/rust/build/<host>/stage2/bin/rustdoc \
  --source /abs/path/to/ryu/src/lib.rs \
  --crate-name ryu \
  --out-dir out/ryu \
  --backend mock \
  -- --sysroot /abs/path/to/rust/build/<host>/stage2
```

打开 `out/ryu/html/ryu/index.html`。把 `--backend mock` 换成 `hy2-mt` 就是真实翻译。

如果 rustdoc 能自己找到 sysroot，可以去掉 `--` 后面的参数；带依赖的 crate 需要把 `--extern` 等参数也放在 `--` 后面。

也可以手动执行：

```bash
# 用 patched rustdoc 生成 HTML 时读取 map
export RUSTDOCTOR_TRANSLATIONS=/abs/path/to/out/ryu-map.json
/path/to/rustdoc --crate-name ryu --edition 2021 --crate-type lib /path/to/ryu/src/lib.rs -o out/ryu/html
```

如果用的是 stage2 的 rustdoc，和上面一样补 `--sysroot`。

`RUSTDOCTOR_TRANSLATIONS` 未设置、文件读不到或 JSON 解析失败时，rustdoc 会退回英文原文，不会中断文档构建。

## CLI 命令

所有命令都通过 `cargo run -p doctor_cli -- <command>` 调用。`--help` 目前没有列出全部参数，以下表为准。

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
- `--builtin-docs`：解析 `keyword_docs.rs` 和 `attribute_docs.rs`，补上 JSON 后端丢弃的 keyword/attribute 文档。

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
| `--limit` | 全部 | 只翻译前 N 条，便于试跑 |
| `--max-chars` | `6000` | 单次请求的最大字符数；长文档会切分 |
| `--endpoint` | `http://127.0.0.1:8080/v1/chat/completions` | OpenAI 兼容接口 |
| `--model` | `local` | `openai` 后端使用的模型名 |
| `--api-key` | `OPENAI_API_KEY` | 也可以直接用环境变量 |
| `--temperature` | `0.2` | `openai` 后端 |
| `--max-tokens` | `4096` | `openai` 后端 |
| `--prefix` | `【译】` | `mock` 后端 |

### map

把译文记录转换成 rustdoc 读取的 map：

```bash
cargo run -p doctor_cli -- map \
  --translations out/ryu-hy.jsonl \
  --out out/ryu-map.json
```

只写入 `status=ok` 且 `source` 非空的记录。map 的 key 是原文，value 是译文。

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

## std 文档流程

### 1. 准备 Crate JSON

`extract` 需要的是 `rustdoc_types::Crate` JSON。注意：`x.py doc --json library` 生成的 `rust/build/<host>/json-doc/*.json` 是搜索索引（`CrateInfo`），不是 Crate JSON，不能直接传给 `extract`。

`extract --json-dir` 的输入应该是下面这种以 `{"root":...` 开头的文件：

```text
samples/std/alloc.json
samples/std/core.json
samples/std/proc_macro.json
samples/std/std_detect.json
samples/std/std.json
samples/std/test.json
```

这 6 个文件约 130 MB，默认不提交（`samples/` 在 `.gitignore` 中；`samples/ryu.json` 和 `samples/serde_json.json` 是已跟踪的早期样本）。如果你本地有，直接使用；没有的话，先用 `samples/ryu.json` 跑通流程，或按 Rust bootstrap 的方式生成。

单个第三方 crate 可以用：

```bash
cargo +nightly doc -Z unstable-options --output-format json --package <crate> --target-dir out/json
```

产物在 `out/json/doc/<crate>.json`。

std 的 `core` 也可以直接用 patched rustdoc 生成：

```bash
rustdoc --edition 2024 --crate-name core --crate-type lib \
  --output-format json -Z unstable-options \
  --document-private-items --document-hidden-items \
  --sysroot /abs/path/to/rust/build/<host>/stage2 \
  /abs/path/to/rust/library/core/src/lib.rs -o out/std-json
```

`alloc`、`std` 等还依赖其他 std crate 和 cfg 参数，当前没有一键生成脚本；最稳妥的是复用已经生成好的 `samples/std`。

### 2. 提取

```bash
cargo run -p doctor_cli -- extract \
  --json-dir samples/std \
  --builtin-docs rust/library/core/src \
  --out out/std-units.jsonl
```

当前样本的结果：

```text
merged 6 JSON files, 33991 unique units
extracted 34053 translation units (62 builtin docs) -> out/std-units.jsonl
```

`--builtin-docs` 指向 patched Rust 仓库的 `library/core/src`；如果只翻译普通 crate，可以省略。

### 3. 翻译

```bash
cargo run -p doctor_cli -- translate \
  --units out/std-units.jsonl \
  --out out/std-tr.jsonl \
  --backend hy2-mt \
  --max-chars 6000
```

第一次不要加 `--existing`；中断后重跑时再加 `--existing out/std-tr.jsonl`。

### 4. 生成 map

```bash
cargo run -p doctor_cli -- map \
  --translations out/std-tr.jsonl \
  --out out/std-map.json
```

### 5. 构建 HTML

在 patched Rust 仓库中：

```bash
export RUSTDOCTOR_TRANSLATIONS=/abs/path/to/out/std-map.json
uv run x.py doc library
```

PowerShell：

```powershell
$env:RUSTDOCTOR_TRANSLATIONS = "D:\path\to\rustdoctor\out\std-map.json"
uv run x.py doc library
```

如果 bootstrap 没有自动使用 stage2 的 rustdoc，在 `bootstrap.toml` 中加上：

```toml
[build]
# Windows 示例；其他平台换成 build/<host>/stage2/bin/rustdoc
rustdoc = "build/x86_64-pc-windows-msvc/stage2/bin/rustdoc"
```

产物在 `build/<host>/doc/std/index.html`（从外层仓库根目录看是 `rust/build/<host>/doc/std/index.html`）。`x.py doc library` 会启动多个 rustdoc 进程，每个进程都会读取同一个 map。

调试 map 加载和 miss：

```bash
export RUSTDOCTOR_DEBUG=1
uv run x.py doc library
```

`RUSTDOCTOR_DEBUG` 只影响 `loaded` / `miss` 等调试日志；设为 `0` 或不设置时这些日志不会打印。map 读取或解析失败时仍会输出错误信息，并退回英文原文。miss 在每个 rustdoc 进程内按 source 去重。

## Markdown 保护

模型很容易翻译代码、URL 或把链接拆坏，所以翻译前先把这些内容替换成占位符：

| 内容 | 处理 |
|---|---|
| fenced / indented code block、HTML block | 整体替换为块级占位符 |
| inline code、行内 HTML、数学、脚注引用 | 行内占位符 |
| 链接、图片 | 整个链接/图片替换，URL 不进入翻译 |
| 裸 URL | 单独保护 |
| 引用定义 `[label]: url` | 单独保护 |
| 标题属性 `{#id}` | 单独保护 |

翻译模型看到的是 `⟦RD0⟧` 这样的 token。还原时：

- 块级占位符必须出现且只能出现一次，否则报错；
- 非块级占位符允许重复（中文里“返回该 `Ident`”会自然重复名词）；
- 占位符缺失、越界、格式损坏时重试一次；
- 还原后仍残留 `⟦` / `【RD` 会被 `eval` 判为 `placeholder_leak`。

这也是 `eval` 的检查重点：**结构错误一票否决，语言质量用 warning/相似度指标单独看**。

## 翻译单元与文件格式

`extract` 输出 JSONL，每行一个 unit：

```json
{"id":"8e84b460a6c4963f","path":"<ryu::buffer::Buffer as From<T>>::from","kind":"function","signature":"fn from(t: T) -> T","source":"Returns the argument unchanged.","span":"...:790:5","crate_name":"ryu","crate_version":"1.0.23"}
```

`translate` 输出 JSONL，每行一条记录：

```json
{"id":"8e84b460a6c4963f","path":"...","kind":"function","source":"Returns the argument unchanged.","translation":"返回参数本身。","status":"ok"}
```

失败记录会保留原文并把 `status` 设为 `error`；`map` 会跳过它们。如果不想用模型，也可以直接编辑 `translations.jsonl` 里的 `translation` 字段（保持 `status` 为 `ok`），再跑 `map`。

`map` 输出：

```json
{
  "Returns the argument unchanged.": "返回参数本身。"
}
```

## Benchmark v0

`bench/v0` 是一个 **回归 gate + 相似度检查**，不是翻译质量排行榜：

- `doctor_cli eval` 做 L0 硬约束检查：代码块、链接 URL、引用定义、inline code、标题层级、块级骨架、表格形状、占位符泄漏等；任何 error 都会让该 unit 失败。
- `bench/scripts/chrf.py` 计算 chrF++，对比 30B 模型生成的 silver reference。

当前快照（tracing，2026-12-04）：

| 系统 | core L0 | challenge L0 | chrF++ vs silver |
|---|---:|---:|---:|
| 30B（silver） | 30/30 | 0/5 | 100（按定义） |
| 7B | 30/30 | 0/5 | 91.40 [88.01, 93.14] |

challenge 集是 5 条故意保留的已知失败样本，用来让 gate 对这类结构错误保持敏感；它们不计入 chrF。

7B 和 30B 在 5 条 challenge 上失败的是同样的结构检查，说明问题在管线而不是模型：列表/缩进中的围栏代码块丢失前导缩进，多行引用定义被插入空行。silver 是模型输出，不是人工 gold；n=30 也不足以做显著性结论。v1 需要冻结测试集、人工 gold、COMET 和按页面 cluster bootstrap。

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

## 项目结构

```text
.
├── doctor_cli/          # CLI 入口：extract / translate / eval / map / run / debug
├── doctor_core/         # 提取、Markdown 保护、翻译后端、map、bench
├── doctor_gui/          # gpui-kit 界面骨架（未完成）
├── bench/v0/            # benchmark v0 的 smoke set、silver refs 和脚本
├── docs/plans/          # 设计文档
├── samples/             # ryu / serde_json 样本；std JSON 默认不提交
├── assets/              # 截图
├── README.md            # 本文件
└── README_dev.md        # 开发日志、实验记录和踩坑
```

patched rustdoc 不在本仓库中，单独维护在 [SandmeyerX/rust](https://github.com/SandmeyerX/rust)。

## 已知限制

- **GUI 未实现**：`doctor_gui` 目前正在开发中。
- **真实译文不完整**：当前验证主要用 mock map；真实 Hy-MT map 只覆盖了一部分 unit，std 页面还没有完整的中文版本。
- **std JSON 有坑**：`x.py doc --json library` 的 `json-doc` 是搜索索引，不是 `extract` 需要的 Crate JSON；`samples/std` 默认不提交。
- **仍有约 45 个唯一 source miss**：主要来自 `alloc` 的 primitive inherent impl（`to_vec`、`sort`、`flatten` 等）和 `std::io::Error`、`Option`/`Result` 等 re-export/inline 后的文档片段差异。
- **标题链接 anchor 未处理**：翻译标题后，`[text](#english-anchor)` 仍然指向英文 anchor，会跳转失败。
- **链接文字整体保护**：当前 `[text](url)` 的 `text` 也会被当成链接整体保护，不进入翻译；只有正文里的自然语言会被翻译。
- **搜索仍是英文**：译文只影响文档内容，搜索索引没有本地化，不能搜索中文。
- **没有 release**：需要自己构建 CLI 和 patched rustdoc；`doctor_cli --help` 也还没有同步全部参数。
- **benchmark 暂未可用**：如果你熟悉如何为翻译质量构建 benchmark，我们非常乐意接受你的 PR！

## 开发与致谢

- patched rustdoc：在 [SandmeyerX/rust](https://github.com/SandmeyerX/rust) 的 `src/librustdoc/rustdoctor.rs`、`clean/types.rs`、`core.rs` 等文件中接入 map 加载与文档替换。
- 翻译模型：Hy-MT2 / Hy-MT3（[Hy-MT2 仓库](https://github.com/Tencent-Hunyuan/Hy-MT2)），本地推理使用 llama.cpp。
- 测试样本：ryu、serde_json、tracing 和 Rust std。
- rustdoc JSON 相关背景：[unstable features](https://doc.rust-lang.org/rustdoc/unstable-features.html#json)、[rust-lang/rust#76578](https://github.com/rust-lang/rust/issues/76578)、[localization 讨论](https://internals.rust-lang.org/t/pre-rfc-localization-for-rustdoc/3190/)。
- 部分 crate 的中文文档预览：[rustdoctor.freedev.app](https://rustdoctor.freedev.app/)。

## 许可证

仓库目前没有 `LICENSE` 文件，许可证待定。在许可证确定前，如果你希望复用代码，请先联系作者。

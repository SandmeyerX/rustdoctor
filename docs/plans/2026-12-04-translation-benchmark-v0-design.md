# 翻译质量 benchmark v0 设计

日期：2026-12-04
状态：已实现（v0）

## 1. 目标与边界

v0 回答两个问题：

1. **结构有没有坏？** 译文是否仍然能被 rustdoc 正确渲染，代码、链接、占位符是否完整。
2. **和基线有多像？** 用 chrF++ 对比 silver reference，作为回归信号。

v0 **不回答**“哪个译文更像人写的”。silver reference 是 30B 模型的输出，
不是人工 gold；chrF 只能说明“与基线接近/偏离”，不能单独作为质量提升的证据。
绝对质量判断留给 v1 的人工 gold + COMET，和 v2 的 MQM。

v0 是 **pass/fail gate + 回归指标**，不是 leaderboard。

## 2. 为什么先做硬约束

翻译模型换版本、改 prompt、改 unmask 逻辑时，最常见的回归不是“句子变差”，
而是“代码块丢了”“链接 URL 被翻译了”“`⟦RD3⟧` 泄漏到最终 HTML”。
这类错误会让页面直接坏掉，但 BLEU/chrF 只会掉一点点，容易被平均分掩盖。
因此 L0 必须是一票否决：**只要有一条 error，该单元即失败**。

检查对象是 `md::unmask` 之后的**最终译文 vs 源文**，不是 masked 文本。
unmask 已经把代码块、链接、inline code 还原，所以：

- 不能检查 `⟦RDn⟧` 是否还在（正常情况下已经不在）；
- 要检查 `⟦RD` / `【RD` 是否泄漏（说明 unmask 漏了或模型伪造了占位符）。

## 3. L0 检查项

### 3.1 error（结构损坏，必须为 0）

| check | 判据 | 说明 |
|---|---|---|
| `translation_status` | 记录 `status == "ok"` | 失败/跳过的单元直接判失败 |
| `empty_translation` | 源文非空时译文非空 | 防空输出 |
| `placeholder_leak` | 译文不含 `⟦`、`⟧`、`【RD` | unmask 后不应再有占位符 |
| `code_block` | `(lang, content)` 序列逐字节一致 | 代码块内容不翻译 |
| `link_url` | link/image 的 `dest_url` 序列一致 | URL 不翻译 |
| `refdef` | `[label]: dest` 多重集一致 | 引用定义不翻译 |
| `inline_code` | 源文每个 inline code 在译文中至少出现一次 | 允许重复（中文常重复名词），不允许丢失 |
| `heading` | 标题层级序列一致 | 标题文字可翻译，层级不可变 |
| `block_skeleton` | 块级标签序列一致 | paragraph 除外，见 warning |
| `table_shape` | 每张表的行数、最大列数一致 | 表格结构不可变 |

说明：

- **inline code 用子多重集而不是严格相等**：`md::unmask` 明确允许非块级占位符重复，
  因为“返回该 `Ident`”在中文里会自然重复。多出来的 inline code 记为 warning
  （`inline_code_extra`），不判 error。
- **block skeleton 排除 paragraph**：中英文断句习惯不同，段落合并/拆分是
  可接受的编辑行为，记为 warning；列表、引用、代码块、表格、标题的顺序不能变。
- **refdef 排除 footnote**：`[^1]: 文本` 的文本需要翻译，不属于“引用定义”。

### 3.2 warning（需要人工看一眼，不判失败）

| check | 判据 |
|---|---|
| `paragraph_count` | 段落数不同 |
| `length_ratio` | 译文字符数 / 源文字符数 不在 `[0.2, 3.0]` |
| `untranslated` | 源文 prose ≥ 30 个 ASCII 字母，译文 prose 没有任何 CJK 字符 |
| `inline_code_extra` | 译文出现了源文没有的 inline code 字符串 |

`length_ratio` 只统计非空白字符，避免缩进/换行干扰。en→zh 通常 < 1，
但代码多的单元可能接近 1，所以阈值放得很宽。

### 3.3 每单元指标

即使没有 warning，也记录：

- `source_chars` / `translation_chars`：非空白字符数
- `length_ratio`
- `prose_cjk_ratio`：译文 prose 中 CJK 字符 / (CJK + ASCII 字母)
- `prose_ascii_letters`：译文 prose 中 ASCII 字母数（用于判断“没翻译”）

这些是诊断量，不参与 pass/fail。

## 4. 数据流

```
samples/units/<crate>.jsonl        # Unit: id/path/kind/source/...
        │
        ├── translate --backend ... ──> translations.jsonl
        │                                   │
        │                                   ▼
        │                          doctor_cli eval
        │                                   │
        │                    ┌──────────────┴──────────────┐
        │                    ▼                             ▼
        │             eval-report.json              stdout summary
        │                    │
        ▼                    ▼
bench/v0/silver_refs.jsonl   bench/scripts/chrf.py
（30B 输出，仅 silver）        （chrF++ / BLEU）
```

`eval` 只依赖 `translations.jsonl` 里的 `source` 和 `translation`，不依赖 units 文件，
因此可以对任意 backend 的输出跑同一套检查。

## 5. 输出 schema

`eval-report.json`：

```json
{
  "schema_version": 1,
  "translations": "samples/tr/tracing.json",
  "summary": {
    "units": 30,
    "ok": 30,
    "passed": 28,
    "failed": 2,
    "pass_rate": 0.9333,
    "error_counts": { "code_block": 1, "link_url": 1 },
    "warning_counts": { "length_ratio": 3 }
  },
  "units": [
    {
      "id": "...",
      "path": "tracing::span::Span::enter",
      "kind": "method",
      "status": "ok",
      "passed": false,
      "findings": [
        { "check": "code_block", "severity": "error", "message": "..." }
      ],
      "source_chars": 123,
      "translation_chars": 88,
      "length_ratio": 0.715,
      "prose_cjk_ratio": 0.92,
      "prose_ascii_letters": 7
    }
  ]
}
```

`pass_rate = passed / units`（包含 status 失败的单元）。
退出码：有 error 时为 1，否则为 0，便于 CI 直接当 gate 用。

## 6. smoke set（30 core + 5 challenge）

从 `samples/units/tracing.jsonl` 分层抽样，覆盖：

- 纯段落 / 长段落
- 含 inline code
- 含代码块（含末尾代码块）
- 含链接、图片、引用定义
- 含标题、列表、表格
- module / struct / function / method / trait 等不同 kind
- 短（< 100 字符）和长（> 2000 字符）

**core 30 条**：30B 译文 `status == "ok"` 且通过 L0 的单元，按 Markdown 特征和
rustdoc kind 做确定性分层覆盖。这些单元用于回归对比和 chrF。

**challenge 5 条**：30B 译文 `status == "ok"` 但 L0 失败的单元（当前正好 5 条：
4 条代码块围栏缩进、1 条多行引用定义被空行截断）。它们只用于结构 gate，
silver reference 标记 `reference_ok=false`，chrF 自动跳过。这样 gate 对已知
失败模式保持敏感，又不会把坏 reference 算进相似度。

选样脚本：`bench/v0/build_smoke.py`；manifest 记录源文件 hash、seed、unit id、
选择理由和 feature/kind 计数。

**注意**：smoke set 是 dev set，不是 test set。调 prompt 会过拟合它。
v1 才建冻结的 400 条 test set。

## 7. chrF++ 脚本

`bench/scripts/chrf.py`（PEP 723，`uv run` 自动装依赖）：

- 输入：`--hyp translations.jsonl`、`--ref silver_refs.jsonl`
- 按 `id` 对齐；报告 corpus-level 和 segment-level chrF++
- `reference_ok=false` 的单元自动跳过（challenge 集）
- chrF++ 参数固定：`char_order=6, word_order=2, beta=2`
- 同时报告 SacreBLEU signature 和 zh BLEU（仅参考）
- **必须打印 `reference: silver-30b (NOT human gold)`**
- 可选 `bootstrap`：按 unit 重采样 10,000 次给 95% CI（v0 先做简单 percentile）

不使用 BLEU 做决策：文献明确指出 BLEU 不适合跨 tokenizer 比较、不适合作为
单文本质量判断（Post 2018; Reiter 2018; Mathur et al. 2020）。

## 8. 复现命令

```bash
# 1. 生成 smoke set（脚本见 bench/v0/build_smoke.py）
uv run bench/v0/build_smoke.py

# 2. 翻译
cargo run -p doctor_cli -- translate \
  --units bench/v0/smoke_units.jsonl \
  --out out/smoke_7b.jsonl --backend openai --model ...

# 3. 结构检查
cargo run -p doctor_cli -- eval \
  --translations out/smoke_7b.jsonl \
  --out out/eval_7b.json \
  --markdown out/eval_7b.md

# 4. chrF++
uv run bench/scripts/chrf.py \
  --hyp out/smoke_7b.jsonl \
  --ref bench/v0/silver_refs.jsonl
```

## 9. 已知局限

1. silver reference 是模型输出，chrF 高只代表“像 30B”，不代表“对”。
2. L0 只检查可机械判定的结构，不检查术语一致性、语气、漏译、错译。
3. 30 条 core + 5 条 challenge 样本量太小，不能做显著性检验；只能发现明显回归（如通过率从 100% 掉到 90%）。
4. Markdown 解析器对不规范输入的容忍度与 rustdoc 的渲染器不完全一致。
5. 单元之间不独立（同一页面共享上下文），v1 的 bootstrap 必须按页面 cluster。
6. challenge 集是“已知失败模式”定向采样，不是随机样本；不能用它估计总体失败率。

## 10. 参考文献

- Freitag et al. 2021, *Experts, Errors, and Context* (MQM)：https://aclanthology.org/2021.tacl-1.87/
- Kocmi & Federmann 2023, *GEMBA-MQM*：https://aclanthology.org/2023.wmt-1.64/
- Rei et al. 2020, *COMET*：https://aclanthology.org/2020.emnlp-main.213/
- Rei et al. 2022, *COMETKiwi*：https://aclanthology.org/2022.wmt-1.60/
- Guerreiro et al. 2024, *xCOMET*：https://aclanthology.org/2024.tacl-1.54/
- Juraska et al. 2024, *MetricX-24*：https://aclanthology.org/2024.wmt-1.35/
- Kocmi et al. 2024, *WMT24 Findings*：https://aclanthology.org/2024.wmt-1.1/
- WMT25 Metrics Findings：https://aclanthology.org/2025.wmt-1.24/
- Post 2018, *A Call for Clarity in Reporting BLEU Scores*：https://aclanthology.org/W18-6319/
- Reiter 2018, *A Structured Review of the Validity of BLEU*：https://aclanthology.org/J18-3002/
- Mathur et al. 2020, *Tangled up in BLEU*：https://aclanthology.org/2020.acl-main.448/
- Koehn 2004, *Statistical Significance Tests for MT Evaluation*：https://aclanthology.org/W04-3250/
- Dror et al. 2018, *The Hitchhiker's Guide to Testing Statistical Significance in NLP*：https://aclanthology.org/P18-1128/

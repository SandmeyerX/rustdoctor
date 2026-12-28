# 依赖文档翻译项目设计

日期：2026-12-21
状态：阶段 0–5 已实现（阶段 0–4：`project init/sync/status/translate/map/review`、auto 重导出发现、增量 diff、跨版本复用、状态统计、多 crate 翻译与单 map 合成、人工审阅/共享 manual/冲突详情与 `--strict` 收尾；阶段 5：归档仓库、catalog、多 root 共享 store、crates.io 源码获取与 lock 固定、`archive` CLI、站点构建、`check-html --base-path` 与 GitHub Actions 模板）

## 1. 目标与边界

目标是把当前针对单个 rustdoc JSON 的流程，扩展成以**目标 crate + 选定依赖 crate**为范围的项目流程，并支持把它部署成持续更新的 GitHub 归档站点：

- 能按 `none / auto / all / 显式列表` 选择需要翻译文档的 crate。
- 依赖文档按 crate 分开提取、存储和修订，但最终仍只生成一个 `source -> translation` map，运行时仍只使用 `RUSTDOCTOR_TRANSLATIONS`。
- 库版本、feature 或文档变化后可以增量更新：未变化的条目复用已有自动译文，变化的条目重新翻译，人工修订不被覆盖。
- 人工修订与自动译文分开存放；人工修订按 crate 共享、通过 `source_hash` 绑定到具体原文版本，过期后明确显示为 stale。
- 保持现有 `extract / translate / eval / map / run` 单文件流程兼容，不要求已用这些命令生成的旧文件迁移。
- 新仓库可以通过 GitHub Actions 定时发现上游版本、增量同步、调用翻译、校验、commit，并发布到 GitHub Pages（见第 15 节）。

明确不在首版范围内：

- 不修改 patched rustdoc 的 map 格式，不在 map key 中加入 crate/path 上下文。
- 不做 GUI、不做 SQLite。
- `project` 基础命令一次处理一个 root crate；多 root 归档由 catalog/archive 层编排（见第 15 节），不混入单项目同步核心。
- 不尝试自动识别“函数改名/移动”这类语义等价；首版只按 `(crate, path, kind)` 匹配条目。
- `project` 命令本身不生成最终 HTML；归档层用独立的 site build 步骤调用 patched rustdoc 并发布 GitHub Pages（见第 15 节）。

## 2. 现状结论

调研当前实现和 `out/argon2-latest/` 产物后，约束如下：

1. `doctor_core::extract::extract` 只遍历 rustdoc JSON 的 `index`，收集有 `docs` 的当前 crate item。依赖 crate 的 item 不在目标 crate 的 `index` 中，`paths` / `external_crates` 只有路径和引用信息，没有文档正文。
2. 目标 crate 的 `index` 中，`ItemEnum::Use` 的 `id` 若能在 `paths` 中找到且 `paths[id].crate_id != 0`，就指向外部 crate 的重导出目标。例如 argon2 能由此发现 `password_hash` 和 `phc`，而不是 `external_crates` 中的全部 17 个 crate。
3. 依赖 crate 必须使用与目标 crate 相同的解析版本和 feature 生成 rustdoc JSON，否则提取出的文档可能与目标 crate 实际重导出的版本/feature 不一致。
4. 当前 `Unit.id = stable_id([path, kind, source])` 依赖原文；原文一变 ID 就变，不能用作跨版本条目身份。
5. 当前 `TranslationRecord` 只有 `id / path / kind / source / translation / status`，没有来源、原文哈希、人工覆盖、过期状态等字段。
6. 最终 map 的 key 是原文 `source` 字符串，因此不同 crate 中相同原文必须共享同一个译文；合并阶段必须显式处理冲突。

argon2 验证数据：`argon2@0.6.0` 101 个单元、`password_hash@0.6.1` 32 个单元、`phc@0.6.1` 95 个单元，合计 228 个单元、208 条唯一 `source`。

## 3. 总体方案

采用**按 crate 存储、合并执行翻译、最后合成单个 map**：

| 方案 | 优点 | 缺点 | 结论 |
|---|---|---|---|
| 所有 crate 合并成一套 units / translations | 改动最少，单一列表 | 版本、feature、来源无法独立管理；升级时无法只重做变化的 crate；相同原文混在一起，人工修订影响范围不清 | 不采用 |
| 每个 crate 独立目录保存提取结果和自动译文；人工修订按 crate 单独保护；最终合成单 map | 版本/feature/状态清晰；增量 diff 简单；人工文件独立且跨版本共享；仍然只输出一个环境变量 map | 需要项目 manifest 和合并冲突规则；相同原文的 map 限制仍在 | **采用** |
| 统一 SQLite 数据库 | 查询和 GUI 编辑方便 | 对个人原型和 Git 友好性偏重；首版实现成本高 | 不采用，未来可考虑 |

归档仓库中多个 root crate 共享同一份 crate 存储和 `manual/<crate_name>.jsonl`，不按 root 重复保存公共依赖（见第 15 节）。

边界划分：

- 依赖解析、project 状态、增量 diff、翻译与上下文、Markdown 保护、人工覆盖和 map 合并都放在 `doctor_core`。
- CLI 只做参数解析和流程编排，放在 `doctor_cli`。
- `rust/` 中的 patched rustdoc 渲染逻辑本次不需要修改；如果将来要支持“相同原文在不同 crate 使用不同译文”，才需要单独设计 rustdoc map key 的扩展。

## 4. 项目目录与身份定义

### 4.1 目录结构

```text
<project>/
  manifest.json                 # 项目配置、解析结果、crate 元数据、缓存指纹
  crates/
    argon2@0.6.0/
      units.jsonl               # 当前 crate 当前版本的提取结果
      auto.jsonl                # 自动译文，每个 item 只有当前 source_hash 一条
    password_hash@0.6.1/
      units.jsonl
      auto.jsonl
    phc@0.6.1/
      units.jsonl
      auto.jsonl
  manual/                       # 人工修订按 crate_name 共享，可保留多个版本和 source_hash
    argon2.jsonl
    password_hash.jsonl
    phc.jsonl
  target/                       # 默认 Cargo target-dir，可配置到外部，可整体删除
  translations.map.json         # project map 的默认输出（可选 --out 覆盖）
```

版本变化后旧 crate 目录**不自动删除**：它保留旧 units、auto，便于回滚和重建；`manual/` 不在版本目录里，同一 crate 的所有版本和 feature variant 共享，无需复制。manifest 通过 `active` 标记当前是否参与翻译和 map 合成。被移出依赖选择的 crate 也只把 `active` 置为 `false`，目录和人工修订保留。

### 4.2 crate key 与目录名

- 规范 key：`crate_key = "<crate_name>@<version>"`，其中 `crate_name` 使用 rustdoc JSON 中的 lib crate 名（下划线形式，如 `password_hash`），`version` 是实际解析版本。
- 同一个解析图里如果出现 `name`、`version` 都相同但来源不同的两个包，`crate_key` 追加 `+<package_id_hash8>` 区分。
- 目录名 `dir` 默认等于 `crate_key`，并在 manifest 里显式记录；文件系统不安全字符替换为 `_`。代码始终使用 manifest 中的 `dir`，不自行拼接路径。

### 4.3 条目身份与内容版本

这是增量更新能工作的核心，必须区分两种身份：

- **条目稳定身份 `item_id`**：表示“同一个 crate 中的同一个文档位置”，跨版本、跨原文变化保持不变。

  ```text
  item_id = stable_id([
      "project-item-v1",
      crate_name,
      path,
      kind,
      ordinal
  ])
  ```

  - `crate_name` 不含版本，这样 `phc@0.6.1` 升级到 `phc@0.6.2` 时仍能匹配同一路径的条目。
  - `ordinal` 是同一 crate 内 `(path, kind)` 重复时的 0 起始序号，按 `(span, signature, source_hash)` 排序得到。正常情况下为 0；如果实际出现大量重复定位，`project status` 应给出警告。
  - `item_id` 仍是现有 `hash::stable_id` 的 16 位十六进制 FNV-1a 形式。

- **原文内容版本 `source_hash`**：表示“这个条目当前这段文档原文的版本”。

  ```text
  source_hash = "sha256:" + lowercase_hex(sha256(source.as_bytes()))
  ```

  - 对原始 `source` 的 UTF-8 字节直接哈希，不裁剪空白、不替换换行，保证与最终 map 的原文 key 完全一致。
  - 译文记录必须同时绑定 `item_id` 和 `source_hash`。`item_id` 用于跨版本匹配条目，`source_hash` 用于判断译文是否仍对应当前原文。
  - `Units` 里的旧 `id` 仍由 `extract` 的传统流程使用；project 文件使用 `item_id`，不把旧的 `id` 当作稳定身份。

### 4.4 历史版本与人工修订迁移

`item_id` 不含版本，`manual/` 又按 `crate_name` 共享，因此新版本不需要复制或播种人工记录：

1. 新版本只创建新的 crate 目录并提取 `units.jsonl`；`manual/<crate_name>.jsonl` 保持原文件不动，其中 `item_id + source_hash` 匹配新 units 的记录自动 active，`item_id` 存在但 `source_hash` 不匹配的记录自动 stale。
2. 旧 crate 目录的 `auto.jsonl` 按 `(item_id, source_hash)` 匹配且 `status=ok` 的条目可作为新版本的现成自动译文复用；其他条目不复制。
3. 旧版本目录原样保留，不覆盖；旧 auto 记录仍可用于未来回滚或参考。
4. 相同 `crate_key` 的原地更新（例如本地 path 依赖版本号不变但源码变了）沿用同一个目录和共享 manual 文件。归档模式下同一 crate 的多个 feature variant 也共享 `manual/<crate_name>.jsonl`。

## 5. 文件格式

所有 JSONL 文件一行一个 JSON 对象，UTF-8，无 BOM；写出时按稳定顺序排序并使用临时文件 + rename 原子替换。`manifest.json` 使用 pretty JSON 和 `format_version`。

### 5.1 `manifest.json`

```json
{
  "format_version": 1,
  "target": {
    "manifest_path": "../Cargo.toml",
    "package": "argon2",
    "features": [],
    "all_features": false,
    "no_default_features": false,
    "target_triple": null,
    "toolchain": null,
    "rustdoc": null,
    "target_dir": "target",
    "deps": {
      "mode": "auto",
      "explicit": []
    }
  },
  "root_crate_key": "argon2@0.6.0",
  "crates": {
    "argon2@0.6.0": {
      "dir": "argon2@0.6.0",
      "role": "root",
      "active": true,
      "selected_by": "root",
      "package_id": "path+file:///D:/dev/OSP/rustdoctor/out/argon2-latest/argon2-0.6.0#0.6.0",
      "package_name": "argon2",
      "crate_name": "argon2",
      "version": "0.6.0",
      "source": null,
      "resolved_features": ["alloc", "password-hash"],
      "target_triple": "x86_64-pc-windows-msvc",
      "rustdoc_version": "rustdoc 1.x.y (...)",
      "doc_fingerprint": "sha256:...",
      "reexport_crates": ["password_hash", "phc"]
    },
    "password_hash@0.6.1": {
      "dir": "password_hash@0.6.1",
      "role": "dep",
      "active": true,
      "selected_by": "auto",
      "package_id": "registry+https://github.com/rust-lang/crates.io-index#password-hash@0.6.1",
      "package_name": "password-hash",
      "crate_name": "password_hash",
      "version": "0.6.1",
      "source": "registry+https://github.com/rust-lang/crates.io-index",
      "resolved_features": ["alloc", "rand_core"],
      "target_triple": "x86_64-pc-windows-msvc",
      "rustdoc_version": "rustdoc 1.x.y (...)",
      "doc_fingerprint": "sha256:...",
      "reexport_crates": []
    }
  }
}
```

字段说明：

- `target.manifest_path`：相对 project 目录（无法相对表示时存绝对路径）；init 后 sync 可重新解析。
- `target.package`：用户给的 package spec；实际解析到的精确包身份保存在 root crate 条目的 `package_id`。
- `target.deps.mode`：`none | auto | all | list`；`explicit` 仅在 `mode=list` 时非空，每项为解析前的 spec 或解析后的 `name@version`。
- `crates` 以 `crate_key` 为 key。旧版本/被移除的 crate 保留条目并设 `active=false`，其 `dir` 仍然有效。
- `selected_by`：`root | auto | all | explicit`，说明为什么被纳入。
- `resolved_features`：来自 `cargo metadata` 的 resolve node，排序后的实际启用 feature 集合。
- `dir`、`doc_fingerprint`、`reexport_crates` 是缓存/定位信息；`reexport_crates` 用于 `--deps auto` 在指纹未变时无需重新读取 rustdoc JSON。
- 人工修订不记录在 manifest 中，也不随 crate 版本目录变化：文件路径固定由 `manual/<crate_name>.jsonl` 推导。归档模式下 manifest 的 store/目录约定见第 15 节。

### 5.2 `units.jsonl`

```json
{
  "item_id": "5d2f1b7a0c9e4f31",
  "path": "phc::PasswordHash",
  "kind": "struct",
  "signature": "struct PasswordHash",
  "source": "The password hash output of the PHC string format.",
  "source_hash": "sha256:...",
  "span": "phc/src/lib.rs:123:1",
  "crate_key": "phc@0.6.1",
  "crate_name": "phc",
  "crate_version": "0.6.1"
}
```

`span` 可为 `null`；字段与现有 `Unit` 保持相同提取逻辑，只增加 project 所需的 `item_id`、`source_hash`、`crate_key`，不再依赖旧 `id`。排序：`(path, kind, item_id)`。

### 5.3 `auto.jsonl`

```json
{
  "item_id": "5d2f1b7a0c9e4f31",
  "path": "phc::PasswordHash",
  "kind": "struct",
  "source_hash": "sha256:...",
  "translation": "PHC 字符串格式的密码哈希输出。",
  "status": "ok",
  "backend": "hy2-mt",
  "error": null
}
```

- 每个当前 unit 至多一条记录；sync 时只保留匹配当前 unit 的当前 `source_hash` 的记录。新版本 crate 首次生成时，可按 `(item_id, source_hash)` 从同 crate 旧版本的 auto 记录中复用匹配的 ok 条目。
- `status` 为 `ok | error`；`error` 时 `translation` 为空字符串，`error` 为错误信息，map 不纳入。
- `backend` 记录生成该译文的 translator；人工切换 backend 不影响 `manual/<crate_name>.jsonl`。
- 这是工具生成文件，人工不要直接改；需要人工修改时写 `manual/<crate_name>.jsonl` 或使用 `project review`。

### 5.4 `manual/<crate_name>.jsonl`

```json
{
  "item_id": "5d2f1b7a0c9e4f31",
  "path": "phc::PasswordHash",
  "kind": "struct",
  "source_hash": "sha256:...",
  "source": "The password hash output of the PHC string format.",
  "translation": "PHC 字符串格式的密码哈希输出（人工修订版）。",
  "note": "保留 PasswordHash 术语"
}
```

- 文件按 `crate_name` 组织，同一 crate 的所有版本和 feature variant 共享；`item_id` 已包含 `crate_name`，无需在记录里重复。
- 这是**人工拥有的文件**，自动翻译和 sync 永远不覆盖它；archive/project review 是唯一写入入口。
- 主键是 `(item_id, source_hash)`。同一 `item_id` 可以有多个不同 `source_hash` 的历史记录；原文改回旧版本时，旧修订会自动重新生效。
- `source` 是对应原文快照，用于 stale 对比和人工审阅；加载时校验 `sha256(source) == source_hash`，不一致视为数据错误。
- 加载时按 `(item_id, source_hash)` 检查重复；同 key 完全相同可去重，不同译文视为冲突：严格加载（如 `read_manual`）报错；`project sync/status` 通过 `scan_manual` 统计 `conflict` 数并发出警告，保留首条、跳过冲突项，绝不修改 manual 文件。
- `note` 可选；文件可手工编辑，但推荐用 `project review set`，避免写错 `item_id` 或 `source_hash`。
- 存在记录即表示人工认可了这条译文（即使文本恰好与自动译文相同）；需要“确认自动译文”时用 `project review set --accept-auto` 把它复制进 manual。

### 5.5 条目状态（计算得出，不落盘）

给定当前 crate（版本/variant）的 `units.jsonl`、`auto.jsonl` 和共享的 `manual/<crate_name>.jsonl`，每条 unit 的有效译文按以下顺序解析：

1. 存在 `(item_id, source_hash)` 匹配的 manual 记录，且 `translation` 非空 → 使用 manual。
2. 否则存在同 `item_id` 且 `source_hash` 匹配、`status == "ok"`、非空自动译文 → 使用 auto。
3. 否则视为 pending（未翻译/需要重翻）。

manual 记录的状态（按当前 crate 版本/variant 的 units 视角计算）：

| 状态 | 条件 | 是否进入 map |
|---|---|---|
| `active` | 当前 units 中存在同 `item_id` 且 `source_hash` 相同 | 是，且优先于 auto |
| `stale` | 当前 units 中存在同 `item_id`，但 `source_hash` 不同 | 否；保留旧记录，提示人工复核 |
| `obsolete` | 当前 units 中不存在该 `item_id` | 否；保留旧记录 |
| `conflict` | 同 key 存在不同译文等非法数据 | 否；报错，要求修复 |

同一个共享 manual 文件中的记录可能对某个 crate 版本/variant 是 active，对另一个版本/variant 是 stale 或 obsolete，这是正常现象。stale manual 不会阻止该条目在翻译后使用新的 auto 译文，但 `project map --strict` 会把存在 stale manual 视为失败。

## 6. CLI 规格

保留现有顶层命令：

```text
extract / translate / eval / map / check-html / run / debug
```

它们继续操作单文件 `units.jsonl / translations.jsonl`，行为不变。新增 `project` 命令组：

```text
rustdoctor project <init|sync|translate|status|review|map> [options]
```

### 6.1 `project init`

创建项目并执行第一次依赖解析、JSON 生成和提取。

```text
rustdoctor project init \
  --manifest-path <Cargo.toml> \
  --package <package-spec> \
  --out <project-dir> \
  [--deps none|auto|all|list] [--no-deps | --all-deps] \
  [--dep <name[@version]>]... \
  [--features <a,b>] [--all-features] [--no-default-features] \
  [--target <triple>] [--toolchain <toolchain>] [--rustdoc <path>] \
  [--target-dir <dir>]
```

- `--manifest-path`、`--package`、`--out` 必填；`--package` 接受 Cargo package spec，歧义时报错列出候选。
- `--out` 不存在则创建；若已是项目或包含 `manifest.json` 则报错，提示改用 `sync`。初始化失败时不写 `manifest.json`。
- 依赖选择：
  - 省略时默认 `--deps auto`。
  - `--no-deps` 等价于 `--deps none`：只处理 root crate。
  - `--all-deps` 等价于 `--deps all`。
  - `--deps list` 配合重复的 `--dep name[@version]`；只给 `--dep` 不给 mode 时自动视为 `list`；`list` 没有 `--dep` 报错。
  - `--dep` 与 `none/auto/all` 同时出现报错。
- `--features` / `--all-features` / `--no-default-features` 用于目标 crate 的 Cargo 解析，语义同 cargo。
- `--target` 不传时使用宿主 target；解析后的 triple 写入 manifest 和指纹。
- `--rustdoc` 设置文档生成使用的 rustdoc 二进制（通过环境变量 `RUSTDOC` 传给 cargo），`--toolchain` 传给 cargo 的 `+toolchain`；两者都可存空。
- `--target-dir` 默认 `<project>/target`；Cargo 构建产物和临时 rustdoc JSON 放这里。

### 6.2 `project sync`

按 manifest 中保存的配置重新解析依赖图并增量同步；显式传入的参数只在成功后覆盖 manifest 对应配置。

```text
rustdoctor project sync --project <project-dir> \
  [--manifest-path ...] [--package ...] \
  [--deps ...] [--dep ...] [--no-deps | --all-deps] \
  [--features ...] [--all-features] [--no-default-features] \
  [--target ...] [--toolchain ...] [--rustdoc ...] [--target-dir ...] \
  [--force]
```

- 版本/feature/rustdoc 指纹未变的 crate 跳过 rustdoc JSON 生成与提取；`--force` 强制重新生成并提取。
- 成功时更新 `manifest.json`、变化的 `units.jsonl`、过滤后的 `auto.jsonl`；`manual/<crate_name>.jsonl` 永不写入（由新版本的共享 manual 自动匹配，无需复制或播种）。
- 生成失败、解析失败或 JSON 校验失败时，不更新 `manifest.json`，保留旧项目状态；stderr 给出失败 crate、cargo/rustdoc 输出摘要和可用兜底方式（`--deps list` / `--no-deps`）。
- 被移出选择范围的 crate 在 manifest 中置 `active=false`，不删除目录和文件。

### 6.3 `project translate`

```text
rustdoctor project translate --project <project-dir> \
  --backend mock|openai|hy2-mt \
  [--crate <name[@version]|crate_key>]... \
  [--force] [--limit N] [--max-chars 6000] \
  [--endpoint URL] [--model NAME] [--api-key KEY] \
  [--temperature F] [--max-tokens N] [--prefix TEXT]
```

- 处理所有 active crate；`--crate` 可重复，按 crate 名或 `crate_key` 过滤，同名多版本必须写版本，否则报歧义。
- 默认只翻译没有 active manual 且没有当前 `source_hash` 的 ok auto 的 unit；`--force` 重新生成 auto（仍然跳过 active manual，绝不修改 `manual/<crate_name>.jsonl`）。
- `--limit N` 限制的是**本次新调用模型的条目数**，按 root 优先、其余按 `(crate_key, path, kind, item_id)` 排序处理；复用或跳过的不占额度。
- 同一次运行内按完整 `source` 建自动译文缓存：相同原文只调用一次模型，结果复用于其他没有 active manual 的同原文条目，保持与现有合并翻译流程一致的节省效果。
- 进度、Ctrl+C 行为沿用现有语义：当前条目完成后保存已完成结果并以 130 退出；已完成记录先写运行日志，再在正常结束/中断时原子合并进各 crate 的 `auto.jsonl`，避免中断损坏旧文件。
- 自动失败记录 `status=error` 与 `error`，下次默认会重试；map 不纳入 error 条目。

### 6.4 `project status`

```text
rustdoctor project status --project <project-dir> [--json] [--all-crates]
```

输出每个 active crate 的：版本、feature、`selected_by`、unit 数、auto ok/error 数、manual active/stale/obsolete/conflict 数、pending 数、指纹状态。`--json` 输出机器可读快照；`--all-crates` 同时显示 `active=false` 的历史 crate。

### 6.5 `project review`

```text
rustdoctor project review list --project <dir> \
  [--crate <spec>] [--state active|stale|obsolete|conflict|pending|error|all] [--json]

rustdoctor project review set --project <dir> \
  --crate <spec> --item <path-or-item_id> [--kind <kind>] \
  (--translation <text> | --translation-file <file> | --stdin | --accept-auto) \
  [--note <text>]

rustdoctor project review clear --project <dir> \
  --crate <spec> --item <path-or-item_id> [--kind <kind>] [--source-hash <hash>]
```

- `--item` 可以是 `item_id`，也可以是当前 units 中的 `path`；按 path 匹配多个 item 时必须用 `--kind` 或改用 `item_id`，否则报错列出候选。
- `set` 自动填入当前 unit 的 `item_id / path / kind / source_hash / source`，按 `(item_id, source_hash)` 更新或追加到共享的 `manual/<crate_name>.jsonl`，原子写回；不接受空白译文。`--crate` 用于在具体版本/variant 中定位 unit，实际写入的是该 crate_name 共享的人工文件。
- `--accept-auto` 要求当前 item 有 `status=ok` 的匹配 auto，把它复制成 manual 记录（表示人工认可并冻结）。
- `--translation-file` 读取 UTF-8 文件内容作为译文（不去除实质内容，仅去掉文件末尾单个换行）；`--stdin` 从标准输入读取。
- `clear` 默认删除该 item 当前 `source_hash` 对应的 manual 记录；`--source-hash` 可删除指定历史版本。没有匹配记录时报错（可用 `--allow-missing` 作为后续扩展，不在首版）。
- `list` 的 `pending/error` 基于 unit 的有效状态；其他状态基于 manual 记录。默认 `--state all` 并附带摘要计数。

### 6.6 `project map`

```text
rustdoctor project map --project <project-dir> \
  [--out <map.json>] [--strict]
```

- `--out` 省略时写 `<project>/translations.map.json`。
- 只合并 active crate 中当前有效的译文；规则见第 10 节。
- 默认对 auto 冲突采用确定性优先级并打印警告；`--strict` 下出现未解决的 auto 冲突、manual 冲突、stale manual 或存在无有效译文的 active unit 时，退出码为 1，且不覆盖目标 map 文件。
- 成功时打印 map 条目数、参与 crate 数、manual 覆盖数、冲突/跳过统计。

### 6.7 兼容入口

现有 `translate` 的 `--existing`、`map` 的 `--translations` 等参数不变，继续用于旧流程和调试。project 流程不要求先运行旧的 `extract/translate/map`；旧的 `extract` 输出格式也不会被强制加上 `item_id/source_hash`，避免破坏已有 samples 和 GUI 字段。

## 7. 依赖解析、rustdoc JSON 生成与选择规则

### 7.1 元数据来源

依赖图只从 `cargo metadata --format-version 1 --manifest-path <...>`（加上目标 feature/target 参数）获得，不手写解析 Cargo.toml：

- 用 `packages[].id` 确定精确包身份；`resolve.nodes[].features` 取得每个包在该解析图中的实际启用 feature。
- 用 `resolve.nodes[].deps[].dep_kinds` 区分 normal / dev / build，以及 target 条件；遍历依赖边时只走与当前 target 匹配的 normal 边。
- `target` crate 的 lib/proc-macro target 名作为 `crate_name` 来源并与 rustdoc JSON 校验；没有可文档化库 target 的包报错。
- dev 依赖和 build 依赖默认永远不进入依赖选择（即使 `--deps all`）。

### 7.2 选择模式

| 模式 | 规则 |
|---|---|
| `none` / `--no-deps` | 只选 root |
| `all` / `--all-deps` | root 加上 resolve 图中沿 normal 边可达的所有库依赖（排除 dev/build、未启用的 optional 依赖、sysroot 标准库） |
| `list` / `--deps list --dep ...` | root 加显式指定的 crate；spec 在当前可达图中不存在或匹配多个版本时报错；不会自动附加它们的其他依赖 |
| `auto`（默认） | 从 root 的 rustdoc JSON 出发，按重导出关系迭代发现文档依赖，见下 |

**auto 发现算法**：

1. 生成或读取 root 的 rustdoc JSON。
2. 扫描 JSON `index` 中的 `ItemEnum::Use` item：记 `use_item.id` 为 `id`；若 `paths.get(&id)` 存在且 `crate_id != 0`，通过 `external_crates[crate_id].name` 得到外部 crate 名。
3. 过滤 sysroot/标准库名字：`core`、`alloc`、`std`、`proc_macro`、`test`、`compiler_builtins`。
4. 在当前 root 的可达 normal 依赖图中按库 target 名匹配包；唯一匹配则加入队列并记 `selected_by=auto`；匹配到多个版本时**报歧义错误**并提示改用 `--deps list --dep name@version`；找不到元数据对应包时发出警告并跳过。
5. 对每个新选中的依赖 crate，生成其 rustdoc JSON、提取 units、记录其 `reexport_crates`，并继续扫描其 `Use` 指向的外部 crate，直到队列为空或全部访问过（visited 集合防环）。
6. auto 是启发式：没有 `Use` 重导出的内联文档可能不会被发现；此时用 `all` 或 `list` 兜底，文档会显示在 `selected_by` 中便于检查。

### 7.3 生成依赖 rustdoc JSON

- 每个选中 crate 统一使用 `--lib --target <triple> --target-dir <dir> -Z unstable-options --output-format json`，目标 JSON 路径为 `<target-dir>/<target-triple>/doc/<crate_name>.json`。
- **workspace 成员**（包括 root，按 `cargo metadata` 的 `workspace_members` 判断）：使用 `cargo rustdoc --manifest-path <项目 manifest> -p <package_id> ...`。
  - root 使用用户给定的 `--features / --all-features / --no-default-features`。
  - 依赖 crate 使用 `cargo metadata` 中该节点的 `resolved_features`：以 `--no-default-features --features <resolved_features 逗号连接>` 调用，确保不额外启用默认 feature；若 `resolved_features` 为空，则只传 `--no-default-features`。
- **workspace 之外的依赖**（registry、git、外部 path）：对 root manifest 使用 `cargo rustdoc -p <外部包>` 时 Cargo 会拒绝 feature 参数（`cannot specify features for packages outside of workspace`），且同名多版本用 `cargo doc` 会互相覆盖 JSON。因此改为 `cargo rustdoc --manifest-path <该包自己的 Cargo.toml>`，**不加 `-p`**（避免 registry/git 包在本地 manifest 下的 package id 与 metadata source id 不一致，同时仍选中 manifest 指向的包），并同样显式传 `--no-default-features` 与 `resolved_features`。
  - 为了不修改外部包目录中的 `Cargo.lock`，也不把该包的 dev-dependencies 带入解析：在 `<target-dir>` 下创建唯一临时目录，复制项目 workspace 的 `Cargo.lock`（若缺失则创建空 lock），通过 `--config 'resolver.lockfile-path="<临时目录>/Cargo.lock"'` 隔离锁文件，并传 `-Z avoid-dev-deps`；命令结束（无论成功或失败）删除临时目录。依赖版本仍由项目 workspace 的锁文件固定。
- 生成时从子进程环境中移除 `RUSTDOCTOR_TRANSLATIONS`（避免之前的 map 把 JSON 中的原始文档替换成译文，污染 `source`/`source_hash`）。
- 校验输出 JSON 的 `crate_version` 和根 crate 名与目标包匹配；校验失败报错而不是写缓存。
- 生成的 JSON 是中间产物，解析提取后不长期保留；需要调试时由 `--target-dir` 中的 Cargo 产物保留现场。

### 7.4 文档指纹与缓存

每个 crate 条目记录 `doc_fingerprint`，由以下输入的稳定序列化计算：

- 包的 `package_id`；registry 包包含版本/来源/`Cargo.lock` 中 checksum（如有）；
- 排序后的 `resolved_features`；
- 解析后的 `target_triple`；
- rustdoc 版本标识（实际使用的 rustdoc 二进制路径、版本输出或文件哈希）；
- rustdoc JSON 生成方式与固定参数（`--target`、`-Z unstable-options`、外部依赖的 `-Z avoid-dev-deps` 与 `resolver.lockfile-path` 隔离，以及实现版本域标识）；
- 对本地 path/git 工作区包，额外包含包 source 根目录文件内容哈希（排除 `target/`、`.git/` 等 VCS/构建目录），用来发现“版本号没变但源码变了”。

同步时：

- 指纹相同且目录/`units.jsonl` 存在 → 跳过重新生成与提取，直接沿用 units 和 `reexport_crates`；
- 指纹不同或 `--force` → 重新生成 JSON、提取 units，再进入增量 diff；
- 指纹只决定是否需要重新生成/提取，**不会**直接覆盖 manual；译文复用始终按 `(item_id, source_hash)` 判断。

## 8. 同步与增量更新流程

### 8.1 一次 `project sync`

1. 读取并校验 `manifest.json`，合并本次显式 CLI 覆盖项；解析 `cargo metadata`。
2. 计算目标 crate 集合（按模式可能需要先生成 root JSON 来执行 auto 发现）。
3. 对每个目标 crate 计算 `doc_fingerprint`；决定复用已有 units 还是先生成 JSON/提取。
4. 对新提取结果与旧 units 做 diff，按状态迁移翻译：

   | 情况 | units | auto | manual |
   |---|---|---|---|
   | 同 `item_id`，同 `source_hash` | 保留 | 原样保留 ok 记录 | 共享 manual 文件不动；匹配记录自动 active |
   | 同 `item_id`，`source_hash` 变化 | 更新为新 source | 丢弃旧 hash 的 auto，标记需要重翻（若已有新 hash 记录则保留） | 共享 manual 文件不动；旧记录自动变为 stale，不使用旧人工译文 |
   | 新 `item_id` | 新增 | 无记录，pending | 共享 manual 中无匹配记录；若有历史记录则按 hash 匹配 |
   | 旧 `item_id` 消失 | 从当前 units 移除 | 从当前 auto.jsonl 移除 | 共享 manual 中记录保留为 obsolete，不进入 map |
   | crate 被移出选择 | 保留目录但 `active=false` | 不再参与 | 共享 manual 文件保留，不进入 map |
   | crate 新版本目录 | 新目录提取 | 匹配同 item+hash 的旧 auto 可复用 | 共享 manual 自动按 item+hash 匹配，无需复制或播种 |

5. 写回顺序：变化的 `units.jsonl` / 过滤后的 `auto.jsonl` 先写临时文件并原子替换；最后原子写 `manifest.json`；全程不写 `manual/`。任何一步生成/校验失败都不更新 manifest，保证下次可重试。
6. 打印摘要：每个 crate 的 units 数、变化的 item 数、新增/删除数、沿用/需要重翻数、manual active/stale/obsolete 数。

### 8.2 翻译阶段的增量规则

- `project translate` 只对有效解析结果为 pending 的 unit 调用模型（或 `--force` 重翻 auto）。
- 沿用 auto 的条件：`item_id` 相同且 `source_hash` 相同且 `status=ok` 且译文非空。
- 跨 item 的 source 缓存：本次运行按已有 active auto 建立 `source` 缓存（同 source 有多个 auto 时按第 10 节的确定性优先级选一个），新翻译结果也写入缓存；其他 pending 条目命中缓存时直接写入相同译文，避免因模型差异产生同一原文多份 auto 译文。
- 人工修订永远优先：active manual 不参与模型调用，`--force` 也不会改 `manual/<crate_name>.jsonl`。

### 8.3 版本与文档变化示例

- `phc@0.6.1 → phc@0.6.2`：新建 `crates/phc@0.6.2/`；共享的 `manual/phc.jsonl` 不复制、不修改；对 path/kind 相同且 `source_hash` 相同的条目直接复用 auto 和 manual，变化的条目 manual 自动变 stale、auto 重翻，新条目 pending；旧目录保留。
- 仅更新目标 crate docs：只重新生成 root JSON；依赖指纹不变直接跳过；root 中变化条目按上表处理，其他 crate 的译文不动。
- 调整 `--deps` 去掉 `phc`：`phc@0.6.1` 标 `active=false`，map 合成时排除其 units，但目录和 manual 完整保留；重新加入后可直接复用。
- 调整 target feature 导致依赖 feature 集合变化：指纹变化的 crate 重新生成；其他 crate 可跳过，仍按 item/hash 复用译文。

## 9. 人工修订与审阅

### 9.1 自动 → 人工流程

1. `project init` / `project sync` 生成 units。
2. `project translate` 生成 `auto.jsonl`。
3. `project status` / `project review list --state stale,pending,error` 找出需要看的条目。
4. 人工通过 `project review set --item ... --translation-file ...` 或 `--accept-auto` 写入共享的 `manual/<crate_name>.jsonl`；也可以直接手工编辑该文件，再运行 `project status` 校验。
5. `project map` 合成最终 map；需要作为发布 gate 时加 `--strict`。

### 9.2 保护规则

- `sync`、`translate`、`map` 对 `manual/<crate_name>.jsonl` 的既有内容只读；唯一写入入口是 `project review set/clear`（以及归档模式同一命令的封装）。新版本升级只改变匹配结果，不重写人工文件。
- manual 的主键包含 `source_hash`，所以：
  - 原文没变：任何重翻、backend 切换、重跑 sync 都保留人工译文；
  - 原文变化：旧人工译文自动 stale，不会错误应用到新原文；人工记录和 `source` 快照保留供对比；新的 auto 译文可以继续工作；
  - 原文回退：历史 manual 记录 hash 重新匹配，自动恢复生效。
- 若人工修改误写 `source` 或 `source_hash`，加载时给出明确文件、行号和修复建议，不让 map 静默使用错误译文。

## 10. 合并单个 map 与冲突规则

运行时保持现状：

```text
RUSTDOCTOR_TRANSLATIONS=<project>/translations.map.json
```

patched rustdoc 仍读取 `source -> translation` 的 JSON map；不增加环境变量、不修改 rustdoc。

### 10.1 合成步骤

1. 只遍历 active crate 的当前 units。
2. 对每个 unit 按“manual 匹配当前 hash → auto 匹配当前 hash”解析出唯一有效译文；无有效译文则跳过并计数。
3. 忽略空 source、空白译文、stale manual、obsolete manual。
4. 以完整 `source` 字符串为 key 分组；key 不做 trim 或空白归一化，保持与现有 `map.rs` 一致。
5. 处理冲突后按 key 排序写出 JSON 对象（等价于现有 `BTreeMap`），使用临时文件原子替换。

### 10.2 冲突规则

设同一 `source` 下各 unit 的有效译文集合：

- 所有候选译文完全一致 → 直接写入，无冲突。
- 候选中有 manual：
  - 若 manual 候选之间存在不同译文 → **错误**，不写 map（`--strict` 或默认都失败），报告涉及 crate/path/item 以及原文摘要；
  - 若 manual 译文唯一，而其他 auto 不同 → 采用该 manual 译文；这是单 map 模型的既定行为：一条 manual 覆盖会作用于所有共享同一原文的条目。打印摘要提示影响范围。
- 候选全是 auto 且译文不同：
  - 按确定性优先级选 winner：root crate 优先于依赖；其余按 `(crate_key, item_id)` 字典序。
  - 默认写 map 并打印警告（含冲突的原文摘要、winner 和被丢弃的条目）；`--strict` 时直接失败且不覆盖 map。
- 合并过程中清点 skipped unit（pending/error/stale-only 且无 auto）。

### 10.3 已知语义限制

因为 map key 只有原文，两个 crate 中原文完全相同但需要不同译文的场景无法在运行时区分。本方案通过“同一运行内 source 缓存 + 冲突检测”尽量让自动译文一致；人工修订如果只针对其中一个条目，会按 manual 优先覆盖所有同原文条目。要彻底解决需要修改 patched rustdoc 的查找 key（携带 crate/path 上下文），作为独立后续设计，不在本次实现中。

## 11. 代码落点与兼容性

建议的 `doctor_core` 模块划分：

- `project.rs` + `project/` 模块包（Rust 2018 布局，不使用 `mod.rs`）：`project.rs` 保留项目目录布局、manifest/units/auto/manual 数据结构与原子读写、状态计算、共享 manual 定位，并声明全部子模块。
  - `project/deps.rs`：`cargo metadata` 解析、依赖选择、auto 重导出发现、rustdoc JSON 生成与指纹。
  - `project/sync.rs`：sync 编排、diff、缓存判断、写回。
  - `project/translate.rs`：多 crate 翻译队列、source 缓存、manual 优先级、journal/恢复。
  - `project/map.rs`：有效译文解析、source 冲突检测、单 map 输出。
  - `project/review.rs`：人工审阅 list/set/clear、共享 manual 人工记录管理与状态分类。
- `archive.rs` + `archive/{catalog,source,site}.rs`（阶段 5）：catalog 与 root feature 策略、多 root 共享 store、crates.io 源码获取/feature variant/vendor workspace/`Cargo.lock`、`archive` API、站点目录生成与 `check-html` 编排（见第 15 节）。
- `extract.rs`：保留现有 `extract(krate) -> Vec<Unit>` 给旧流程；新增 project 提取函数或扩展函数，复用现有路径/签名/文档遍历逻辑，生成 `item_id/source_hash`。
- `hash.rs`：保留 `stable_id`；新增 `source_hash`（SHA-256，可在 `doctor_core` 引入纯 Rust `sha2` 依赖）。
- `translate.rs` / `md.rs` / `bench.rs` / `rustcode.rs`：上下文构建、Markdown 保护、结构校验继续复用，不改语义。
- `doctor_cli/src/main.rs`：新增 `project` 子命令解析与输出；现有顶层命令和参数保持可用。
- `doctor_gui`：首版不接入 project，但数据结构保持简单 JSON/JSONL 方便以后接入。
- `rust/`：不改动；仍只消费单 map。

兼容性细节：

- 现有 `extract` 输出的 `units.jsonl` 与 `translate` 输出的 `translations.jsonl` 格式继续可读可写；不要给旧结构强加 project 必填字段，或使用 serde default 保证旧文件可反序列化。
- 现有 `map` 的过滤条件（`status=ok`、非空 source、非空 translation）在 project map 中保持相同底线，再叠加 manual 优先与冲突规则。
- 现有 `eval` 的输入是 legacy `TranslationRecord` JSONL；project 第一阶段不改变它。需要评估 project 译文时，可后续增加 `project export` 或直接在 `project status`/测试中复用 `bench::evaluate` 的校验函数。

## 12. 分阶段实施

### 阶段 0：数据模型与基础 I/O

- 增加 `item_id`、`source_hash` 计算及测试固定向量。
- 实现 manifest / units / auto / manual 的 serde 结构、校验、稳定排序、原子 JSONL 写文件。
- 保持旧 `Unit`/`TranslationRecord` API 与测试不变。

完成标志：纯单元测试覆盖身份跨 source 变化不变、source_hash 校验、manual 加载冲突检测、原子写失败不破坏旧文件。

### 阶段 1：解析依赖与生成 units

- 实现 `cargo metadata` 解析、目标 crate 查找、normal/dev/build 边过滤、`none/all/list` 选择。
- 实现单 crate rustdoc JSON 生成（feature 精确复现、子进程环境清理、输出校验）和 `doc_fingerprint` 缓存。
- 实现 `project init`、`project sync` 的 units/manifest 写回；本阶段不实现翻译与人工修订。
- 输出目录按 crate 分开；旧目录保留。

完成标志：在 argon2 示例上能生成 root + `password_hash` + `phc` 三个目录（用 list 或 all 模式），重复 sync 跳过生成，手动删除单目录可恢复，失败时不破坏 manifest。

### 阶段 2：auto 发现、增量 diff 与版本迁移

- 实现 `Use -> paths -> external_crates` 的 auto 发现闭包、歧义/缺失处理、`reexport_crates` 缓存。
- 实现 units diff、auto 过滤复用、共享 manual 匹配、inactive 保留。
- `project status` 输出计数和 stale/obsolete 统计。

完成标志：argon2 默认 `auto` 精确发现 `password_hash` 和 `phc`；版本号变更时相同 item/hash 的 auto 复用、changed item 重翻、manual stale 可见。

实现记录：`project::deps::{resolve_reexport_dependency, discover_auto_selection}` 完成闭包发现与歧义/缺失处理；`project::sync::{compute_unit_diff, filter_auto_records}` 实现 diff、同目录过滤与跨版本 `status=ok` 复用（更新新 unit 的 `path/kind`，不复制 error）；`project::{scan_manual, compute_status_counts, project_status}` 与 `project status [--json] [--all-crates]` 输出计数、指纹状态与 inactive 历史；集成测试见 `doctor_core/tests/project_stage2.rs` 与 `doctor_cli/tests/project_status.rs`。

### 阶段 3：项目翻译与单 map

- 实现 `project translate`：manual 优先、pending 队列、source 级缓存、错误重试、中断 journal、进度条。
- 实现 `project map`：有效译文解析、manual 覆盖、auto 冲突优先级、`--strict`、原子写 map。
- 验证单 map 能被现有 patched rustdoc 消费，`check-html` 无回归。

完成标志：argon2 全流程用 mock/hy2-mt 跑通；228/228 单元都有有效记录；重复 translate 不重复调用模型；切换 backend + `--force` 不改变 manual 文件。

实现记录：`project::translate::{translate_project_with}` 实现 active crate 选择、manual 跳过、pending 队列与 root/字典序排序、`--limit` 新模型调用额度、运行内完整 source 缓存（连同被过滤 crate 的已有 active auto 播种）、错误记录与重试、逐条 append/flush/sync 的 `.translate-journal.jsonl` 日志及正常结束/中断/崩溃恢复后的原子 auto 合并；`project::map::{map_project}` 实现有效译文解析、manual 覆盖与 manual 冲突报错、auto 冲突确定性优先级、`--strict`（含 stale manual 与 pending）及原子写 map；`project::{write_json_atomic, select_active_crates}` 提供共享原子 JSON 写入和 active crate 选择，CLI `project translate/map` 接入进度条与 Ctrl+C 后退出码 130；`MockTranslator::prefix_line` 修复空白引用行被加前缀的问题以支持真实 rustdoc 文档。测试见 `doctor_core/tests/project_stage3.rs`（14 项）、`doctor_cli/tests/project_stage3.rs`（4 项）及 `doctor_cli/tests/project_status.rs` 更新。

验收实测（argon2，mock 与本地 fake OpenAI 兼容端点模拟 hy2-mt）：首轮 `project translate --backend mock` 3 个 crate 共 228 个 active unit 全部写出有效 ok 记录（208 次新模型调用、20 次 source 复用）；重复执行 0 次模型调用、228 条 existing 复用、0 条改写；在复制项目加入人工修订后分别执行 `--backend mock --force` 与 `--backend hy2-mt --force`（本地 fake endpoint 返回原文），两次均 228/228 有效且 `manual/argon2.jsonl` 字节不变（hy2-mt 重写 227 条 auto，被 manual 覆盖的 1 条 auto 保留原记录，manual 独立生效），`project map --strict` 输出 208 条 map；`project map` 生成的 `translations.map.json` 赋给 `RUSTDOCTOR_TRANSLATIONS` 后由 patched rustdoc 生成 argon2 文档，`check-html` 检查 46 个 HTML 文件、4504 个链接，0 issue；`cargo test --workspace --no-fail-fast` 与 `cargo fmt --all -- --check` 全部通过。

### 阶段 4：人工审阅与工程化收尾

- 实现 `project review list/set/clear`，支持 `--accept-auto`、stale/obsolete 展示。
- 完善 `project map --strict` 错误报告、`project status --json`。
- 补充 fixture/集成测试、README 使用说明（含从项目读 map 并设置 `RUSTDOCTOR_TRANSLATIONS` 的步骤）、Windows 路径测试。
- 评估是否增加 `project render` / `project export`，默认不阻塞主线。

实现记录：`project::review::{review_list, review_set, review_clear}` 实现 `ReviewState`/`ReviewEntry`/`ReviewListReport` 与全状态计数摘要；`--item` 支持当前 unit 的 `item_id` 或 `path`，path 多候选要求 `--kind` 或 `item_id` 并列出候选，kind 不匹配、未知 item、非 active/未知 crate 均报错；`list` 按有效状态归类 `pending/error`（manual 优先，其次 `status=ok` 的 auto），按 active crate 当前 units 视角归类 manual `active/stale/obsolete`，并从 `ManualConflict` 详情展示 `conflict`；`set` 自动填充当前 unit 字段，严格读取现有 manual 后按 `(item_id, source_hash)` 更新/追加并原子写回共享 `manual/<crate_name>.jsonl`，拒绝空白译文，支持 `--accept-auto` 复制匹配的 `status=ok` 非空 auto；`clear` 默认删除当前 `source_hash`、`--source-hash` 删除指定历史版本，无匹配时报错并列出该 item 可用 hash，保留其他记录与跨版本共享记录。CLI `project review list/set/clear` 接入 clap 参数校验、互斥输入来源、`--translation-file`/`--stdin` 读取 UTF-8 并仅去除末尾单个换行、人读摘要与 JSON 输出，更新项目/评审 usage 与 help。

工程化收尾：`project::{ManualConflict, ManualScan::conflict_details, format_manual_conflict}` 保留冲突文件、冲突行/接受行、双方译文与修复建议；`project::map` 的 manual 冲突错误与 `--strict` fatal error 汇总增强为含错误数量、编号列表、修复建议及 `ERROR_DETAIL_LIMIT=20`/`... and N more` 明细截断，失败时仍不创建或覆盖目标 map；`project status --json` 的 warning 同步携带冲突文件/行号/修复建议；同步/翻译警告复用统一冲突格式。README 补充 `project init/sync/translate/status/review/map` 工作流、人工审阅示例（含 `--accept-auto`、历史 `--source-hash` 清理）以及从 `<project>/translations.map.json` 读取 map 并设置 `RUSTDOCTOR_TRANSLATIONS` 配合 patched rustdoc/`check-html` 的 bash 与 PowerShell 步骤。

测试与验收：新增 `doctor_core/tests/project_review.rs`（6 项，覆盖 list 全状态/过滤/JSON/冲突详情、set 更新与 `--accept-auto`、跨版本共享 manual 与列表视角、clear 当前/历史 hash 与其他记录保留、Unicode/空格路径及非法 manual 文件、map `--strict` 错误详情截断与旧 map 保留）与 `doctor_cli/tests/project_review.rs`（4 项，覆盖 CLI list/JSON/状态过滤、set 全输入来源与校验、clear 默认/历史 hash、跨版本共享 manual、Windows 空格/Unicode 路径、map `--strict` 明细/不覆盖旧文件及 status JSON warning）；更新 `cli_clap.rs`、`project_stage3.rs`、`project_status.rs` 中对 `project review` 的旧占位断言。`cargo fmt --all -- --check` 通过；`cargo test --workspace --no-fail-fast` 全部 145 项测试通过（含既有 doctor_core/doctor_cli/doctor_gui 回归）。argon2 实测：`out/argon2-stage3-project` 上 `project map --strict` 输出 208 条 map、228 个 active unit、0 跳过/0 stale；`out/argon2-stage3-force-project` 上 `project review list --json` 报告 3 个 crate、1 条 active manual、0 conflict，`project map --strict` 输出 208 条、manual coverage 1；在 argon2 项目临时副本上对首个 unit 执行 `--accept-auto`、人工覆盖 `set` 与 `clear`，manual 记录从 0→1→1→0，`project map --strict` 保持 208 条且人工覆盖值生效。

模块整理：project 相关实现从顶层 `project_*.rs` 文件重构为 `doctor_core/src/project.rs` + `doctor_core/src/project/{deps,map,review,sync,translate}.rs` 模块包（Rust 2018 布局，不使用 `mod.rs`）；`lib.rs` 仅保留 `pub mod project;`，子模块通过 `doctor_core::project::{deps,map,review,sync,translate}` 访问，`project::sync` 与 CLI/集成测试引用同步更新。

`project render` / `project export` 评估结论：阶段 4 不新增这两个命令。`project map` 生成的 `<project>/translations.map.json` 已可直接交给 patched rustdoc 渲染 HTML，并可由现有 `check-html` 校验；`project render` 需要站点目录、版本路由与页面布局策略，与阶段 5 的 `archive site build` 强耦合；`project export` 涉及 catalog/归档仓库打包格式，也应在阶段 5 多 root 共享 store 确定后设计。保持当前 CLI 面（`init/sync/translate/status/review/map`）可避免过早冻结导出/渲染接口，不阻塞阶段 4 与阶段 5 主线。

### 阶段 5：归档仓库与 GitHub Pages

- 增加 catalog、多 root 共享 crate store / 共享 manual 的 archive 层。
- 增加 crates.io 源码获取（或合成 workspace）、feature variant 和 `Cargo.lock` 固定。
- 实现 `archive map`（按 root 生成 map）和 `archive site build`：文档输出组织、版本目录、landing page、`check-html` 全站检查。
- 提交 GitHub Actions 模板：PR 校验、定时同步翻译、Pages 构建部署；验证自动提交不触发递归 workflow、并发锁和密钥隔离。
- 完成标志：新归档仓库能从空仓库开始，被 Actions 定时更新若干 crate 并发布到 GitHub Pages；人工 PR 修改 manual 后只触发校验与重新发布，不触发模型调用。详细规格见第 15 节。

实现记录：新增 `doctor_core/src/archive.rs` + `archive/{catalog,source,site}.rs`（Rust 2018 模块包布局）。

- `archive::catalog`：`Catalog`/`CatalogRoot`（`format_version = 1`，`name`/`features`/`all_features`/`no_default_features`/`deps`/`deps_explicit`/`version_policy`/`publish`）读写与校验、`parse_crate_spec`、feature 归一化、`[package.metadata.docs.rs]` 解析与 `RootFeaturePolicy` 解析（catalog 显式配置优先，否则使用 docs.rs 元数据默认值，并记录 `feature_source`/`resolved_features`/`rustdoc_args`）。
- `archive::source`：`SourceConfig::from_env`（`RUSTDOCTOR_OFFLINE`、`RUSTDOCTOR_CRATE_CACHE`、`RUSTDOCTOR_CRATES_IO_API_URL`、`RUSTDOCTOR_CRATE_DOWNLOAD_URL`、`CARGO_HOME`）、crates.io 版本解析与 `.crate` 下载/校验/解包缓存、传递依赖 closure、`target/vendor/<package>-<version>/` vendor 与 `.cargo-checksum.json` 维护、wrapper workspace 合成与 `Cargo.lock` 读取/生成。
- `archive` API：`add_root_with_config`（失败不写 catalog/不遗留项目目录）、`update_archive_with_config`（latest/固定版本策略、dry-run、固定版本显式切换、sync 失败保留旧 manifest/lock/catalog）、`sync_archive_with_config`（备份/恢复旧 manifest/lock）、`translate_archive_with`（按共享目录去重、跨 root 单次翻译、manual 保护、limit 与中断）、`archive_status`、`map_archive_root`、`review` 对接与 `project_dir_for_root`。`project` 层扩展可选 `store_root`、共享 store 路径解析、`default_archive_crate_dir`/`variant_hash`、store-aware sync/translate/map/review 与 store-aware CLI 行为。
- `archive::site`：`build_site_with_config` 生成 `index.html`（crate 搜索/版本列表）、`crates.json`、`docs/<crate>/<version>/` 完整 rustdoc、版本/ crate `latest` 重定向与 `.nojekyll`；支持默认仅发布 `publish = true` root、显式 `--root` 预览、`--versions latest|all|<列表>`（含 inactive 历史版本临时 manifest/map 重建）、按 crate/version/variant/fingerprint/map 的 HTML 缓存、`--base-path`、staging 上全站 `check_site`，失败保留旧站点并原子替换。
- `doctor_core::html`：`check_site(root, base_path)` 支持 GitHub Pages 项目 base path、根路径/相对链接、fragment 与 `meta refresh` 重定向检查；`doctor_cli check-html` 新增 `--base-path`。
- CLI：`archive` 子命令 `add`/`update`/`sync`/`translate`/`status`/`review list|set|clear`/`map`/`site build` 全部接入（各子命令支持全局 `--archive <dir>`），复用 `project` 的翻译后端、审阅、进度条与 Ctrl+C 中断（退出码 130）机制，`--limit`/`--strict`/`--json`/`--dry-run` 等选项与人读/JSON 输出齐全。
- GitHub Actions 模板：`templates/archive/.github/workflows/{validate,sync-translate,deploy-pages}.yml` 与 `templates/archive/.gitignore`；`validate` 为只读、无 secrets、缓存只恢复不写入；`sync-translate` 使用 `concurrency: group: rustdoctor-sync, cancel-in-progress: false`，拆分 generate/translate/commit/build-site/deploy（唯一翻译密钥在 translate，commit 最小 `contents: write`、allowlist 提交、`git pull --rebase`、禁止 force push、不写 `manual/`，同一 workflow 内继续构建部署以规避 `GITHUB_TOKEN` push 不触发新 workflow）；`deploy-pages` 由默认分支 push/`workflow_dispatch`/`workflow_call` 触发，按数据指纹缓存，使用 `configure-pages@v5`/`upload-pages-artifact@v4`/`deploy-pages@v4` 及 `environment: github-pages` + `pages: write` + `id-token: write`。
- 测试：新增 `doctor_core/tests/archive_stage5.rs`（6 项：add/catalog/共享 store/特征策略、失败回滚、update 历史与 pinned 策略/失败保留旧数据/force sync、共享目录翻译去重与增量重翻/manual 保护/map、limit/中断/选择器错误、site 构建/缓存/历史版本/失败保留旧站点/publish=false 预览）、`doctor_cli/tests/archive_stage5.rs`（2 项：CLI add/status/translate/review/map/update/sync 全流程，patched rustdoc 下的 site build/`check-html --base-path`/历史版本/缓存/预览/失败保护）、`doctor_cli/tests/archive_workflows.rs`（5 项模板安全约束）、catalog/source 单测与 `html` base-path/redirect 单测、CLI clap 契约测试。README 补充归档仓库结构、catalog、CLI 工作流、站点与 Actions 模板使用说明及测试说明。`cargo fmt --all -- --check` 通过；`cargo test --workspace --no-fail-fast` 全部 173 项测试通过（含既有 145 项基线回归与阶段 5 新增单元/契约/集成测试，0 failed）。

## 13. 测试与验收

### 13.1 单元测试

- `item_id`：同 crate/path/kind 在 source 变化后不变；不同 crate/version 的同一 crate_name 在版本变化后可匹配；重复 path/kind 的 ordinal 稳定。
- `source_hash`：对换行、Unicode、末尾空白的精确字节行为；与最终 map key 相同。
- 选择规则：用固定 `cargo metadata` fixture 或构造解析结果测试 `none/all/list/auto`，覆盖 dev/build 过滤、多版本歧义、sysroot 过滤。
- auto 发现：使用简化的 rustdoc JSON fixture，构造 `Use -> paths(crate_id != 0) -> external_crates`，覆盖本地 use 忽略、glob、闭包发现、循环。
- 冲突：manual 覆盖 auto、manual 之间冲突报错、auto 冲突按 root > 依赖及 `(crate_key, item_id)` 选择、`--strict` 拒绝、空译文过滤。
- 状态机：active/stale/obsolete/pending/error 的组合，source 回退后旧 manual 恢复。
- 共享与保护：同一 crate 的多个版本/feature variant 共享一份 `manual/<crate_name>.jsonl`；版本升级不复制、不重写 manual；`sync/translate/map` 不改变已有 manual 字节；手动改写非法 source_hash 报错。

### 13.2 集成测试

- 创建临时 Cargo workspace（root + 两个小型 path 依赖）生成真实 rustdoc JSON；测试 `--deps none/list/all/auto`、feature 变化、依赖版本号不变但源码变化、sync 失败不更新 manifest。
- 使用 argon2 样例产物做 fixture：期望 auto 发现 `password_hash` 和 `phc`，units 数量 101/32/95（视版本/feature 而定），map 208 条唯一 source，所有 `--strict` 条件可满足。
- `project map` 生成的 JSON 可直接赋给 `RUSTDOCTOR_TRANSLATIONS` 交给现有 patched rustdoc，后续 `check-html` 保持 0 issue。
- 中断测试：翻译中途模拟 Ctrl+C，已完成记录保留，重启后不重复已完成条目且 auto 文件不损坏。
- 归档测试（阶段 5）：多 root 共享同一 crate 版本只生成/存储一份 units/auto；不同 feature variant 的 units 共存且共享 manual；catalog 更新/回滚；`archive site build` 生成版本目录、`latest`、root index，`check-html` 覆盖整个站点并通过 Pages base path 检查。
- 兼容回归：现有 `doctor_core` 单元/集成测试、`doctor_gui` 测试、`cargo fmt --check` 全部通过；旧 `extract/translate/map` 命令输出与行为不变。

## 14. 已知限制与后续扩展

1. **单 map key 是原文**：相同原文只能有一份译文；manual 会按 source 影响所有共享同一原文的条目，冲突规则中明确提示。彻底支持按 crate/path 区分的译文需要改 patched rustdoc。
2. **auto 依赖发现是启发式**：只追踪 rustdoc JSON 中可解析的 `Use` 重导出；没有重导出链接的内联文档可能漏掉，使用 `all`/`list` 兜底。
3. **条目移动不是重命名识别**：path 改变被视为删除 + 新增；自动缓存可以按 source 复用自动译文，但 manual 不会自动迁移到新 path，避免误用。
4. **本地源码指纹成本**：path/git 包需要对源文件做内容哈希，首次较慢；后续可增加 `--no-source-hash` 或 Cargo 校验器优化，但首版以正确性为先。
5. **多版本同时 active**：同一个 crate_name 可同时存在多个 semver 版本和 feature variant，各自有独立 units/auto 目录，共享一份 `manual/<crate_name>.jsonl`；同一 manual 记录对一个版本 active、对另一个版本 stale/obsolete 是正常的，map 仍按原文合并，冲突提示会列出具体版本。极端多版本并存场景需要人工核对。
6. **rustdoc JSON 生成依赖 nightly Cargo/rustdoc 的 unstable 能力**：`-Z unstable-options --output-format json` 与外部依赖的 `-Z avoid-dev-deps`、`resolver.lockfile-path` 与现有流程一致地要求 nightly；不改变 patched rustdoc 补丁本身。
7. **未包含 GUI/渲染/Eval 整合**：这些可以在 project 数据格式稳定后作为独立阶段接入；阶段 4 评估后未增加 `project render`/`project export`，文档渲染继续由 patched rustdoc 读取 `project map` 的结果，归档站点构建/导出由第 15 节的 `archive site build` 与 catalog/archive 层承载。

## 15. 归档仓库与 GitHub Actions

目标是在一个独立的新仓库中归档所有已翻译的 crate 文档、通过 Git 管理人工修订、随上游版本增量更新，并由 GitHub Actions 自动校验和发布到 GitHub Pages。

### 15.1 归档仓库结构

```text
rustdocs-zh/                      # 新仓库，可公开或私有
  catalog.toml                    # 要跟踪的 root crate、feature/版本策略
  crates/
    argon2/0.6.0/                 # 共享 crate store，按名称/版本/feature variant 组织
      units.jsonl
      auto.jsonl
    password_hash/0.6.1/<variant>/
      units.jsonl
      auto.jsonl
    phc/0.6.1/
      units.jsonl
      auto.jsonl
  manual/                         # 人工修订按 crate_name 共享，跨版本和 variant
    argon2.jsonl
    password_hash.jsonl
    phc.jsonl
  projects/
    argon2/
      manifest.json               # 复用基础 manifest，指向共享 store
      Cargo.lock                  # 固定依赖解析结果（提交）
  site/                           # 生成的静态站点，不提交
  target/                         # Cargo/rustdoc 构建缓存，不提交
  .github/workflows/
    validate.yml
    sync-translate.yml
    deploy-pages.yml
```

与单项目模式的关系：

- 文件格式、`item_id/source_hash`、auto/manual 记录、状态机和 map 冲突规则完全复用第 4–10 节。
- manifest 扩展一个可选的 `store_root`（相对项目目录；归档模式下指向仓库根），crate 条目的 `dir` 指向共享 store 中的 `crates/<crate_name>/<version>/<variant>`；`manual/` 始终位于 `store_root/manual/<crate_name>.jsonl`。
- 同一 crate 版本被不同 root 以不同 resolved feature 使用时，目录按 `<variant_hash>` 拆分，`variant_hash` 是 `(resolved_features 排序结果, target_triple)` 的稳定短哈希；共享的 `manual/<crate_name>.jsonl` 不需要按 variant 拆开。
- 不同 root 的 manifest 可以引用同一份 crate 目录；自动译文和 units 只生成一份、人工修订只维护一份。
- 收尾阶段可以把 `project` 子命令逐步包装为 `archive` 命令，但单项目 CLI 和文件格式保持可用。

### 15.2 catalog 与 crates.io 源码

`catalog.toml` 记录归档站点要跟踪的 root crate。首版字段可以保持精简：

```toml
format_version = 1

[[roots]]
name = "argon2"
features = []                 # 省略时使用默认 feature；语义同 cargo
all_features = false
no_default_features = false
deps = "auto"                 # none | auto | all | list，沿用 project 规则
version_policy = "latest"     # "latest" 或固定版本如 "0.6.0"
publish = true
```

- `archive add` 把 root 加入 catalog；`archive update` 检查 crates.io 上的最新版本并更新版本策略解析结果（或由 `sync` 自动检查）；`archive sync` 下载缺失版本并增量同步。
- 当前 `project init --manifest-path` 面向本地 Cargo 项目；归档模式需要新增源码获取层：按固定版本下载/解包 `.crate` 到缓存，或构造一个合成的 Cargo workspace/manifest，把目标 crate 作为本地成员或依赖来解析和生成 rustdoc JSON。要为每个 root 固定并提交 `Cargo.lock`，保证重建可复现。
- root crate 的 feature 优先使用 catalog 显式配置；未配置时可读取 crate 的 `[package.metadata.docs.rs]`（`all-features` / `no-default-features` / `features` / `rustdoc-args`）作为归档默认值，并记录实际使用的策略和 `resolved_features`。依赖 crate 仍按第 7 节从 `cargo metadata` 的 resolve node 取得 exact feature 集。
- 归档模式新增的 CLI 规格（可在阶段 5 实现）：

  ```text
  rustdoctor archive add <crate>[@version] [--features ...] [--deps ...]
  rustdoctor archive update [--crate <spec>] [--dry-run]
  rustdoctor archive sync [--crate <spec>]... [--force]
  rustdoctor archive translate [--crate <spec>]... [--backend ...] [--limit N] ...
  rustdoctor archive status [--json]
  rustdoctor archive review list|set|clear [与 project review 相同选项]
  rustdoctor archive map --root <root> --out <map.json> [--strict]
  rustdoctor archive site build --out <site-dir> [--root <root>]... [--versions latest|all|...]
  ```

- `archive map` 按 root 生成该 root 选中 crate 的单 map，再由 site build 调用 patched rustdoc 生成 HTML；不要把不同 root、不同版本的冲突集强行混成一张全局 map。共享的 `crates/` 和 `manual/` 是数据源，map 是每个 root 构建时的派生产物。
- Git 提交内容：`catalog.toml`、`projects/*/manifest.json`、`projects/*/Cargo.lock`、`crates/**/units.jsonl`、`crates/**/auto.jsonl`、`manual/**/*.jsonl`。**不要提交** `target/`、原始 rustdoc JSON、`projects/*/translations.map.json`、`site/` 和动作缓存。
- 旧版本保留策略由 catalog 配置；默认保留数据目录供回滚和重建，Git 历史本身就是归档。需要长期保存历史 HTML 时，定期把 `site/` 打包上传到 GitHub Releases，而不是提交进 Git。Pages 具体发布哪些版本可由 `archive site build --versions` 控制（例如只发布 latest 和最近若干版本）。

### 15.3 GitHub Actions 工作流划分

建议新仓库准备三条工作流：

#### 1. `validate.yml`（Pull Request 校验）

触发：`pull_request` 修改 `catalog.toml`、`manual/**`、`projects/**`、`crates/**/units.jsonl` 等数据文件时。

- 不读取 LLM API Key，不调用翻译模型，不执行写数据操作。
- 运行 `archive status`、`archive map --strict`（或针对受影响 root）、受影响 crate 的文档构建和 `check-html`。
- 把 stale/obsolete manual、非法 `source_hash`、map 冲突作为失败或 PR 注释/check 输出，便于人工在合并前修复。
- `permissions: contents: read` 即可；来自 fork 的 PR 不应获得 secrets。缓存只恢复不写入（低信任触发器不能写默认分支缓存，避免缓存污染）。
- 合并进默认分支后由 `deploy-pages.yml` 重建站点，**不触发翻译**。

#### 2. `sync-translate.yml`（定时更新与翻译）

触发：`schedule`（例如每天一次）+ `workflow_dispatch`。建议设置：

```yaml
concurrency:
  group: rustdoctor-sync
  cancel-in-progress: false
```

任务拆分建议：

1. **`generate` job（无翻译密钥）**
   - checkout 归档仓库和固定版本的 rustdoctor（tag/commit，或预编译 CLI）；
   - 安装固定版本的 Linux rustdoc（优先下载 patched rustdoc 的预编译 release，不在 Actions 里编译整个 Rust 编译器）；
   - 检测 catalog 新版本、下载/缓存 crate 源码，`archive update/sync --force?` 增量生成 units；
   - 上传 units/同步计划 artifact 给下一个 job。
2. **`translate` job（唯一持有 LLM 密钥的 job）**
   - 只接收 units/数据 artifact，不运行第三方 crate 的 `build.rs`，避免恶意 crate 构建脚本读取 API Key；
   - 使用远程 OpenAI 兼容 API 的 secrets（或在 self-hosted GPU runner 上运行本地模型），执行 `archive translate`、结构校验/eval；
   - `--limit` 控制单次调用量，失败记录 `status=error`，下次定时重试；中断时保留已完成记录；
   - 上传 auto 更新结果。
3. **`commit` job（最小 contents: write 权限）**
   - 合并 generate/translate 产物，校验后只写允许的数据路径；
   - 用 `github-actions[bot]` 身份提交，提交前 `git pull --rebase`，禁止 force push；无变化则跳过 commit；
   - 永远不修改 `manual/`（人工 PR 才可修改）；若与同时合并的人工改动冲突，应失败并保留现场，不能覆盖；
   - 注意：通过 `GITHUB_TOKEN` push 的 commit **不会触发新的 `push` workflow**；因此需要在同一个 workflow 或可复用 workflow 中继续 build/deploy，或显式 `workflow_dispatch`，不要依赖另一个 push 触发流程。
4. **`build-site` + `deploy` job**
   - `build-site` 无翻译密钥：checkout commit 后的代码，执行 `archive site build`、`check-html`，上传 Pages artifact；
   - `deploy` 使用 GitHub Pages 官方自定义工作流：`actions/configure-pages@v5`、`actions/upload-pages-artifact@v4`、`actions/deploy-pages@v4`；deploy job 配置 `environment: github-pages`、`permissions: pages: write` + `id-token: write` 和 `needs: build-site`；
   - 构建或 `check-html` 失败时不部署，GitHub Pages 保持上一次成功版本。

翻译模型选择：

- GitHub 标准 hosted runner 不适合运行本地 llama.cpp / Hy-MT 30B 模型。自动翻译使用远程 OpenAI 兼容 API，并把 Key 放进 GitHub Secrets；PR 校验和文档构建 job 不接触该 Key。
- 如果坚持本地 Hy-MT，使用带 GPU 的 self-hosted runner，或在本地跑 `archive translate` 后只把 `auto.jsonl` 提交/推送到仓库，GitHub Actions 只做 sync 校验和站点部署。

#### 3. `deploy-pages.yml`（人工修改合并后的发布）

触发：`push` 到默认分支（路径过滤 `catalog.toml`、`projects/**`、`crates/**/units.jsonl`、`crates/**/auto.jsonl`、`manual/**` 等）+ `workflow_dispatch`，也可以做成 `workflow_call` 供 `sync-translate.yml` 复用。

- 不调用翻译模型，不修改仓库数据。
- 执行 `archive map`、构建站点、`check-html`、上传并部署 Pages。
- 构建可复用缓存：每 crate 的 HTML 按 `(crate_key, doc_fingerprint, rustdoc_version, site_format_version)` 缓存，未变化的 crate 不重复生成；缓存键不包含 `target/` 这种会无限膨胀的内容，必要时可整份重建。
- 站点需放 `.nojekyll`，避免 Rustdoc 静态文件被 Jekyll 丢弃。

### 15.4 Pages 站点结构与限制

```text
site/
  index.html                          # crate 列表/版本列表/搜索入口
  crates.json                         # 站点索引元数据
  docs/
    argon2/
      0.6.0/
        ...                           # rustdoc 完整输出（index.html、static.files、search.index 等）
      latest/                         # 重定向或复制到当前发布版本
    password_hash/0.6.1/...
    phc/0.6.1/...
```

- 每个 root 构建时使用 `archive map --root <root>` 生成的 map，生成其 HTML 后放到 `site/docs/<crate>/<version>/`；不同版本目录隔离静态文件，避免 rustdoc 版本变化时资源互相覆盖。
- rustdoc 的跨 crate 链接和依赖页面/静态资源要纳入站点目录设计；不能只检查单个 crate 的 HTML。`check-html` 必须运行在最终组装好的整个 `site/` 上（或至少覆盖每个 root 子树及 landing page 链接）。
- 处理 GitHub Pages 的项目站点 base path（`https://<user>.github.io/<repo>/`）或自定义域名的差异；提交前用 CI 验证相对链接和重定向。
- 版本发布策略：Pages 默认发布 `latest` 和最近 N 个版本，旧版本 HTML 通过 `Releases` 快照或按需重建；数据归档在 Git，不因为 Pages 裁剪旧 HTML 而丢失译文。
- 根据 GitHub 文档，GitHub Pages 的关键限制：发布站点不超过 **1 GB**；部署步骤超过 **10 分钟**可能超时；源仓库建议不超过 **1 GB**；月带宽软限制 **100 GB**；使用自定义 GitHub Actions 构建发布不受“每小时 10 次构建”的软限制约束。因此绝不能把 `target/`、rustdoc JSON 和累积的 HTML 提交到 Git。
- Pages 部署配置可参考：

  ```yaml
  deploy:
    needs: build-site
    runs-on: ubuntu-latest
    environment:
      name: github-pages
      url: ${{ steps.deployment.outputs.page_url }}
    permissions:
      pages: write
      id-token: write
    steps:
      - id: deployment
        uses: actions/deploy-pages@v4
  ```

### 15.5 CI 操作与安全约束

- **版本固定**：归档仓库固定 rustdoctor 版本、Rust toolchain、patched rustdoc release 和每个 root 的 `Cargo.lock`；缓存 key 包含 lockfile 和工具版本。优先使用预编译的 Linux patched rustdoc，避免在 Actions 中构建 rustc。
- **权限最小化**：每个 job 单独声明 `permissions`；只有 `commit` job 需要 `contents: write`，只有 `deploy` job 需要 `pages: write` + `id-token: write`，其余 job `contents: read`。Secrets 只在默认分支的 `schedule`/`workflow_dispatch` 可用。
- **并发与冲突**：所有会改数据的 workflow 使用同一个 `concurrency` group 且 `cancel-in-progress: false`；bot commit 前 rebase，不 force push；人工改动走 PR，避免直接在浏览器编辑 bot 生成文件。
- **失败策略**：sync 解析/生成失败时保留旧 manifest 和旧数据；翻译部分失败时保留已完成 auto 和 error 状态，下一次重试；站点构建/`check-html` 失败时跳过 deploy，保留上一次 Pages 版本。`map --strict` 可以作为 PR 或发布 gate；定时自动发布若使用非 strict 模式，应把 stale/conflict 汇总为 Actions summary/issue，避免静默忽略。
- **安全审查**：构建第三方 crates 的 job 不持有 LLM key；actions 尽量固定到 commit SHA；不要在不信任的 PR 上执行 secrets；对公开仓库需注意 crate `build.rs` 的任意代码执行风险，评估使用 ephemeral runner 或隔离 job。
- **归档与体积**：`crates/` 下的 JSONL 是人类可读、可 diff、单文件较小的源数据，适合 Git；如果长期跟踪大量版本导致仓库接近 1 GB，按策略停止保存过老版本的 units/auto，或为历史数据启用压缩/Release 归档。站点 HTML 不进入 Git。

### 15.6 阶段 5 验收场景

1. 新归档仓库初始化 `catalog.toml`，`archive add argon2` 后能发现并生成 root 和依赖 crate 的 units。
2. 定时 workflow 在无人工干预下检查到新版本、只重翻变化条目、生成新 auto、commit 并成功部署 Pages；重复运行不重复调用模型。
3. 人工通过 PR 修改 `manual/argon2.jsonl`：校验 workflow 不调用翻译 API，合并后 Pages 只重新构建并发布，人工文件保持不变。
4. 上游更新使部分 manual 变 stale：PR/Status 能看到 stale 列表，旧 manual 未被覆盖；人工确认新译文后再发布。
5. 站点在 GitHub Pages 项目路径下可访问，`index.html`、各版本 rustdoc 页面、静态资源和站内链接通过 `check-html`；发布站点大小和部署时间在 Pages 限制内。
6. workflow 失败时（crate 构建失败、翻译失败、`check-html` 失败）不会破坏已有数据或覆盖上一个成功的 Pages 部署。

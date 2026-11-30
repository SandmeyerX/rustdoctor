# rustdoctor

Rust doctor? No, rustdoc-tor

一个为 rustdoc 生成的文档本地化工具，翻译者只需要专注与我们特定的 JSON 格式，就能生成与 rustdoc 渲染的完全一致的 HTML！支持 AI 翻译，从设计之初就致力于集成本地翻译 SLM 自动化翻译流程，详见[推荐的本地翻译模型](#推荐的本地翻译模型)

## 快速使用

### rustdoctor

从 release 下载可执行文件

或者，你也可以自行编译：
需要 nightly 版本
TODO

### rustdoc

推荐从 release 下载预编译的工具链

或者，你也可以从我的 fork 自行编译
TODO

### 流程

1. 提取翻译单元

2. 翻译

3. 生成译文到原文的映射

4. 生成 HTML 文档

std/core 的 Keywords 与 Attributes 页面不在 rustdoc JSON 中，提取时需要额外传入
`--builtin-docs <rust>/library/core/src`，例如：

```bash
cargo run -- extract --json-dir samples/std --builtin-docs rust/library/core/src --out samples/units/std.jsonl
```

调试 rustdoc 的 map 加载与 miss 时设置 `RUSTDOCTOR_DEBUG=1`。

## 推荐的本地翻译模型

Hy-MT3-30B-A3B
TODO

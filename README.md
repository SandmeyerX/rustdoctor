
# Rustdoctor

## 26.11.20
我有个想法：得益于 rustdoc，Rust 有很强大的文档并且可以在本地浏览，可问题是 std 和其他 crate 的文档一般是英文的，不利于其他母语者阅读。我在想能不能以某种方式先把需要本地化的库文档在本地构建，然后以某种方式提取出待翻译文本和必要的上下文，再请求 LLM（我会优先考虑本地翻译小模型）进行翻译，最后再利用 rustdoc 构建成 html 阅读。

需要解决三个问题：

1. 语义提取

2. 结构保留

3. 增量更新

我们需要找一个规模较小的 crate 来研究 rustdoc 输出的 json / html 格式
这里选择了 [ryu](https://github.com/dtolnay/ryu)

生成 HTML：

```bash
cargo add ryu
cargo doc --package ryu --target-dir ./my-docs

# 在浏览器打开
start my-docs/doc/ryu/index.html
```

生成 JSON：

```bash
cargo +nightly doc -Z unstable-options --output-format json --package ryu --target-dir ./docs-json
```

## Pipeline

Input
 |
DocExtractor
 |
Engine
 |
HTML

## 26.11.21
根据 [Rust 编译器开发指南](https://rustc-dev-guide.rust-lang.org/rustdoc.html) 的描述，把 Rust 仓库拉下来了，先尝试把 rustdoc 构建起来：

由于 `rustdoc` 依赖 `rustc` 和 std，在构建前先xia相关开发工具配置
```bash
> ./x setup tools
error: uv trampoline failed to spawn Python child process
  Caused by: entity not found (os error 2)
```
开发文档推荐的方式似乎在我对 pwsh 不太行，看了 `./x` 就是调用了 `x.py`，不妨直接用 `uv run`：

```bash
uv run x.py setup tools
```
```bash
downloading https://rsproxy.cn/dist/2026-11-10/rust-std-beta-x86_64-pc-windows-msvc.tar.xz
################################################################################################################ 100.0%
downloading https://rsproxy.cn/dist/2026-11-10/rustc-beta-x86_64-pc-windows-msvc.tar.xz
################################################################################################################ 100.0%
downloading https://rsproxy.cn/dist/2026-11-10/cargo-beta-x86_64-pc-windows-msvc.tar.xz
################################################################################################################ 100.0%
extracting D:\dev\OSP\rustdoctor\rust\build\cache\2026-11-10\rust-std-beta-x86_64-pc-windows-msvc.tar.xz
extracting D:\dev\OSP\rustdoctor\rust\build\cache\2026-11-10\rustc-beta-x86_64-pc-windows-msvc.tar.xz
extracting D:\dev\OSP\rustdoctor\rust\build\cache\2026-11-10\cargo-beta-x86_64-pc-windows-msvc.tar.xz
Building bootstrap
    Updating `ustc` index
  Downloaded cc v1.2.62 (registry `ustc`)
  Downloaded clap v4.5.20 (registry `ustc`)
 
  ... Downloaded proc-macro2 v1.0.89 (registry `ustc`)
   Compiling windows-link v0.2.1
  Compiling proc-macro2 v1.0.89
15

 To get started, try one of the following commands:
- ... `x.py check`
- .py build`
- `x.py test tests/rustdoc*`
- `x.py test src/tools/clippy`
- `x.py test src/tools/miri`
- `x.py test src/tools/rustfmt`
For more suggestions, see https://rustc-dev-guide.rust-lang.org/building/suggested.html

NOTE: the `tools` profile sets up the `stage2` toolchain (use `rustup toolchain link 'name' build/host/stage2` to use rustc)
`x.py` will now use the configuration at D:\dev\OSP\rustdoctor\rust/src/bootstrap/defaults/bootstrap.tools.toml
Build completed successfully in 0:02:01
```


## 26.11.25

跑通了整个流程，但是 extract 有遗漏

qwen2.5-instruct-7B 的效果还行：

![image-20261125170428812](assets/image-20261125170428812.png)

![image-20261125170517010](assets/image-20261125170517010.png)

 MT-Hy2-1.7B 的对提示词的遵循不太好：

![image-20261125163646479](assets/image-20261125163646479.png)



## 发现


有惊无险编译成功。
所有的编译产物应该都保存在 `/build`
bootstrap 让我想起了 Tsoding 有期视频说过，编程语言要想实现自举，首先得先用另门语言“引导”，也就是 bootstrap，这个词似乎还和早期的计算机有关，感觉蛮有趣的，有空了解一下。

快速检测一下 `rustdoc` 有没有编译错误：
```bash
uv run x.py check rustdoc
```


这将 clone 一些 submodule，并下载一堆 `ci-rustc` `ci-llvm` 等产物，不清楚这些是什么。Rustdoc 除了生成 HTML，还支持输出 JSON 格式的文档数据。
```bash
> uv run x.py check rustdoc
Building bootstrap
    Finished `dev` profile [unoptimized] target(s) in 1.12s
Checking stage1 compiler artifacts (stage0 -> stage1, x86_64-pc-windows-msvc)
    Finished `release` profile [optimized] target(s) in 5.21s
Checking stage1 rustdoc (stage0 -> stage1, x86_64-pc-windows-msvc)
    Finished `release` profile [optimized] target(s) in 2.39s
Build completed successfully in 0:00:16
```

一切正常，很好，感谢 Rust ！我几乎没有为环境配置问题头疼...


https://doc.rust-lang.org/rustdoc/unstable-features.html#json

有惊无险编译成功。https://github.com/rust-lang/rust/issues/76578
https://doc.rust-lang.org/nightly/nightly-rustc/rustdoc_json_types/struct.Crate.html

但问题是：不支持从 json 再生成 html

我的想法是先通过 JSON 拿到必要信息，再从 HTML 提取待翻译文本并用译文替换
https://rustc-dev-guide.rust-lang.org/rustdoc-internals/rustdoc-html-test-suite.html

社区有相关讨论：[internals.rust-lang.org/t/pre-rfc-localization-for-rustdoc](https://internals.rust-lang.org/t/pre-rfc-localization-for-rustdoc/3190/)

发现 rustdoc 内部源码中，JSON 以及 HTML 后端的上游都是 clean AST
或许我们无需解析 JSON 与 HTML，直接修改源码，在 AST 构建完成、运行 HTML render 之前修改 AST 中的相关字段

根据开发文档的介绍：
[rustc-dev-guide.rust-lang.org/rustdoc](https://rustc-dev-guide.rust-lang.org/rustdoc.html)
把 rust 仓库拉下来，最好让 commit hash 与 nightly 版本一致
rustdoc 二进制入口：src/tools/rustdoc/ 实际上也是调下面的库
lib crate 入口：src/librustdoc/

---

Bilibili 的翻译模型 Index-Translate 据说效果不错
9B 参数 支持 GGUF llama.cpp 推理
[index-translate 官网](https://index-translate.bilibili.com/site/home.html)

[huggingface.co/collections/IndexTeam/index-translate](https://huggingface.co/collections/IndexTeam/index-translate)


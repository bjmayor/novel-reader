# 小说阅读器（novel-reader）

本地 TXT 小说阅读器，Rust + egui/eframe 0.37 写的桌面应用（macOS / Windows / Linux）。

## 使用

```sh
cargo run --release -- /path/to/小说.txt   # 或直接启动后点「打开」、把 txt 拖进窗口
```

- 自动识别编码：UTF-8 / GBK(GB18030) / UTF-16（带 BOM）；显示乱码时可在「设置 → 文字编码」手动切换
- 自动识别章节（第N章/回/卷、序章、楔子、番外…），并合并只有标题的卷名；没有章节标题的书按约 1 万字分段
- 书架：自动记住每本书读到哪里（换章立即保存，滚动位置每 2 秒保存一次），下次启动自动打开上次的书
- 目录（可按章节号筛选）、全书搜索（结果高亮，点击跳转）
- 字号 / 行距 / 段距 / 版面宽度 / 首行缩进；白纸、羊皮纸、护眼绿、夜间四种背景
- 正文字体：黑体、宋体、楷体、仿宋（从系统里找），或指定字体文件
- 快捷键：空格/PageDown 翻页（章末自动进入下一章）、←/→ 换章、⌘F 搜索、⌘O 打开、⌘+/- 字号、F11 全屏

存档位置：macOS `~/Library/Application Support/novel-reader/library.json`

## 实现要点

- 整本书解码成一个 `String`，章节只存字节区间；界面只排版当前章，实测 13MB、1750 章的 TXT 打开约 35ms、全书搜索约 3ms
- 中文界面字体靠 eframe 0.37 自带的 `system_fonts`（fontique）系统字体回退，不打包任何字体
- `cargo test`：章节识别、编码识别、超长章节切分等单元测试；
  `NOVEL=path.txt cargo test --release real_file -- --ignored --nocapture` 用真实文件测速

## 构建

需要 Rust 1.85 以上（edition 2024）。Linux 上的文件选择对话框走 xdg-desktop-portal。

```sh
cargo build --release      # 产物在 target/release/novel-reader
cargo test
```

## 许可证

MIT

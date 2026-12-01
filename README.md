# 小说阅读器（novel-reader）

本地 TXT 小说阅读器。几十 MB、几千章的 TXT 也能秒开，编码、章节、广告都自动处理，打开就能读。

Rust + egui/eframe 0.37 写的桌面应用，支持 macOS / Windows / Linux。

## 下载

到 [Releases](https://github.com/bjmayor/novel-reader/releases) 下载对应系统的安装包。应用没有付费开发者签名，第一次打开的方法见发布页说明。

## 功能

- **秒开大文件**：实测 13MB、1750 章的 TXT 打开约 0.1 秒，全书搜索约 3 毫秒
- **自动识别编码**：UTF-8 / GBK(GB18030) / UTF-16；显示乱码时可在「设置 → 文字编码」手动切换（含 Big5）
- **自动识别章节**：第N章/节/回/卷、序章、楔子、番外、尾声（简繁体都认），只有标题的卷名会并进下一章；没有章节标题的书按约 1 万字分段
- **广告净化**：隐藏“请记住本站域名”、网址、求票等无关内容，可添加自定义屏蔽词；每章末尾会显示净化了几处
- **去掉重复段落**：网上下载的 TXT 常把一章开头又贴一遍在章末，自动识别并去掉（忽略标点差异，作者自己重复的短句不受影响）
- **修复断行**：自动检测按固定字数硬换行的文件并拼回完整段落（作者有意的短行不会被合并）
- **繁简转换**：整本书转成简体或繁体（OpenCC 词库，“头发”→“頭髮”这类一对多也能转对）
- **划线与笔记**：拖动鼠标选中文字，四种颜色划线、写笔记、复制；笔记面板按章节列出，点击跳回原文，可导出 Markdown。改繁简、净化设置后划线不会丢
- **语音朗读**：点「🔊 朗读」从屏幕顶上读起，或选中文字后「从这里朗读」。正在读的句子会标出来、页面自动跟着翻，读完一章接着读下一章；可暂停、上一句/下一句、调语速、定时关闭（15–90 分钟或读完本章）。声音可选：
  - 系统声音（免费、不用联网；macOS 用自带的婷婷/美佳等，Windows 用系统语音，Linux 需装 espeak-ng）
  - Edge 在线声音（免费、需联网；晓晓、云希等）
  - AI 声音（自己填 Key，按字数向服务商付费）：OpenAI 兼容接口（默认硅基流动 CosyVoice2）、Azure 语音、MiniMax、豆包（火山引擎 V3）
  - 在线声音出错（断网、Key 不对、余额不足）时自动改用系统声音接着读，也可以关掉
- **书架**：自动记住每本书读到哪里，换章立即保存；下次启动自动打开上次的书
- 目录（可按章节号筛选）、全书搜索（结果高亮，点击跳转）
- 字号 / 行距 / 段距 / 版面宽度 / 首行缩进；白纸、羊皮纸、护眼绿、夜间四种背景
- 正文字体：黑体、宋体、楷体、仿宋（从系统里找），或指定字体文件
- 快捷键：空格/PageDown 翻页（章末自动进入下一章；朗读时空格是暂停/继续）、←/→ 换章、⌘F 搜索、⌘O 打开、⌘+/- 字号、F11 全屏

存档位置（笔记在同目录的 `notes/` 里，朗读设置和 Key 在同目录的 `tts.json`，只有自己能读）：macOS `~/Library/Application Support/novel-reader/library.json`，
Windows `%APPDATA%\novel-reader\data\library.json`，Linux `~/.local/share/novel-reader/library.json`。

## 从源码运行

需要 Rust 1.85 以上（edition 2024）。

```sh
cargo run --release -- /path/to/小说.txt   # 或启动后点「打开」、把 txt 拖进窗口
cargo test
```

打包：

```sh
./scripts/package-macos.sh       # macOS 通用版 .app + .dmg（输出到 dist/）
python3 assets/make_icon.py      # 重新生成图标（需要 Pillow）
```

推送 `v*` 标签会由 GitHub Actions 自动打包 macOS / Windows / Linux 并发布到 Releases。

## 实现要点

- 打开时在后台线程一次性完成：解码 → 繁简转换 → 分章 → 逐章净化与断行修复，生成“处理后的正文”。
  目录、搜索、进度都基于它，章节只存字节区间；界面只排版当前章，所以书再大翻页也不卡
- 中文界面字体靠 eframe 0.37 自带的 `system_fonts`（fontique）系统字体回退，不打包任何字体
- 存档先写临时文件再改名，强制退出也不会丢进度或损坏存档
- 朗读：本章按句切分；后台线程预合成后两句，按顺序交给 rodio 播放，界面只收“正在读第几句”的事件。各家声音统一成“一句文字 → 一段音频”，系统声音也是先合成成 WAV 再播（macOS `say`、Windows `System.Speech`、Linux `espeak-ng`），所以高亮、跳句、定时对所有声音都一样

## 许可证

MIT。繁简转换使用 [ferrous-opencc](https://github.com/apoint123/ferrous-opencc)（Apache-2.0）及 OpenCC 词库。

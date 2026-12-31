# 小说阅读器（novel-reader）

本地 TXT 小说阅读器，也能看 EPUB 和 PDF。几十 MB、几千章的 TXT 也能秒开，编码、章节、广告都自动处理，打开就能读。

Rust + egui/eframe 0.37 写的桌面应用，支持 macOS / Windows / Linux。

## 下载

到 [Releases](https://github.com/bjmayor/novel-reader/releases) 下载对应系统的安装包。macOS 版已签名并经苹果公证，可以直接打开；Windows / Linux 第一次打开的方法见发布页说明。

Mac 上也可以用 Homebrew 装：`brew install --cask bjmayor/tap/novel-reader`。主页：<https://apps.dailygearpicks.com/novelreader/>

（发新版后记得更新 [bjmayor/homebrew-tap](https://github.com/bjmayor/homebrew-tap) 里 `Casks/novel-reader.rb` 的版本号和 sha256。）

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
  - 本地 AI 声音（免费、不用联网；Pokka Mini 模型在本机合成，比系统声音自然。第一次用时在「声音…」里点「下载模型」，约 143 MB，只要一次；中文一个女声，英文 11 个音色）
  - Edge 在线声音（免费、需联网；晓晓、云希等）
  - AI 声音（自己填 Key，按字数向服务商付费）：OpenAI 兼容接口（默认硅基流动 CosyVoice2）、Azure 语音、MiniMax、豆包（火山引擎 V3）
  - 在线声音出错（断网、Key 不对、余额不足）时自动改用系统声音接着读，也可以关掉
  - 英文句子自动换英文音色读（系统声音默认 Samantha，Edge 默认 Ava，可在「声音…」里换）
  - **朗读内容**可选（朗读条上的下拉框，或「声音…」里）。读译文时用双语对照的翻译，没翻的会先翻好本章再读，正在读的句子在译文里标出来：
    - 只读原文：书里写的是什么就读什么
    - 只读英文（练听力）：英文段落读原文、中文段落读它的英文译文
    - 先中文后英文 / 先英文后中文：每一段两种语言都读，一段读完再读下一段。中文段落读原文加英文译文，外文段落读原文加中文译文；翻译失败的段落只读原文，不会漏。选中一段话“从这里朗读”时从选中的那句读起
- **PDF**：按原样逐页显示（连续滚动，可缩放、夜间反色），目录用 PDF 自带的书签（没有书签就列出每一页），全书搜索、划线笔记、导出、朗读都和 TXT 一样能用（读完一页接着读下一页）。加了密码的 PDF 会请你输入密码；扫描版 PDF 只有图片，能看，但不能选字、搜索、朗读
- **EPUB**：按书自带的目录分章，排版、字号、主题、搜索、划线笔记、朗读、繁简转换都和 TXT 一样；只显示文字，图片显示成“［插图］”。从 TXT 转来、目录不可用的 EPUB 会按 TXT 的方式自动识别章节。有版权保护（DRM）的书打不开（比如 Apple Books 商店、Kindle 买的书）
- **从“图书”App 导入**（macOS）：书架上点「从“图书”App 导入」，列出“图书”App 里的 EPUB 和 PDF，勾选后加到书架。书不复制，直接打开“图书”App 里的文件；第一次系统会问是否允许访问其他 App 的数据，点“允许”。商店买的书有版权保护，会标出来、不能选
- **双语对照**：点「🌐 双语」，每段下面显示译文（外文配中文、中文配英文），可以对照着学英语。只翻正在看的几屏，译文存在本机，同一段只翻一次。翻译用：
  - 系统翻译（macOS 26 或更新；免费、不联网）：第一次用时上方会提示，点「下载语言包」，在系统弹出的窗口里点“下载”（只要一次）
  - AI 翻译（自己填 Key，按字数付费）：任何 OpenAI 兼容接口，例如硅基流动、DeepSeek
  - PDF 暂不支持
- **查词典**（macOS）：双语对照时单击译文里的词、或双击原文里的词，弹出系统词典的释义（离线；“词典”App 里勾了“牛津英汉汉英词典”的话英文词给中文释义）；选中一段文字后菜单里也有「📖 查词典」
- **书架**：自动记住每本书读到哪里，换章立即保存；下次启动自动打开上次的书
- 目录（可按章节号筛选）、全书搜索（结果高亮，点击跳转）
- 字号 / 行距 / 段距 / 版面宽度 / 首行缩进；白纸、羊皮纸、护眼绿、夜间四种背景
- 正文字体：黑体、宋体、楷体、仿宋（从系统里找），或指定字体文件
- 快捷键：空格/PageDown 翻页（章末自动进入下一章；朗读时空格是暂停/继续）、←/→ 换章（PDF 换页）、⌘F 搜索、⌘O 打开、⌘+/- 字号（PDF 缩放）、F11 全屏

存档位置（笔记在同目录的 `notes/` 里，朗读设置和 Key 在同目录的 `tts.json`、翻译设置在 `translate.json`，只有自己能读；`translations/` 是双语译文、`pdf-text/` 是 PDF 文字缓存、`models/` 是本地 AI 声音的模型，都可以随时删）：macOS `~/Library/Application Support/novel-reader/library.json`，
Windows `%APPDATA%\novel-reader\data\library.json`，Linux `~/.local/share/novel-reader/library.json`。

## 从源码运行

需要 Rust 1.89 以上（edition 2024）。

```sh
./scripts/fetch-pdfium.sh mac-univ pdfium   # 第一次：下载 PDF 组件到 pdfium/（Windows 用 win-x64，Linux 用 linux-x64）
./scripts/build-translate-helper.sh          # macOS：编译系统翻译小助手到 target/（双语对照用，需要 Xcode 26）
cargo run -- /path/to/小说.txt              # 或启动后点「打开」、把 txt / epub / pdf 拖进窗口
cargo test
```

调试构建会自动从仓库的 `pdfium/` 加载 PDF 组件；release 构建从可执行文件旁边（macOS 是 `.app/Contents/Frameworks`）加载，也可以用环境变量 `NOVEL_READER_PDFIUM=<目录>` 指定。找不到时只有 PDF 打不开，TXT 不受影响。

打包：

```sh
./scripts/package-macos.sh       # macOS 通用版 .app + .dmg（输出到 dist/）；钥匙串里有 Developer ID 证书就签名，设置 NOTARY_KEY 等就公证（见脚本开头）
python3 assets/make_icon.py      # 重新生成图标（需要 Pillow）
```

推送 `v*` 标签会由 GitHub Actions 自动打包 macOS / Windows / Linux 并发布到 Releases。

## 实现要点

- 打开时在后台线程一次性完成：解码 → 繁简转换 → 分章 → 逐章净化与断行修复，生成“处理后的正文”。
  目录、搜索、进度都基于它，章节只存字节区间；界面只排版当前章，所以书再大翻页也不卡
- 本地 AI 声音：用 [Pokka](https://github.com/bgub/pokka) 的纯 Rust 推理库 `pokka-core`（Apache 2.0，git 依赖锁定提交），模型按需下载到数据目录的 `models/`，不打进安装包。很短的句子（“好。”）模型会停不下来，4 个字以内的限制长度并在静音处截断；模型没有语速参数，语速用不变调的变速（WSOLA）实现。开发时可以用 `NOVEL_READER_POKKA=<模型目录>` 指定模型
- 中文界面字体靠 eframe 0.37 自带的 `system_fonts`（fontique）系统字体回退，不打包任何字体
- 存档先写临时文件再改名，强制退出也不会丢进度或损坏存档
- PDF：用 [PDFium](https://pdfium.googlesource.com/pdfium/)（[pdfium-render](https://github.com/ajrcarey/pdfium-render) + [pdfium-binaries](https://github.com/bblanchon/pdfium-binaries) 预编译库，运行时加载）。每页当成一“章”、整页文字当成一“段”装进和 TXT 一样的结构，所以目录、搜索、划线、朗读都复用同一套逻辑；页文字和 PDFium 的字符序号一一对应，划线直接按字符框画。页面图片在后台线程按需渲染，只保留屏幕附近几页
- EPUB：解压（或直接读 Apple Books 那种解压好的文件夹），按阅读顺序把每个网页转成“每段一行”的文字，按 EPUB 3 目录页或 EPUB 2 的 toc.ncx 分章（支持一个文件里有多章的锚点），然后和 TXT 走同一套净化、繁简、排版。XHTML 用自己写的宽松分词器解析，不认识的实体、没闭合的标签都不会报错。目录几乎没用（一大半正文挤在一章里）时，保留原文换行按 TXT 处理
- 双语对照：译文不进正文，只在排版时画在段落下面，所以选字、划线、搜索、朗读都不受影响。按屏幕顶上那段往后约 30 段分批翻译（一批最多 16 段），缓存键是“翻译方式 + 目标语言 + 原文”的哈希。系统翻译是一个常驻的 Swift 小助手（`helpers/translate.swift`，用 Translation 和 NaturalLanguage 框架），通过标准输入输出一行一个 JSON 通信；AI 翻译把一批段落编号成 `[1] …` 一次发给模型，再按编号切回来
- 朗读：本章按句切分；后台线程预合成后两句，按顺序交给 rodio 播放，界面只收“正在读第几句”的事件。各家声音统一成“一句文字 → 一段音频”，系统声音也是先合成成 WAV 再播（macOS `say`、Windows `System.Speech`、Linux `espeak-ng`），所以高亮、跳句、定时对所有声音都一样

## 许可证

MIT。繁简转换使用 [ferrous-opencc](https://github.com/apoint123/ferrous-opencc)（Apache-2.0）及 OpenCC 词库。安装包里附带的 PDFium 是 BSD-3-Clause 等许可，许可证文件随库一起放在 `PDFium-licenses/`。

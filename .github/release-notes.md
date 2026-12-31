## 下载

| 系统 | 文件 |
|---|---|
| macOS（Apple 芯片和 Intel 通用，macOS 11+） | `novel-reader-*-macos-universal.dmg` |
| Windows 10/11（64 位） | `novel-reader-*-windows-x64.zip` |
| Linux（x86_64） | `novel-reader-*-linux-x64.tar.gz` |

## 第一次打开

macOS 版已经用苹果开发者证书签名并通过苹果公证，打开 dmg 把「小说阅读器」拖进「应用程序」就能直接用。
Windows 和 Linux 版没有签名，系统第一次会拦一下，按下面做一次就好：

- **Windows**：解压后双击「小说阅读器.exe」。如果出现“Windows 已保护你的电脑”，点 **更多信息 → 仍要运行**。
- **Linux**：解压后运行 `./novel-reader`。想用「系统声音」朗读的话，先装 espeak-ng（如 `sudo apt install espeak-ng`）；Edge、本地 AI 声音和 AI 声音不需要。

支持打开 TXT、EPUB、PDF。点「🌐 双语」可以在每段下面显示译文（Mac 上默认用系统翻译，需要 macOS 26，第一次用时点提示里的「下载语言包」就行；也可以填自己的 AI Key）。双语时单击译文里的英文单词（或双击原文里的词）可以查系统词典（macOS）。朗读的声音来源里有「本地 AI 声音」：免费、不用联网，比系统声音自然，第一次用时在「声音…」里点「下载模型」（约 143 MB，只要一次）。朗读时可以选「朗读内容」：只读英文（练听力），或者每段两种语言都读——先中文后英文、先英文后中文，各用各的音色。macOS 上还可以在书架点「从“图书”App 导入」，把“图书”App 里自己导入的 EPUB / PDF 加到书架（商店买的书有版权保护，打不开）。

PDF 组件（PDFium）已经包含在安装包里，不需要另外安装。Windows 请保持 `pdfium.dll` 和「小说阅读器.exe」在同一个文件夹；Linux 请保持 `libpdfium.so` 和 `novel-reader` 在同一个目录。

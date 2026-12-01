## 下载

| 系统 | 文件 |
|---|---|
| macOS（Apple 芯片和 Intel 通用，macOS 11+） | `novel-reader-*-macos-universal.dmg` |
| Windows 10/11（64 位） | `novel-reader-*-windows-x64.zip` |
| Linux（x86_64） | `novel-reader-*-linux-x64.tar.gz` |

## 第一次打开

这个应用没有付费的开发者签名，系统第一次会拦一下，按下面做一次就好：

- **macOS**：打开 dmg，把「小说阅读器」拖进「应用程序」。双击打开时如果提示“无法验证开发者”，到 **系统设置 → 隐私与安全性**，在下方点 **仍要打开**。
  （或者在终端运行：`xattr -dr com.apple.quarantine /Applications/小说阅读器.app`）
- **Windows**：解压后双击「小说阅读器.exe」。如果出现“Windows 已保护你的电脑”，点 **更多信息 → 仍要运行**。
- **Linux**：解压后运行 `./novel-reader`。想用「系统声音」朗读的话，先装 espeak-ng（如 `sudo apt install espeak-ng`）；Edge 和 AI 声音不需要。

PDF 组件（PDFium）已经包含在安装包里，不需要另外安装。Windows 请保持 `pdfium.dll` 和「小说阅读器.exe」在同一个文件夹；Linux 请保持 `libpdfium.so` 和 `novel-reader` 在同一个目录。

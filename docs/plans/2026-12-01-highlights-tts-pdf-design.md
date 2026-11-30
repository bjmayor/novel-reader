# 设计：划线笔记、语音朗读、PDF

日期：2026-12-01　状态：已确认，待实现

## 目标与范围

| 期 | 内容 | 版本 |
|---|---|---|
| 一 | TXT 划线与个人笔记（选字、划线、笔记面板、导出 Markdown） | v0.2 |
| 二 | 语音朗读：可切换的声音提供者（系统 / Edge / OpenAI 兼容 / Azure / MiniMax / 豆包） | v0.3 |
| 三 | PDF：按原样逐页显示（PDFium），并支持选字、划线、笔记、朗读 | v0.4 |

顺序理由：朗读和 PDF 都复用第一期的“选中文字 + 定位锚点”机制；PDF 要给每个平台打包原生库，改动最大，放最后。

不做：段评/社交评论、跨章划线、多设备同步、音频缓存、锁屏/耳机按键、PDF 表单与自带批注、OCR。

## 一期：划线与笔记（TXT）

### 交互
- 在正文上按住拖动选字（可跨段，限同一章）。自己实现选区：用 `Galley::cursor_from_pos` 把指针位置换算成 (段号, 字符序号)，自己画选区底色。
- 松开后在选区旁弹出工具条：划线（黄/绿/蓝/粉）、写笔记、复制、从这里朗读（二期接上）。
- 划线画成半透明荧光底色（`LayoutJob` 的 `background`），夜间主题降低亮度。
- 点击已有划线：改色 / 编辑笔记 / 删除。有笔记的划线末尾画小标记，悬停显示笔记。
- 新划线与旧划线重叠时合并为一条（取并集，笔记拼接）。

### 笔记面板
- 工具栏新增“笔记”，侧边面板（同目录）。按章分组：摘录、笔记、日期；点击跳转（复用 `Target::Para` 跳转逻辑）。
- 筛选：颜色、只看有笔记的。
- 导出 Markdown：`# 书名` → `## 章节` → `> 摘录` + 笔记，经 rfd 保存对话框写文件。

### 锚点
```rust
struct Anchor {
    chapter: usize,           // 章节序号
    para: usize,              // 段号（处理后正文）
    start: usize, end: usize, // 段内字符序号（char，不是字节）
    quote: String,            // 原文摘录（全文，用于校验与重定位）
}
// PDF（三期）：Anchor::Pdf { page, start_char, end_char, quote }
```
- 加载时：按位置取文字与 `quote` 比对；不符则在本章内搜索 `quote`（再不行，用前 12 字搜索并按长度截取）。
- 仍找不到：保留，标记“找不到原文”，面板中可见、可删。
- 因为正文会被净化/去重/繁简转换改动，所以不能只存字节偏移。繁简设置改变后，`quote` 也要经过同样的转换再搜索。

### 存储
- `BookRecord` 新增 `id: String`（首次记录时生成，随机 16 位十六进制），“重新定位”后不变。
- 笔记文件：`storage_dir/notes/<id>.json`，`{ highlights: [{ id, anchor, color, note, created, updated }] }`，与 `library.json` 一样先写临时文件再改名。
- 删除书架记录时询问是否同时删除笔记。

## 二期：语音朗读

### 播放流程
- 当前章按句切分：在 `。！？!?…` 及其后的闭引号处断开；超过 150 字的句子在逗号处再切。句子以 (段号, 段内字符区间) 表示，用于高亮。
- 起点：屏幕上第一段，或右键/工具条“从这里朗读”。
- 队列：播放当前句，后台线程预合成后两句（在线声音单句约 1–2 秒）。
- 正在读的句子高亮，页面自动滚动保持可见；章末自动进入下一章继续读。
- 底部播放条：播放/暂停、上一句/下一句、停止、语速、定时关闭（15/30/60 分钟、读完本章）。朗读中空格键 = 播放/暂停。
- 音频播放：`rodio`（mp3 解码走 symphonia）。

### 提供者接口
```rust
trait Provider: Send {
    /// 合成一句，返回可播放的音频（mp3/wav 字节）。
    fn synthesize(&self, text: &str, voice: &str, speed: f32) -> Result<Vec<u8>, TtsError>;
    fn voices(&self) -> Result<Vec<VoiceInfo>, TtsError>; // 不支持在线列表的返回内置推荐
}
enum TtsError { Network, Auth, Quota, BadRequest(String), Other(String) }
```
系统声音不返回音频而是直接播放，但同样逐句入队，回调“本句结束”，因此高亮/定时关闭通用。
语速在界面统一为 0.5×–2×，由各提供者换算。

### 各家接口（2026-11-30 查证）
| 提供者 | 接口 | 认证 | 语速 | 音频返回 | 音色列表 |
|---|---|---|---|---|---|
| 系统 | macOS AVSpeechSynthesizer / Windows / Linux speech-dispatcher（`tts` crate） | — | rate | 直接播放 | 系统列出 |
| Edge 免费 | `msedge-tts` crate（WebSocket，非公开接口） | — | rate % | mp3 | `get_voices_list()`（zh-CN 8 个，已实测可用） |
| OpenAI 兼容 | `POST {base}/v1/audio/speech` | `Bearer key` | speed 0.25–4 | 原始音频 | 无；内置推荐 + 手填 |
| Azure | `POST https://{region}.tts.speech.microsoft.com/cognitiveservices/v1`，SSML | `Ocp-Apim-Subscription-Key` + region | `<prosody rate>` | 原始音频 | `GET …/cognitiveservices/voices/list` |
| MiniMax | `POST https://api.minimax.cn/v1/t2a_v2`（国际：api.minimax.io） | `Bearer key`（已不需要 GroupId） | speed 0.5–2 | JSON，`data.audio` 为 hex；`base_resp.status_code==0` 成功 | `POST /v1/get_voice {"voice_type":"system"}` |
| 豆包/火山 | `POST https://openspeech.bytedance.com/api/v3/tts/unidirectional` | `X-Api-Key` + `X-Api-Resource-Id`（seed-tts-2.0 / 1.0） | speech_rate −50–100 | 连续 JSON 对象，`data` 为 base64 分片，结束 `code=20000000` | 无法用 Key 拉取；内置有声阅读音色 |

注意：
- OpenAI 的 `tts-1` / `gpt-4o-mini-tts` 将于 2027-01-06 停用；“OpenAI 兼容”主要面向硅基流动（`https://api.siliconflow.cn`，模型 `FunAudioLLM/CosyVoice2-0.5B`，音色如 `FunAudioLLM/CosyVoice2-0.5B:anna`）。
- 豆包旧版 V1 接口不支持 2.0 音色，只实现 V3。推荐音色：`zh_male_xuanyijieshuo_uranus_bigtts`（悬疑解说）、`zh_male_cixingjieshuonan_uranus_bigtts`（磁性解说男声）、`zh_female_wenroushunv_uranus_bigtts`（温柔淑女）等。
- 实现时以官方文档为准再核对一次；`api.minimaxi.com` 是否仍可用未核实。

### 设置
- “朗读”一栏：声音来源下拉；按来源只显示需要填的项（Key、地区、接口地址、模型、资源 ID）；音色下拉（在线拉取或内置）+ 手填；语速；“试听”按钮。
- “在线声音失败时改用系统声音”（默认开）。
- 注明 AI 声音按字数向服务商付费。
- Key 只存本机配置文件（`storage_dir/tts.json`，Unix 上权限 0600），不进仓库，只发往对应服务商。

### 出错
- 网络/5xx：重试一次，仍失败则暂停并提示；如开启回退则切到系统声音继续。
- 401/403 → “Key 不对或没有权限”；余额/配额错误 → “余额不足或超出额度”；音色与资源 ID 不匹配（豆包 45000000）→ 明确提示。

## 三期：PDF

### 引擎与打包
- `pdfium-render` 0.9 + bblanchon/pdfium-binaries（`pdfium-mac-univ`、`pdfium-win-x64`、`pdfium-linux-x64`），运行时动态加载。
- 位置：macOS `小说阅读器.app/Contents/Frameworks/libpdfium.dylib`（随 app 一起 codesign）；Windows `pdfium.dll` 与 exe 同目录；Linux `libpdfium.so` 与可执行文件同目录。开发时从 `PDFIUM_DIR` 或系统路径加载。
- 加载失败：只有 PDF 不可用并提示，TXT 不受影响。每个安装包约 +6MB。

### 显示
- 连续纵向滚动（像“预览”），翻页键按页跳。缩放：适合宽度（默认）/ 整页 / ⌘+/-。
- 只渲染可见页，前后各预渲染 1–2 页；后台线程按“缩放 × 屏幕像素比”渲染成纹理，离开范围的纹理释放。
- 夜间主题下可选“反色显示”。
- 目录：PDF 书签；无书签则列页码。搜索：PDFium 文本搜索，结果带页码与高亮矩形。
- 进度：页码 + 页内偏移，存入 `BookRecord`；书架显示页码进度。
- 只对 TXT 生效的设置（字号、行距、净化、繁简、编码）在打开 PDF 时变灰。

### 选字、划线、朗读
- PDFium 提供每个字的包围框：拖动时命中测试得到字符序号区间，画选区；划线画成页面上的半透明矩形。
- 锚点 `Pdf { page, start_char, end_char, quote }`，与 TXT 共用笔记面板和导出。
- 朗读：提取页面文字，去掉排版换行后按句切分；当前句用字符框高亮，读完自动滚到下一页。
- 扫描版（无文字）：可看，选字/搜索/朗读不可用并说明原因。加密 PDF：弹框输入密码。

## 测试与发版
- 单元测试（不联网）：锚点重定位（含繁简切换后）、断句、语速换算、各提供者请求拼装与响应解析（MiniMax hex、豆包分片、错误码）、划线合并、Markdown 导出。
- 联网测试 `#[ignore]`：每家一个，用环境变量提供 Key；Edge 无需 Key。
- PDF：仓库内放自己生成的小 PDF（无版权内容，含中文）；CI 下载 PDFium 后运行。
- 每期在真实书上手动验证 GUI，测试后恢复用户阅读设置与进度。
- 发版：v0.2 → v0.3 → v0.4；三期时 release 工作流为各平台下载并装入 PDFium。

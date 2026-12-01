//! PDF：用 PDFium 打开文件、取每页文字、渲染页面图片、取每个字的位置。
//!
//! 每一页当成一“章”、整页文字当成一“段”装进 [`Book`]，目录、搜索、划线笔记、
//! 朗读都复用 TXT 的逻辑。页文字和 PDFium 的字符序号一一对应（每个序号一个 char），
//! 所以划线位置就是 PDFium 的字符序号，可以直接取字符框来画。

use std::collections::VecDeque;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use eframe::egui::{ColorImage, Pos2, Rect};
use pdfium_render::prelude::*;

use crate::book::Book;

/// 页面上一个字的框，按页宽/页高归一化到 0–1，原点在左上角。
pub type CharBox = Rect;

// ---------------------------------------------------------------------------
// 动态库

static PDFIUM: OnceLock<Result<Pdfium, String>> = OnceLock::new();

/// PDFium 只能初始化一次，全程共用。
pub fn library() -> Result<&'static Pdfium, String> {
    PDFIUM.get_or_init(|| bind().map(Pdfium::new)).as_ref().map_err(Clone::clone)
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os("NOVEL_READER_PDFIUM") {
        dirs.push(PathBuf::from(d));
    }
    if let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        dirs.push(exe.join("../Frameworks")); // macOS .app
        dirs.push(exe.clone());
        dirs.push(exe.join("lib"));
    }
    #[cfg(debug_assertions)]
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("pdfium"));
    dirs
}

fn bind() -> Result<Box<dyn PdfiumLibraryBindings>, String> {
    for dir in search_dirs() {
        let p = Pdfium::pdfium_platform_library_name_at_path(&dir);
        if p.exists() {
            return Pdfium::bind_to_library(&p).map_err(|e| format!("PDF 组件加载失败：{e}"));
        }
    }
    Pdfium::bind_to_system_library().map_err(|_| {
        "找不到 PDF 组件（PDFium），所以打不开 PDF；TXT 不受影响。\n\n请重新下载完整的安装包。".to_string()
    })
}

// ---------------------------------------------------------------------------
// 打开

#[derive(Clone, Debug, PartialEq)]
pub struct Outline {
    pub title: String,
    pub page: usize,
    pub level: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    /// 每页大小（点）
    pub sizes: Vec<[f32; 2]>,
    /// 书签，按文档顺序
    pub outline: Vec<Outline>,
    /// 有没有任何文字（扫描版没有）
    pub has_text: bool,
}

pub struct Opened {
    pub book: Book,
    pub info: Info,
    pub doc: PdfDocument<'static>,
}

#[derive(Debug)]
pub enum OpenError {
    /// 加了密码；wrong = 给了密码但不对
    Password { wrong: bool },
    Other(String),
}

pub fn open(path: &Path, password: Option<&str>) -> Result<Opened, OpenError> {
    let pdfium = library().map_err(OpenError::Other)?;
    let doc = pdfium.load_pdf_from_file(path, password).map_err(|e| match e {
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
            OpenError::Password { wrong: password.is_some() }
        }
        PdfiumError::IoError(e) => OpenError::Other(format!("无法读取文件：{e}")),
        e => OpenError::Other(format!("这个 PDF 打不开（可能已损坏）：{e}")),
    })?;
    // 页面大小不用逐页加载
    let sizes: Vec<[f32; 2]> = match doc.pages().page_sizes() {
        Ok(r) => r.iter().map(|r| [r.width().value, r.height().value]).collect(),
        Err(_) => doc.pages().iter().map(|p| [p.width().value, p.height().value]).collect(),
    };
    if sizes.is_empty() {
        return Err(OpenError::Other("这个 PDF 没有页面。".into()));
    }
    // 取文字要逐页解析（约 7 毫秒一页），所以存一份缓存，下次打开同一个文件就快了。
    // 加了密码的不缓存，免得把受保护的内容明文留在硬盘上。
    let cache = password.is_none().then(|| cache_file(path)).flatten();
    let texts = match cache.as_ref().and_then(|c| load_cached(c, sizes.len())) {
        Some(t) => t,
        None => {
            let texts: Vec<String> = doc
                .pages()
                .iter()
                .map(|page| {
                    page.text()
                        .map(|t| clean_chars(&t.chars().iter().map(|c| c.unicode_value()).collect::<Vec<_>>()))
                        .unwrap_or_default()
                })
                .collect();
            if let Some(c) = &cache {
                store_cached(c, &texts);
            }
            texts
        }
    };
    let mut outline = outline(&doc, sizes.len());
    fix_targets(&mut outline, &texts, |p| renders_blank(&doc, p));
    let titles = page_titles(sizes.len(), &outline);
    let has_text = texts.iter().any(|t| t.chars().any(|c| !c.is_whitespace()));
    let title = path
        .file_stem()
        .map(|s| s.to_string_lossy().trim_matches(['《', '》', ' ']).to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未命名".into());
    let book = Book::from_pages(path, title, texts, titles);
    Ok(Opened { book, info: Info { sizes, outline, has_text }, doc })
}

// ---------------------------------------------------------------------------
// 文字缓存：data_dir/pdf-text/<路径+大小+修改时间的哈希>.json

const CACHE_VERSION: u32 = 1;
const CACHE_KEEP: usize = 40;

#[derive(serde::Serialize, serde::Deserialize)]
struct Cached {
    version: u32,
    texts: Vec<String>,
}

fn cache_file(path: &Path) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    if cfg!(test) {
        return None; // 测试别往用户的数据目录里写
    }
    let meta = std::fs::metadata(path).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()).hash(&mut h);
    meta.len().hash(&mut h);
    meta.modified().ok()?.hash(&mut h);
    Some(crate::state::data_dir()?.join("pdf-text").join(format!("{:016x}.json", h.finish())))
}

fn load_cached(file: &Path, pages: usize) -> Option<Vec<String>> {
    let c: Cached = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    (c.version == CACHE_VERSION && c.texts.len() == pages).then_some(c.texts)
}

/// 写缓存；目录里超过 CACHE_KEEP 个文件时删掉最旧的。出错就算了（只是下次慢一点）。
fn store_cached(file: &Path, texts: &[String]) {
    let c = Cached { version: CACHE_VERSION, texts: texts.to_vec() };
    let Ok(bytes) = serde_json::to_vec(&c) else { return };
    if crate::state::write_atomic(file, &bytes).is_err() {
        return;
    }
    let Some(dir) = file.parent() else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() > CACHE_KEEP {
        files.sort();
        for (_, p) in &files[..files.len() - CACHE_KEEP] {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn outline(doc: &PdfDocument, pages: usize) -> Vec<Outline> {
    let mut out = Vec::new();
    // 书签树深度优先走一遍；防止坏文件里的环，最多取 5000 条
    fn walk(b: Option<PdfBookmark>, level: usize, pages: usize, out: &mut Vec<Outline>) {
        let mut cur = b;
        while let Some(bm) = cur {
            if out.len() >= 5000 || level > 16 {
                return;
            }
            let index = match bm.destination() {
                Some(d) => d.page_index().ok(),
                None => match bm.action() {
                    Some(PdfAction::LocalDestination(a)) => a.destination().ok().and_then(|d| d.page_index().ok()),
                    _ => None,
                },
            };
            let page = index.and_then(|i| usize::try_from(i).ok()).filter(|&i| i < pages);
            let title = bm.title().unwrap_or_default().trim().to_string();
            if let Some(page) = page
                && !title.is_empty()
            {
                out.push(Outline { title, page, level });
            }
            walk(bm.first_child(), level + 1, pages, out);
            cur = bm.next_sibling();
        }
    }
    walk(doc.bookmarks().root(), 0, pages, &mut out);
    out
}

// ---------------------------------------------------------------------------
// 纯函数

/// PDFium 字符（UTF-16 码元）→ 页文字，保证一个序号一个 char：
/// 代理对合成到前一个序号、后一个序号放空格；换行等控制字符换成空格。
pub fn clean_chars(units: &[u32]) -> String {
    let mut out = String::with_capacity(units.len() * 3);
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u) && units.get(i + 1).is_some_and(|l| (0xDC00..0xE000).contains(l)) {
            let c = 0x10000 + ((u - 0xD800) << 10) + (units[i + 1] - 0xDC00);
            out.push(char::from_u32(c).unwrap_or(' '));
            out.push(' ');
            i += 2;
            continue;
        }
        let c = char::from_u32(u).unwrap_or(' ');
        out.push(if c.is_control() || c == '\u{FFFE}' || c == '\u{FFFF}' { ' ' } else { c });
        i += 1;
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x9FFF      // 部首、标点、假名、汉字
        | 0xF900..=0xFAFF    // 兼容汉字
        | 0xFF00..=0xFFEF    // 全角符号
        | 0x20000..=0x3FFFF) // 扩展汉字
}

/// 去掉 PDF 排版带来的空格：汉字（含中文标点）之间的空白去掉，其他连续空白合成一个。
pub fn tidy(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' {
            let mut j = i;
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            let before = out.chars().last();
            let after = chars.get(j).copied();
            let drop = match (before, after) {
                (None, _) | (_, None) | (Some('\n'), _) | (_, Some('\n')) => true,
                (Some(a), Some(b)) => is_cjk(a) || is_cjk(b),
            };
            if !drop {
                out.push(' ');
            }
            i = j;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// 有些转换出来的书在每章前插一张空白页，书签指着空白页，跳过去只看到一片白。
/// 书签指向的页没有文字、渲染出来也是空白（`blank`）时，改指后面两页里
/// 含有书签标题的那页（只比字母、数字、汉字，不管标点），没有就改指第一张不空白的页。
pub fn fix_targets(outline: &mut [Outline], texts: &[String], blank: impl Fn(usize) -> bool) {
    let squash = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let no_text = |p: usize| texts.get(p).is_some_and(|t| t.trim().is_empty());
    let mut memo = std::collections::HashMap::new();
    let mut is_blank = |p: usize| *memo.entry(p).or_insert_with(|| no_text(p) && blank(p));
    for o in outline {
        if !no_text(o.page) || !is_blank(o.page) {
            continue;
        }
        let title = squash(&o.title);
        let near: Vec<usize> = (o.page + 1..=o.page + 2).filter(|&p| p < texts.len()).collect();
        let titled = near.iter().copied().find(|&p| !title.is_empty() && squash(&texts[p]).contains(&title));
        if let Some(p) = titled.or_else(|| near.iter().copied().find(|&p| !is_blank(p))) {
            o.page = p;
        }
    }
}

/// 渲染成小图看看是不是一片白（只用来判断书签指着的空白页）。
fn renders_blank(doc: &PdfDocument<'static>, page: usize) -> bool {
    render(doc, page, 80, false).is_ok_and(|img| img.pixels.iter().all(|c| c.r() > 245 && c.g() > 245 && c.b() > 245))
}

/// 每页的“章节标题”：第 N 页，有书签时加上该页所在的书签。
pub fn page_titles(pages: usize, outline: &[Outline]) -> Vec<String> {
    let mut sorted: Vec<&Outline> = outline.iter().collect();
    sorted.sort_by_key(|o| o.page); // 稳定排序：同页保留文档顺序，取最后一个（最深的）
    let mut k = 0;
    let mut cur: Option<&str> = None;
    (0..pages)
        .map(|p| {
            while k < sorted.len() && sorted[k].page <= p {
                cur = Some(&sorted[k].title);
                k += 1;
            }
            match cur {
                Some(t) => format!("第 {} 页 · {t}", p + 1),
                None => format!("第 {} 页", p + 1),
            }
        })
        .collect()
}

/// 一段字符 → 每行一个矩形（相邻且竖向重叠的字框合并）。没有框的字（空格、换行）跳过。
pub fn line_rects(boxes: &[Option<CharBox>], range: Range<usize>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for b in boxes.get(range.start.min(boxes.len())..range.end.min(boxes.len())).unwrap_or(&[]).iter().flatten() {
        match out.last_mut() {
            Some(r) if same_line(r, b) => *r = r.union(*b),
            _ => out.push(*b),
        }
    }
    out
}

fn same_line(a: &Rect, b: &Rect) -> bool {
    let overlap = a.bottom().min(b.bottom()) - a.top().max(b.top());
    // 竖向重叠超过矮的那个一半，并且是往右排（往左跳一大截就是新的一行）
    overlap > 0.5 * a.height().min(b.height()) && b.left() >= a.left() - a.height()
}

/// 指针（归一化坐标）→ 最近的字的“光标位置”：在字的左半边算这个字之前，右半边算之后。
pub fn nearest_char(boxes: &[Option<CharBox>], p: Pos2) -> Option<usize> {
    let mut best: Option<(f32, usize, &Rect)> = None;
    for (i, b) in boxes.iter().enumerate() {
        let Some(b) = b else { continue };
        // 竖直方向的距离更重要：同一行优先
        let dx = (b.left() - p.x).max(p.x - b.right()).max(0.0);
        let dy = (b.top() - p.y).max(p.y - b.bottom()).max(0.0);
        let d = dy * 4.0 + dx;
        if best.is_none_or(|(bd, ..)| d < bd) {
            best = Some((d, i, b));
        }
    }
    let (_, i, b) = best?;
    Some(if p.x > b.center().x { i + 1 } else { i })
}

// ---------------------------------------------------------------------------
// 后台渲染

pub enum Req {
    /// 渲染一页，宽 width 像素
    Render { page: usize, width: u32, invert: bool },
    /// 取一页的字符框
    Boxes { page: usize },
    /// 现在屏幕上能看到哪几页（之外的渲染请求会被丢掉）
    Visible(Range<usize>),
}

pub enum Reply {
    Image { page: usize, width: u32, invert: bool, image: ColorImage },
    Boxes { page: usize, boxes: Vec<Option<CharBox>> },
    Failed { page: usize, msg: String },
}

pub struct Renderer {
    tx: Sender<Req>,
    pub rx: Receiver<Reply>,
}

impl Renderer {
    pub fn spawn(doc: PdfDocument<'static>, wake: impl Fn() + Send + 'static) -> Self {
        let (tx, req_rx) = mpsc::channel();
        let (reply_tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pdf".into())
            .spawn(move || work(doc, req_rx, reply_tx, wake))
            .expect("无法启动 PDF 线程");
        Self { tx, rx }
    }

    pub fn send(&self, r: Req) {
        let _ = self.tx.send(r);
    }
}

#[derive(Default)]
struct Queue {
    renders: Vec<(usize, u32, bool)>,
    boxes: VecDeque<usize>,
    visible: Range<usize>,
}

impl Queue {
    fn take(&mut self, r: Req) {
        match r {
            Req::Render { page, width, invert } => {
                self.renders.retain(|(p, ..)| *p != page);
                self.renders.push((page, width, invert));
            }
            Req::Boxes { page } => {
                if !self.boxes.contains(&page) {
                    self.boxes.push_back(page);
                }
            }
            Req::Visible(r) => self.visible = r,
        }
    }
}

fn work(doc: PdfDocument<'static>, rx: Receiver<Req>, tx: Sender<Reply>, wake: impl Fn()) {
    let mut q = Queue { visible: 0..usize::MAX, ..Default::default() };
    loop {
        // 有活就只收不等，没活就等
        if q.renders.is_empty() && q.boxes.is_empty() {
            match rx.recv() {
                Ok(r) => q.take(r),
                Err(_) => return,
            }
        }
        loop {
            match rx.try_recv() {
                Ok(r) => q.take(r),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let Queue { renders, boxes, visible } = &mut q;
        // 离开可见范围（前后各留 2 页）的渲染请求不做了
        let visible = visible.clone();
        let keep = visible.start.saturating_sub(2)..visible.end.saturating_add(2);
        renders.retain(|(p, ..)| keep.contains(p));

        let reply = if let Some(page) = boxes.pop_front() {
            match char_boxes(&doc, page) {
                Ok(b) => Reply::Boxes { page, boxes: b },
                Err(e) => Reply::Failed { page, msg: e.to_string() },
            }
        } else if !renders.is_empty() {
            // 先渲染离屏幕中间最近的
            let mid = visible.start + visible.len().min(10_000) / 2;
            let i = (0..renders.len()).min_by_key(|&i| renders[i].0.abs_diff(mid)).unwrap_or(0);
            let (page, width, invert) = renders.swap_remove(i);
            match render(&doc, page, width, invert) {
                Ok(image) => Reply::Image { page, width, invert, image },
                Err(e) => Reply::Failed { page, msg: e.to_string() },
            }
        } else {
            continue;
        };
        if tx.send(reply).is_err() {
            return;
        }
        wake();
    }
}

fn page_of<'a>(doc: &'a PdfDocument<'static>, page: usize) -> Result<PdfPage<'a>, PdfiumError> {
    let i = PdfPageIndex::try_from(page).map_err(|_| PdfiumError::PageIndexOutOfBounds)?;
    doc.pages().get(i)
}

pub fn render(doc: &PdfDocument<'static>, page: usize, width: u32, invert: bool) -> Result<ColorImage, PdfiumError> {
    let page = page_of(doc, page)?;
    let cfg = PdfRenderConfig::new()
        .set_target_width(width.clamp(16, 8192) as Pixels)
        .render_form_data(true)
        .render_annotations(true);
    let bmp = page.render_with_config(&cfg)?;
    let (w, h) = (bmp.width() as usize, bmp.height() as usize);
    let mut rgba = bmp.as_rgba_bytes();
    if invert {
        night(&mut rgba);
    }
    Ok(ColorImage::from_rgba_unmultiplied([w, h], &rgba))
}

/// 夜间反色：白纸变成夜间背景色，黑字变成夜间文字色。
pub fn night(rgba: &mut [u8]) {
    const BG: f32 = 0x1C as f32;
    const FG: f32 = 0xB4 as f32;
    for px in rgba.as_chunks_mut::<4>().0 {
        for v in &mut px[..3] {
            *v = (BG + (255.0 - *v as f32) / 255.0 * (FG - BG)).round() as u8;
        }
    }
}

/// 一页每个字的框（归一化）；空白和控制字符没有框。
pub fn char_boxes(doc: &PdfDocument<'static>, page: usize) -> Result<Vec<Option<CharBox>>, PdfiumError> {
    let page = page_of(doc, page)?;
    let text = page.text()?;
    // 借“渲染到 4000 像素宽”的坐标换算，旋转、裁切都由 PDFium 处理
    const W: f32 = 4000.0;
    let h = W * page.height().value / page.width().value.max(1.0);
    let cfg = PdfRenderConfig::new().set_target_width(W as Pixels);
    let chars = text.chars();
    let mut out = Vec::with_capacity(chars.len());
    for c in chars.iter() {
        let ch = char::from_u32(c.unicode_value()).unwrap_or(' ');
        if ch.is_whitespace() || ch.is_control() {
            out.push(None);
            continue;
        }
        let b = match c.loose_bounds() {
            Ok(b) => b,
            Err(_) => {
                out.push(None);
                continue;
            }
        };
        let a = page.points_to_pixels(b.left(), b.top(), &cfg);
        let z = page.points_to_pixels(b.right(), b.bottom(), &cfg);
        out.push(match (a, z) {
            (Ok((x0, y0)), Ok((x1, y1))) => {
                let r = Rect::from_two_pos(
                    Pos2::new(x0 as f32 / W, y0 as f32 / h),
                    Pos2::new(x1 as f32 / W, y1 as f32 / h),
                );
                (r.width() > 0.0 && r.height() > 0.0).then_some(r)
            }
            _ => None,
        });
    }
    even_heights(&mut out);
    Ok(out)
}

/// “一”“—”这类扁字的框很矮：按本页常见字高在竖直方向撑开，划线和命中才像一整行。
pub fn even_heights(boxes: &mut [Option<CharBox>]) {
    let mut hs: Vec<f32> = boxes.iter().flatten().map(|b| b.height()).collect();
    if hs.is_empty() {
        return;
    }
    let mid = hs.len() / 2;
    let (_, &mut median, _) = hs.select_nth_unstable_by(mid, f32::total_cmp);
    for b in boxes.iter_mut().flatten() {
        if b.height() < median * 0.6 {
            let c = b.center().y;
            b.min.y = c - median / 2.0;
            b.max.y = c + median / 2.0;
        }
    }
}

/// 查找时忽略空白（PDF 一行排不下时，词会被换行拆开）。返回字节区间。
pub fn find_loose(text: &str, query: &str) -> Vec<Range<usize>> {
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).collect();
    if q.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text.char_indices().filter(|(_, c)| !c.is_whitespace()).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + q.len() <= chars.len() {
        if chars[i..i + q.len()].iter().zip(&q).all(|((_, a), b)| a == b) {
            let (b, c) = chars[i + q.len() - 1];
            out.push(chars[i].0..b + c.len_utf8());
            i += q.len();
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x0: f32, y0: f32, x1: f32, y1: f32) -> Option<CharBox> {
        Some(Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1)))
    }

    #[test]
    fn clean_chars_keeps_one_char_per_index() {
        // 你好\r\n😀(代理对)A\0
        let units = [0x4F60, 0x597D, 0x0D, 0x0A, 0xD83D, 0xDE00, 0x41, 0x00];
        let s = clean_chars(&units);
        assert_eq!(s.chars().count(), units.len());
        assert_eq!(s, "你好  😀 A ");
    }

    #[test]
    fn tidy_removes_layout_spaces() {
        assert_eq!(tidy("以她为中心  大量的蛛丝"), "以她为中心大量的蛛丝");
        assert_eq!(tidy("quick  brown\tfox "), "quick brown fox");
        assert_eq!(tidy("花果山  Hello  world"), "花果山Hello world");
        assert_eq!(tidy("第一段  \n  第二段"), "第一段\n第二段");
        assert_eq!(tidy("。  他说"), "。他说");
    }

    #[test]
    fn flat_glyphs_get_line_height() {
        let mut b = vec![r(0.0, 0.10, 0.1, 0.20), r(0.1, 0.149, 0.2, 0.151), r(0.2, 0.10, 0.3, 0.20), None];
        even_heights(&mut b);
        let one = b[1].unwrap();
        assert!((one.height() - 0.10).abs() < 1e-5 && (one.top() - 0.10).abs() < 1e-3, "{one:?}");
        assert_eq!(b[0], r(0.0, 0.10, 0.1, 0.20));
    }

    #[test]
    fn loose_search_spans_line_breaks() {
        let t = "花果  山福地，花果山"; // 换行处在页文字里是两个空格
        let hits = find_loose(t, "花果山");
        assert_eq!(hits.len(), 2);
        assert_eq!(&t[hits[0].clone()], "花果  山");
        assert_eq!(&t[hits[1].clone()], "花果山");
        assert!(find_loose(t, "  ").is_empty());
        assert_eq!(find_loose("brown  fox", "brown fox").len(), 1);
    }

    #[test]
    fn bookmarks_on_blank_pages_move_to_the_title() {
        let o = |t: &str, page| Outline { title: t.into(), page, level: 0 };
        // 第 5 页没有文字但有插图（不空白）
        let texts: Vec<String> =
            ["正文", "", "", "第七章：事务，提交\n内容", "  ", "", "第八章", "", "译序"].map(String::from).into();
        let blank = |p: usize| p != 5;
        let mut out = vec![
            o("第七章：事务、提交", 1), // 空白页 → 两页后才是标题（标点不同也算）
            o("第八章", 4),             // 空白页 → 下一页是插图、再下一页有标题
            o("简介", 7),               // 空白页 → 后面没有标题：改到第一张不空白的页
            o("插图", 5),               // 插图页：不动
            o("正文", 0),               // 本页有字：不动
        ];
        fix_targets(&mut out, &texts, blank);
        assert_eq!(out.iter().map(|o| o.page).collect::<Vec<_>>(), [3, 6, 8, 5, 0]);
    }

    #[test]
    fn titles_follow_outline() {
        let o = |t: &str, page, level| Outline { title: t.into(), page, level };
        let t = page_titles(5, &[o("第一回", 1, 0), o("第一节", 1, 1), o("第二回", 3, 0)]);
        assert_eq!(t, ["第 1 页", "第 2 页 · 第一节", "第 3 页 · 第一节", "第 4 页 · 第二回", "第 5 页 · 第二回"]);
        assert_eq!(page_titles(2, &[]), ["第 1 页", "第 2 页"]);
    }

    #[test]
    fn line_rects_merge_per_line() {
        let boxes = vec![
            r(0.1, 0.1, 0.2, 0.15),
            r(0.2, 0.1, 0.3, 0.15),
            None, // 换行
            r(0.1, 0.2, 0.2, 0.25),
            r(0.2, 0.2, 0.3, 0.25),
        ];
        let lines = line_rects(&boxes, 0..5);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], Rect::from_min_max(Pos2::new(0.1, 0.1), Pos2::new(0.3, 0.15)));
        assert_eq!(line_rects(&boxes, 1..4).len(), 2);
        assert!(line_rects(&boxes, 2..3).is_empty());
        assert!(line_rects(&boxes, 4..99).len() == 1, "越界要截断");
    }

    #[test]
    fn nearest_char_prefers_same_line() {
        let boxes = vec![r(0.1, 0.1, 0.2, 0.15), r(0.2, 0.1, 0.3, 0.15), None, r(0.1, 0.2, 0.2, 0.25)];
        assert_eq!(nearest_char(&boxes, Pos2::new(0.12, 0.12)), Some(0)); // 第一个字左半
        assert_eq!(nearest_char(&boxes, Pos2::new(0.28, 0.12)), Some(2)); // 第二个字右半 → 之后
        assert_eq!(nearest_char(&boxes, Pos2::new(0.9, 0.13)), Some(2)); // 行尾右边
        assert_eq!(nearest_char(&boxes, Pos2::new(0.15, 0.22)), Some(3));
        assert_eq!(nearest_char(&[None, None], Pos2::new(0.5, 0.5)), None);
    }

    #[test]
    fn text_cache_round_trip() {
        let dir = std::env::temp_dir().join(format!("nr-cache-{}", std::process::id()));
        let file = dir.join("a.json");
        let texts = vec!["第一页".to_string(), String::new()];
        store_cached(&file, &texts);
        assert_eq!(load_cached(&file, 2), Some(texts));
        assert_eq!(load_cached(&file, 3), None, "页数不对就不用缓存");
        // 超过上限时删掉最旧的
        for i in 0..CACHE_KEEP + 3 {
            store_cached(&dir.join(format!("{i}.json")), &[]);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), CACHE_KEEP);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn night_maps_white_to_background() {
        let mut px = [255, 255, 255, 255, 0, 0, 0, 255];
        night(&mut px);
        assert_eq!(&px[..4], &[0x1C, 0x1C, 0x1C, 255]);
        assert_eq!(&px[4..], &[0xB4, 0xB4, 0xB4, 255]);
    }

    /// 需要 PDFium：用它生成一个两页的英文 PDF，再按阅读器的方式打开。
    #[test]
    fn opens_generated_pdf() {
        let pdfium = library().expect("需要 PDFium：先运行 ./scripts/fetch-pdfium.sh <平台> pdfium");
        let dir = std::env::temp_dir().join(format!("nr-pdf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.pdf");
        {
            let mut doc = pdfium.create_new_pdf().unwrap();
            let font = doc.fonts_mut().helvetica();
            for line in ["Hello world. Second sentence!", "Page two here."] {
                let mut page = doc.pages_mut().create_page_at_end(PdfPagePaperSize::a4()).unwrap();
                page.objects_mut()
                    .create_text_object(PdfPoints::new(40.0), PdfPoints::new(400.0), line, font, PdfPoints::new(14.0))
                    .unwrap();
            }
            doc.save_to_file(&path).unwrap();
        }
        let opened = open(&path, None).map_err(|e| format!("{e:?}")).unwrap();
        let book = &opened.book;
        assert!(book.pdf);
        assert_eq!(book.chapters.len(), 2);
        assert_eq!(book.chapters[1].title, "第 2 页");
        let p0 = book.paragraphs(0);
        assert_eq!(p0.len(), 1);
        assert_eq!(&book.text[p0[0].clone()], "Hello world. Second sentence!");
        assert!(opened.info.has_text);

        let boxes = char_boxes(&opened.doc, 0).unwrap();
        assert_eq!(boxes.len(), "Hello world. Second sentence!".chars().count());
        assert!(boxes[5].is_none(), "空格没有框");
        let h = boxes[0].unwrap();
        assert!(h.left() > 0.05 && h.left() < 0.2 && h.top() > 0.0 && h.bottom() < 1.0, "{h:?}");
        assert_eq!(line_rects(&boxes, 0..11).len(), 1);

        let img = render(&opened.doc, 1, 300, false).unwrap();
        assert_eq!(img.size[0], 300);
        assert!(img.size[1] > 400, "A5 竖版");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod live {
    /// 手动检查真实 PDF：NR_PDF=/path/to.pdf cargo test live_pdf -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_pdf() {
        let path = std::env::var("NR_PDF").expect("设置 NR_PDF");
        let t = std::time::Instant::now();
        let o = super::open(std::path::Path::new(&path), None).map_err(|e| format!("{e:?}")).unwrap();
        println!("{} 页，用时 {:?}，书签 {} 条，有文字 {}", o.info.sizes.len(), t.elapsed(), o.info.outline.len(), o.info.has_text);
        for e in &o.info.outline {
            let r = &o.book.chapters[e.page].body;
            let head: String = super::tidy(&o.book.text[r.clone()]).chars().take(16).collect();
            println!("  {} → 第 {} 页：{head}", e.title, e.page + 1);
        }
        let p = o.book.paragraphs(0);
        if let Some(r) = p.first() {
            let s: String = o.book.text[r.clone()].chars().take(200).collect();
            println!("第 1 页：{s:?}");
            println!("整理后：{}", super::tidy(&s));
        }
        let b = super::char_boxes(&o.doc, 0).unwrap();
        let f: Vec<_> = b.iter().flatten().take(3).map(|r| format!("{:.4},{:.4}-{:.4},{:.4}", r.left(), r.top(), r.right(), r.bottom())).collect();
        println!("字符框 {} 个，有框 {} 个，前几个 {f:?}", b.len(), b.iter().flatten().count());
    }
}



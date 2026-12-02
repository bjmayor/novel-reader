//! EPUB：解压（或直接读解压好的文件夹，Apple Books 就是这样存的），
//! 按书里的阅读顺序把每个网页转成“每段一行”的文字，按书自带的目录分章，
//! 然后装进和 TXT 一样的 `Book`——排版、搜索、笔记、朗读全部复用。
//!
//! 只取文字：图片显示成“［插图］”，表格按行拼成段落。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::book::{self, Book, Chapter, Encoding, LoadOptions};
use crate::clean;

/// 一个网页最大读多少字节（防止坏文件把内存吃光）。
const MAX_DOC: u64 = 64 << 20;
/// 章节标题最长字数。
const MAX_TITLE: usize = 60;

pub fn is_epub(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("epub"))
}

pub fn open(path: &Path, opts: &LoadOptions) -> Result<Book, String> {
    let mut src = Source::open(path)?;
    check_drm(&mut src)?;
    let opf_path = rootfile(&mut src)?;
    let pkg = Package::parse(&src.text(&opf_path)?, &opf_path);
    if pkg.spine.is_empty() {
        return Err("这个 EPUB 里没有找到正文（阅读顺序是空的）。".into());
    }

    let mut docs = Vec::new();
    for href in &pkg.spine {
        // 个别书的阅读顺序里有不存在的文件，跳过就好
        if let Ok(html) = src.text(href) {
            docs.push((href.clone(), Doc::parse(&html)));
        }
    }
    if docs.iter().all(|(_, d)| d.paras.is_empty()) {
        return Err("这个 EPUB 里没有文字（可能全是图片，比如漫画）。".into());
    }

    let toc = match &pkg.nav {
        Some(nav) => src.text(nav).map(|t| parse_nav(&t, nav)).unwrap_or_default(),
        None => Vec::new(),
    };
    let toc = if toc.is_empty() {
        match &pkg.ncx {
            Some(ncx) => src.text(ncx).map(|t| parse_ncx(&t, ncx)).unwrap_or_default(),
            None => Vec::new(),
        }
    } else {
        toc
    };

    let parts = split(&docs, &toc);
    let (text, chapters) = if lopsided(&parts) {
        let raw: String = docs.iter().map(|(_, d)| d.raw.as_str()).collect::<Vec<_>>().join("\n");
        let raw = clean::convert(raw, opts.convert);
        book::process(&raw, book::split_chapters(&raw), opts)
    } else {
        let (raw, chapters) = assemble(parts, opts);
        book::process(&raw, chapters, &LoadOptions { reflow: false, ..opts.clone() })
    };
    let title = pkg
        .title
        .map(|t| clean::convert(t, opts.convert))
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "未命名".into());
    Ok(Book { path: path.to_path_buf(), title, text, encoding: Encoding::Utf8, chapters, pdf: false })
}

/// 只读书名（不解析正文）。
pub fn title(path: &Path) -> Option<String> {
    let mut src = Source::open(path).ok()?;
    let opf = rootfile(&mut src).ok()?;
    Package::parse(&src.text(&opf).ok()?, &opf).title
}

// ---------------------------------------------------------------------------
// 读文件：.epub 压缩包或解压好的文件夹

enum Source {
    Zip(Box<zip::ZipArchive<File>>),
    Dir(PathBuf),
}

impl Source {
    fn open(path: &Path) -> Result<Source, String> {
        if path.is_dir() {
            return Ok(Source::Dir(path.to_path_buf()));
        }
        let f = File::open(path).map_err(|e| format!("无法读取文件：{e}"))?;
        let z = zip::ZipArchive::new(f).map_err(|_| "这不是有效的 EPUB 文件（解压失败）。".to_string())?;
        Ok(Source::Zip(Box::new(z)))
    }

    fn bytes(&mut self, name: &str) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        match self {
            Source::Dir(root) => {
                let p = root.join(name);
                // 不允许跳出书的目录
                if name.split('/').any(|s| s == "..") || !p.is_file() {
                    return None;
                }
                File::open(p).ok()?.take(MAX_DOC).read_to_end(&mut out).ok()?;
            }
            Source::Zip(z) => {
                let idx = z.index_for_name(name).or_else(|| {
                    // 有的书目录里的大小写和实际文件名不一致
                    let lower = name.to_lowercase();
                    z.file_names().position(|n| n.is_ok_and(|n| n.to_lowercase() == lower))
                })?;
                z.by_index(idx).ok()?.take(MAX_DOC).read_to_end(&mut out).ok()?;
            }
        }
        Some(out)
    }

    fn exists(&mut self, name: &str) -> bool {
        match self {
            Source::Dir(root) => root.join(name).is_file(),
            Source::Zip(z) => z.index_for_name(name).is_some(),
        }
    }

    fn text(&mut self, name: &str) -> Result<String, String> {
        let bytes = self.bytes(name).ok_or_else(|| format!("EPUB 里缺少文件：{name}"))?;
        Ok(decode(&bytes))
    }
}

/// 一般是 UTF-8；少数中文书声明了 GBK 之类的编码。
fn decode(bytes: &[u8]) -> String {
    if let Some((enc, _)) = encoding_rs::Encoding::for_bom(bytes) {
        return enc.decode(bytes).0.into_owned();
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]);
    let declared = head
        .find("encoding=")
        .and_then(|i| head[i + 9..].trim_start_matches(['"', '\'']).split(['"', '\'']).next())
        .and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()));
    let enc = declared.unwrap_or(encoding_rs::UTF_8);
    enc.decode_without_bom_handling(bytes).0.into_owned()
}

/// 有版权保护（DRM）的书只能在买它的应用里读，这里只能如实告诉用户。
fn check_drm(src: &mut Source) -> Result<(), String> {
    const MSG: &str = "这本书有版权保护（DRM），只能在购买它的应用里阅读。\n（比如 Apple Books 商店买的书只能用“图书”App 打开。）";
    if src.exists("META-INF/sinf.xml") || src.exists("META-INF/rights.xml") {
        return Err(MSG.into());
    }
    if let Some(bytes) = src.bytes("META-INF/encryption.xml")
        && content_encrypted(&decode(&bytes))
    {
        return Err(MSG.into());
    }
    Ok(())
}

/// encryption.xml 里除了“字体混淆”（正常、不影响文字）之外，还加密了正文网页。
fn content_encrypted(xml: &str) -> bool {
    let mut font_only = true;
    let mut encrypted_doc = false;
    for t in tokens(xml) {
        if let Tok::Open { name, attrs, .. } = t {
            match name.as_str() {
                "encrypteddata" => font_only = true,
                "encryptionmethod" => {
                    let alg = attr(&attrs, "algorithm").unwrap_or_default();
                    font_only = alg.contains("idpf.org/2008/embedding") || alg.contains("ns.adobe.com/pdf/enc#RC");
                }
                "cipherreference" => {
                    let uri = attr(&attrs, "uri").unwrap_or_default().to_lowercase();
                    if !font_only && (uri.ends_with("html") || uri.ends_with(".htm") || uri.ends_with(".xml")) {
                        encrypted_doc = true;
                    }
                }
                _ => {}
            }
        }
    }
    encrypted_doc
}

fn rootfile(src: &mut Source) -> Result<String, String> {
    let xml = src.text("META-INF/container.xml").map_err(|_| "这不是有效的 EPUB 文件（缺少 container.xml）。".to_string())?;
    tokens(&xml)
        .find_map(|t| match t {
            Tok::Open { name, attrs, .. } if name.eq_ignore_ascii_case("rootfile") => attr(&attrs, "full-path"),
            _ => None,
        })
        .map(|p| resolve("", &p).0)
        .ok_or_else(|| "这不是有效的 EPUB 文件（找不到书的描述文件）。".into())
}

// ---------------------------------------------------------------------------
// 书的描述文件（.opf）

#[derive(Debug, Default)]
struct Package {
    title: Option<String>,
    /// 阅读顺序（压缩包内路径）
    spine: Vec<String>,
    /// EPUB 3 目录页
    nav: Option<String>,
    /// EPUB 2 目录
    ncx: Option<String>,
}

impl Package {
    fn parse(xml: &str, opf_path: &str) -> Package {
        let mut pkg = Package::default();
        // id → (路径, 类型, 属性)
        let mut items: HashMap<String, (String, String, String)> = HashMap::new();
        let mut order: Vec<(String, bool)> = Vec::new();
        let mut toc_id = None;
        let mut in_title = false;
        let mut title = String::new();
        for t in tokens(xml) {
            match t {
                Tok::Open { name, attrs, .. } => match name.as_str() {
                    "title" if pkg.title.is_none() => in_title = true,
                    "item" => {
                        if let (Some(id), Some(href)) = (attr(&attrs, "id"), attr(&attrs, "href")) {
                            let path = resolve(opf_path, &href).0;
                            let mt = attr(&attrs, "media-type").unwrap_or_default();
                            let props = attr(&attrs, "properties").unwrap_or_default();
                            items.insert(id, (path, mt, props));
                        }
                    }
                    "spine" => toc_id = attr(&attrs, "toc"),
                    "itemref" => {
                        if let Some(id) = attr(&attrs, "idref") {
                            order.push((id, attr(&attrs, "linear").as_deref() != Some("no")));
                        }
                    }
                    _ => {}
                },
                Tok::Text(s) if in_title => title.push_str(&s),
                Tok::Close { name } if name == "title" && in_title => {
                    in_title = false;
                    let t = collapse(&title);
                    if !t.is_empty() {
                        pkg.title = Some(t);
                    }
                }
                _ => {}
            }
        }
        pkg.spine = order
            .iter()
            .filter(|(_, linear)| *linear)
            .filter_map(|(id, _)| items.get(id))
            .filter(|(_, mt, _)| !mt.starts_with("image/"))
            .map(|(p, _, _)| p.clone())
            .collect();
        pkg.nav = items.values().find(|(_, _, props)| props.split_whitespace().any(|p| p == "nav")).map(|i| i.0.clone());
        pkg.ncx = toc_id
            .and_then(|id| items.get(&id))
            .or_else(|| items.values().find(|(_, mt, _)| mt == "application/x-dtbncx+xml"))
            .map(|i| i.0.clone());
        pkg
    }
}

// ---------------------------------------------------------------------------
// 目录

#[derive(Clone, Debug, PartialEq)]
struct TocEntry {
    title: String,
    /// 压缩包内路径
    path: String,
    /// `#` 后面的锚点
    frag: Option<String>,
}

/// EPUB 3：目录页里 `<nav epub:type="toc">` 下的链接。
fn parse_nav(html: &str, nav_path: &str) -> Vec<TocEntry> {
    let toks: Vec<Tok> = tokens(html).collect();
    // 有标明 toc 的 nav 用它，否则用第一个 nav
    let is_toc = |attrs: &[(String, String)]| attr(attrs, "type").is_some_and(|t| t.split_whitespace().any(|w| w == "toc"));
    let start = toks
        .iter()
        .position(|t| matches!(t, Tok::Open { name, attrs, .. } if name == "nav" && is_toc(attrs)))
        .or_else(|| toks.iter().position(|t| matches!(t, Tok::Open { name, .. } if name == "nav")));
    let Some(start) = start else { return Vec::new() };
    let mut out = Vec::new();
    let mut link: Option<(String, String)> = None;
    let mut depth = 0;
    for t in &toks[start..] {
        match t {
            Tok::Open { name, .. } if name == "nav" => depth += 1,
            Tok::Close { name } if name == "nav" => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Tok::Open { name, attrs, self_closing: false } if name == "a" => {
                link = attr(attrs, "href").map(|h| (h, String::new()));
            }
            Tok::Text(s) => {
                if let Some((_, text)) = &mut link {
                    text.push_str(s);
                }
            }
            Tok::Close { name } if name == "a" => {
                if let Some((href, text)) = link.take() {
                    push_entry(&mut out, nav_path, &href, &text);
                }
            }
            _ => {}
        }
    }
    out
}

/// EPUB 2：toc.ncx 里的 navPoint。
fn parse_ncx(xml: &str, ncx_path: &str) -> Vec<TocEntry> {
    let mut out = Vec::new();
    let mut label = String::new();
    let mut in_text = false;
    let mut in_nav_map = false;
    for t in tokens(xml) {
        match t {
            Tok::Open { name, .. } if name.eq_ignore_ascii_case("navmap") => in_nav_map = true,
            Tok::Close { name } if name.eq_ignore_ascii_case("navmap") => in_nav_map = false,
            Tok::Open { name, .. } if in_nav_map && name.eq_ignore_ascii_case("navpoint") => label.clear(),
            Tok::Open { name, .. } if in_nav_map && name == "text" => in_text = true,
            Tok::Close { name } if name == "text" => in_text = false,
            Tok::Text(s) if in_text => label.push_str(&s),
            Tok::Open { name, attrs, .. } if in_nav_map && name == "content" => {
                if let Some(src) = attr(&attrs, "src") {
                    push_entry(&mut out, ncx_path, &src, &label);
                }
                label.clear();
            }
            _ => {}
        }
    }
    out
}

fn push_entry(out: &mut Vec<TocEntry>, base: &str, href: &str, text: &str) {
    let title = collapse(text);
    if title.is_empty() || href.starts_with("http:") || href.starts_with("https:") || href.starts_with("mailto:") {
        return;
    }
    let (path, frag) = resolve(base, href);
    out.push(TocEntry { title: shorten(&title), path, frag });
}

// ---------------------------------------------------------------------------
// 正文网页 → 段落

#[derive(Debug, Default)]
struct Doc {
    paras: Vec<String>,
    /// 该段是不是标题（h1~h6）
    heading: Vec<bool>,
    /// 元素 id → 它所在（或紧随其后）的段落序号
    ids: HashMap<String, usize>,
    /// 保留源文件换行的纯文字（目录没用时按 TXT 处理）
    raw: String,
}

/// 遇到这些标签就另起一段。
fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "ul" | "ol" | "dl" | "dt" | "dd"
            | "blockquote" | "pre" | "section" | "article" | "header" | "footer" | "aside" | "nav" | "figure"
            | "figcaption" | "table" | "tr" | "caption" | "hr" | "br" | "body" | "main" | "address" | "center"
            | "tbody" | "thead" | "tfoot" | "hgroup"
    )
}

impl Doc {
    fn parse(html: &str) -> Doc {
        let mut doc = Doc::default();
        let mut cur = String::new();
        let mut cur_heading = false;
        // 正在跳过的标签（head/script/style/注音）和层数
        let mut skip: Option<(String, usize)> = None;
        let mut pre = 0usize;
        // <hgroup> 里的段落（章节副标题等）也算标题
        let mut hgroup = 0usize;
        let flush = |doc: &mut Doc, cur: &mut String, heading: &mut bool| {
            let t = collapse(cur);
            if !t.is_empty() {
                doc.paras.push(t);
                doc.heading.push(*heading);
            }
            cur.clear();
            *heading = false;
        };
        for t in tokens(html) {
            if let Some((tag, depth)) = &mut skip {
                match &t {
                    Tok::Open { name, self_closing: false, .. } if name == tag => *depth += 1,
                    Tok::Close { name } if name == tag => {
                        *depth -= 1;
                        if *depth == 0 {
                            skip = None;
                        }
                    }
                    _ => {}
                }
                continue;
            }
            match t {
                Tok::Open { name, attrs, self_closing } => {
                    if matches!(name.as_str(), "head" | "script" | "style" | "rt" | "rp" | "title") && !self_closing {
                        skip = Some((name, 1));
                        continue;
                    }
                    if is_block(&name) {
                        flush(&mut doc, &mut cur, &mut cur_heading);
                        line_break(&mut doc.raw);
                    }
                    if let Some(id) = attr(&attrs, "id") {
                        doc.ids.entry(id).or_insert(doc.paras.len());
                    }
                    match name.as_str() {
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => cur_heading = true,
                        "pre" if !self_closing => pre += 1,
                        "hgroup" if !self_closing => hgroup += 1,
                        "td" | "th" => {
                            cur.push(' ');
                            doc.raw.push(' ');
                        }
                        "img" | "image" => {
                            let alt = attr(&attrs, "alt").map(|a| collapse(&a)).unwrap_or_default();
                            let mark = if alt.is_empty() { "［插图］".to_string() } else { format!("［插图：{alt}］") };
                            cur.push_str(&mark);
                            doc.raw.push_str(&mark);
                        }
                        _ => {}
                    }
                }
                Tok::Close { name } => {
                    if name == "pre" {
                        pre = pre.saturating_sub(1);
                    }
                    if is_block(&name) {
                        flush(&mut doc, &mut cur, &mut cur_heading);
                        line_break(&mut doc.raw);
                    }
                    if name == "hgroup" {
                        hgroup = hgroup.saturating_sub(1);
                    }
                }
                Tok::Text(s) => {
                    if hgroup > 0 {
                        cur_heading = true;
                    }
                    doc.raw.push_str(&s);
                    if pre > 0 && s.contains('\n') {
                        // 代码、诗：每行一段
                        let mut lines = s.split('\n').peekable();
                        while let Some(line) = lines.next() {
                            cur.push_str(line);
                            if lines.peek().is_some() {
                                flush(&mut doc, &mut cur, &mut cur_heading);
                            }
                        }
                    } else {
                        cur.push_str(&s);
                    }
                }
            }
        }
        flush(&mut doc, &mut cur, &mut cur_heading);
        doc
    }
}

fn line_break(raw: &mut String) {
    if !raw.is_empty() && !raw.ends_with('\n') {
        raw.push('\n');
    }
}

// ---------------------------------------------------------------------------
// 分章

#[derive(Debug, PartialEq)]
struct Part {
    title: String,
    paras: Vec<String>,
}

/// 按目录把所有网页的段落切成章。目录用不上时，每个有标题的网页算一章。
fn split(docs: &[(String, Doc)], toc: &[TocEntry]) -> Vec<Part> {
    // 每个网页第一段的全局序号
    let mut offsets = Vec::with_capacity(docs.len());
    let mut all: Vec<(&str, bool)> = Vec::new();
    for (_, d) in docs {
        offsets.push(all.len());
        all.extend(d.paras.iter().map(String::as_str).zip(d.heading.iter().copied()));
    }

    // (全局段落序号, 标题)，按位置递增；同一位置的几个目录项合并（比如“第一卷 · 第一章”）
    let mut points: Vec<(usize, String)> = Vec::new();
    for e in toc {
        let Some(i) = docs.iter().position(|(p, _)| *p == e.path) else { continue };
        let local = e.frag.as_ref().and_then(|f| docs[i].1.ids.get(f).copied()).unwrap_or(0);
        let pos = offsets[i] + local;
        match points.last_mut() {
            Some((last, t)) if *last == pos => {
                if !t.split(" · ").any(|x| x == e.title) {
                    *t = shorten(&format!("{t} · {}", e.title));
                }
            }
            Some((last, _)) if *last > pos => {} // 目录顺序和正文顺序不一致：忽略这一项
            _ => points.push((pos, e.title.clone())),
        }
    }

    if points.is_empty() {
        // 没有可用的目录：有标题的网页开新章，没标题的接在上一章后面（常见于一章拆成几个文件）
        let any_heading = docs.iter().any(|(_, d)| d.heading.iter().any(|&h| h));
        for (i, (_, d)) in docs.iter().enumerate() {
            if d.paras.is_empty() {
                continue;
            }
            let heading = d.heading.iter().position(|&h| h).map(|k| shorten(&d.paras[k]));
            match heading {
                Some(t) => points.push((offsets[i], t)),
                None if !any_heading => points.push((offsets[i], format!("第 {} 部分", points.len() + 1))),
                None => {}
            }
        }
    }

    let mut parts = Vec::new();
    let first = points.first().map_or(all.len(), |p| p.0);
    if first > 0 {
        parts.push(Part { title: "开篇".into(), paras: all[..first].iter().map(|p| p.0.to_string()).collect() });
    }
    for (k, (pos, title)) in points.iter().enumerate() {
        let end = points.get(k + 1).map_or(all.len(), |p| p.0);
        let mut body = &all[*pos..end];
        // 正文开头重复了章节标题（网页里的 h1）就去掉，界面会单独显示标题
        let key = keyed(title);
        let mut dropped = 0;
        while dropped < 2 && body.first().is_some_and(|(p, h)| *h && !keyed(p).is_empty() && key.contains(&keyed(p))) {
            body = &body[1..];
            dropped += 1;
        }
        parts.push(Part { title: title.clone(), paras: body.iter().map(|p| p.0.to_string()).collect() });
    }
    parts
}

/// 目录几乎没用：一大半正文挤在同一章里（常见于从 TXT 转来的 EPUB）。
/// 这时按 TXT 处理：保留原来的换行，用 TXT 的章节识别和断行合并。
fn lopsided(parts: &[Part]) -> bool {
    let size = |p: &Part| p.paras.iter().map(String::len).sum::<usize>();
    let total: usize = parts.iter().map(size).sum();
    total > 100_000 && parts.iter().any(|p| size(p) * 2 > total)
}

/// 拼成“标题行 + 每段一行”的文字和章节区间（超长的章会再拆开）。
fn assemble(parts: Vec<Part>, opts: &LoadOptions) -> (String, Vec<Chapter>) {
    let mut raw = String::new();
    let mut chapters = Vec::new();
    for part in parts {
        let mut block = String::with_capacity(part.title.len() + part.paras.iter().map(|p| p.len() + 1).sum::<usize>() + 1);
        block.push_str(&part.title);
        block.push('\n');
        for p in &part.paras {
            block.push_str(p);
            block.push('\n');
        }
        let block = clean::convert(block, opts.convert);
        let title_len = block.find('\n').unwrap_or(block.len());
        let title = block[..title_len].to_string();
        let head = raw.len();
        raw.push_str(&block);
        book::push_split(&mut chapters, &raw, title, head, head + title_len + 1..raw.len());
    }
    (raw, chapters)
}

// ---------------------------------------------------------------------------
// 小工具

/// 合并空白；汉字之间的换行（网页源码里的折行）直接去掉。
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending: Option<bool> = None; // 有待输出的空白；true = 含换行
    for c in s.chars() {
        if c.is_whitespace() && c != '\u{3000}' {
            let nl = c == '\n' || c == '\r';
            pending = Some(pending.unwrap_or(false) || nl);
            continue;
        }
        if let Some(nl) = pending.take()
            && !out.is_empty()
            && !(nl && out.chars().last().is_some_and(is_cjk) && is_cjk(c))
        {
            out.push(' ');
        }
        out.push(c);
    }
    out.trim_matches('\u{3000}').trim().to_string()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

fn shorten(s: &str) -> String {
    if s.chars().count() <= MAX_TITLE {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(MAX_TITLE).collect::<String>())
    }
}

/// 只留字母数字，用来比较标题。
fn keyed(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// 把 `href`（相对 `base` 文件）解析成压缩包内路径和锚点。
fn resolve(base: &str, href: &str) -> (String, Option<String>) {
    let (href, frag) = match href.split_once('#') {
        Some((h, f)) => (h, Some(percent_decode(f)).filter(|f| !f.is_empty())),
        None => (href, None),
    };
    let href = percent_decode(href);
    let mut parts: Vec<&str> = if href.starts_with('/') {
        Vec::new()
    } else {
        base.rsplit_once('/').map_or(Vec::new(), |(dir, _)| dir.split('/').collect())
    };
    for seg in href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let path = if href.is_empty() { base.to_string() } else { parts.join("/") };
    (path, frag)
}

fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// 宽松的 XML / HTML 分词：不认识的实体、没闭合的标签都不报错

#[derive(Debug, PartialEq)]
enum Tok {
    /// 标签名、属性名都去掉前缀（`dc:title` → `title`）并转成小写
    Open { name: String, attrs: Vec<(String, String)>, self_closing: bool },
    Close { name: String },
    Text(String),
}

fn attr(attrs: &[(String, String)], key: &str) -> Option<String> {
    attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.clone())
}

fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_ascii_lowercase()
}

fn tokens(s: &str) -> impl Iterator<Item = Tok> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        let b = s.as_bytes();
        loop {
            if i >= b.len() {
                return None;
            }
            if b[i] != b'<' {
                let end = s[i..].find('<').map_or(s.len(), |k| i + k);
                let text = unescape(&s[i..end]);
                i = end;
                return Some(Tok::Text(text));
            }
            let rest = &s[i..];
            if let Some(r) = rest.strip_prefix("<!--") {
                i += 4 + r.find("-->").map_or(r.len(), |k| k + 3);
                continue;
            }
            if let Some(r) = rest.strip_prefix("<![CDATA[") {
                let k = r.find("]]>").unwrap_or(r.len());
                let text = r[..k].to_string();
                i += 9 + (k + 3).min(r.len());
                return Some(Tok::Text(text));
            }
            if !rest[1..].starts_with(|c: char| c.is_alphabetic() || matches!(c, '/' | '!' | '?')) {
                // 不是标签（比如正文里的 “a < b”）
                i += 1;
                return Some(Tok::Text("<".into()));
            }
            if rest.starts_with("<!") || rest.starts_with("<?") {
                i += rest.find('>').map_or(rest.len(), |k| k + 1);
                continue;
            }
            // 普通标签：找到不在引号里的 '>'
            let mut j = 1;
            let mut quote = None;
            let rb = rest.as_bytes();
            while j < rb.len() {
                match (quote, rb[j]) {
                    (None, b'"' | b'\'') => quote = Some(rb[j]),
                    (Some(q), c) if c == q => quote = None,
                    (None, b'>') => break,
                    _ => {}
                }
                j += 1;
            }
            let inner = &rest[1..j.min(rest.len())];
            i += (j + 1).min(rest.len());
            if let Some(name) = inner.strip_prefix('/') {
                return Some(Tok::Close { name: local(name.trim()) });
            }
            let self_closing = inner.ends_with('/');
            let inner = inner.trim_end_matches('/');
            let name_end = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
            let name = local(&inner[..name_end]);
            let self_closing = self_closing || matches!(name.as_str(), "br" | "img" | "hr" | "meta" | "link" | "input");
            return Some(Tok::Open { name, attrs: parse_attrs(&inner[name_end..]), self_closing });
        }
    })
}

fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = s.trim_start();
    while !rest.is_empty() {
        let key_end = rest.find(|c: char| c == '=' || c.is_whitespace()).unwrap_or(rest.len());
        let key = &rest[..key_end];
        rest = rest[key_end..].trim_start();
        let value = if let Some(r) = rest.strip_prefix('=') {
            let r = r.trim_start();
            match r.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let end = r[1..].find(q).map_or(r.len(), |k| k + 1);
                    let v = &r[1..end];
                    rest = r.get(end + 1..).unwrap_or("");
                    v
                }
                _ => {
                    let end = r.find(char::is_whitespace).unwrap_or(r.len());
                    rest = &r[end..];
                    &r[..end]
                }
            }
        } else {
            ""
        };
        if !key.is_empty() {
            let key = key.rsplit(':').next().unwrap_or(key).to_ascii_lowercase();
            out.push((key, unescape(value)));
        }
        rest = rest.trim_start();
    }
    out
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(k) = rest.find('&') {
        out.push_str(&rest[..k]);
        rest = &rest[k..];
        let end = rest[1..].find(|c: char| c == ';' || c == '&' || c.is_whitespace()).map(|e| e + 1);
        let decoded = match end {
            Some(e) if rest.as_bytes()[e] == b';' => entity(&rest[1..e]).map(|c| (c, e + 1)),
            _ => None,
        };
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    if let Some(n) = name.strip_prefix('#') {
        let v = match n.strip_prefix(['x', 'X']) {
            Some(h) => u32::from_str_radix(h, 16).ok()?,
            None => n.parse().ok()?,
        };
        return char::from_u32(v);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ensp" | "emsp" | "thinsp" => ' ',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "ldquo" => '“',
        "rdquo" => '”',
        "lsquo" => '‘',
        "rsquo" => '’',
        "laquo" => '«',
        "raquo" => '»',
        "middot" => '·',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "deg" => '°',
        "times" => '×',
        "divide" => '÷',
        "shy" | "zwj" | "zwnj" => '\u{200B}',
        "bull" => '•',
        "sect" => '§',
        "para" => '¶',
        "eacute" => 'é',
        "egrave" => 'è',
        "agrave" => 'à',
        "aacute" => 'á',
        "ccedil" => 'ç',
        "uuml" => 'ü',
        "ouml" => 'ö',
        "auml" => 'ä',
        "iuml" => 'ï',
        "ecirc" => 'ê',
        "pound" => '£',
        "euro" => '€',
        "yen" => '¥',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn tokenizer_is_lenient() {
        let toks: Vec<Tok> = tokens(r#"<?xml version="1.0"?><!DOCTYPE html><p class='a>b' id=x>甲&nbsp;乙 &unknown; a < b<br/></p><!-- c --><![CDATA[<raw>]]>"#).collect();
        assert_eq!(
            toks,
            vec![
                Tok::Open { name: "p".into(), attrs: vec![("class".into(), "a>b".into()), ("id".into(), "x".into())], self_closing: false },
                Tok::Text("甲 乙 &unknown; a ".into()),
                Tok::Text("<".into()),
                Tok::Text(" b".into()),
                Tok::Open { name: "br".into(), attrs: vec![], self_closing: true },
                Tok::Close { name: "p".into() },
                Tok::Text("<raw>".into()),
            ]
        );
    }

    #[test]
    fn collapse_whitespace() {
        assert_eq!(collapse("  第一\n  回  "), "第一回");
        assert_eq!(collapse("Down the\n   Rabbit-Hole"), "Down the Rabbit-Hole");
        assert_eq!(collapse("中文 English 混排"), "中文 English 混排");
        assert_eq!(collapse("　　段首缩进"), "段首缩进");
    }

    #[test]
    fn resolve_paths() {
        assert_eq!(resolve("OEBPS/content.opf", "text/ch1.xhtml"), ("OEBPS/text/ch1.xhtml".into(), None));
        assert_eq!(resolve("OEBPS/text/nav.xhtml", "../text/ch%201.xhtml#s2"), ("OEBPS/text/ch 1.xhtml".into(), Some("s2".into())));
        assert_eq!(resolve("content.opf", "a.html"), ("a.html".into(), None));
        assert_eq!(resolve("OEBPS/a.html", "#n1"), ("OEBPS/a.html".into(), Some("n1".into())));
    }

    #[test]
    fn doc_paragraphs() {
        let d = Doc::parse(
            "<html><head><title>不要</title><style>p{}</style></head><body>\
             <h1 id='c1'>第一回</h1><p>灵根<ruby>育<rt>yù</rt></ruby>孕\n源流出。</p>\
             <div><p id='p2'>心性修持</p>大道生。</div><img src='a.png' alt='石猴'/>\
             <pre>line 1\nline 2</pre><table><tr><td>甲</td><td>乙</td></tr></table></body></html>",
        );
        assert_eq!(d.paras, ["第一回", "灵根育孕源流出。", "心性修持", "大道生。", "［插图：石猴］", "line 1", "line 2", "甲 乙"]);
        assert!(d.heading[0]);
        let h = Doc::parse("<body><hgroup><h2>I</h2><p>Down the Rabbit-Hole</p></hgroup><p>Alice was tired.</p></body>");
        assert_eq!(h.heading, [true, true, false]);
        assert!(!d.heading[1]);
        assert_eq!(d.ids["c1"], 0);
        assert_eq!(d.ids["p2"], 2);
    }

    #[test]
    fn package_and_tocs() {
        let opf = r#"<package><metadata><dc:title>西遊記</dc:title></metadata><manifest>
            <item id="nav" href="nav.xhtml" properties="nav" media-type="application/xhtml+xml"/>
            <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
            <item id="c1" href="text/c1.xhtml" media-type="application/xhtml+xml"/>
            <item id="note" href="text/note.xhtml" media-type="application/xhtml+xml"/>
            <item id="c2" href="text/c2.xhtml" media-type="application/xhtml+xml"/></manifest>
            <spine toc="ncx"><itemref idref="c1"/><itemref idref="note" linear="no"/><itemref idref="c2"/></spine></package>"#;
        let p = Package::parse(opf, "OEBPS/content.opf");
        assert_eq!(p.title.as_deref(), Some("西遊記"));
        assert_eq!(p.spine, ["OEBPS/text/c1.xhtml", "OEBPS/text/c2.xhtml"]);
        assert_eq!(p.nav.as_deref(), Some("OEBPS/nav.xhtml"));
        assert_eq!(p.ncx.as_deref(), Some("OEBPS/toc.ncx"));

        let nav = r#"<html><body><nav epub:type="landmarks"><a href="text/c2.xhtml">别的</a></nav>
            <nav epub:type="toc"><ol><li><a href="text/c1.xhtml">第一回<span> 石猴</span></a>
            <ol><li><a href="text/c1.xhtml#s2">一节</a></li></ol></li></ol></nav></body></html>"#;
        let toc = parse_nav(nav, "OEBPS/nav.xhtml");
        assert_eq!(toc.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), ["第一回 石猴", "一节"]);
        assert_eq!(toc[1].frag.as_deref(), Some("s2"));

        let ncx = r#"<ncx><docTitle><text>书名</text></docTitle><navMap><navPoint id="a"><navLabel><text>第一回</text></navLabel>
            <content src="text/c1.xhtml"/><navPoint id="b"><navLabel><text>一节</text></navLabel><content src="text/c1.xhtml#s2"/></navPoint></navPoint></navMap></ncx>"#;
        let toc = parse_ncx(ncx, "OEBPS/toc.ncx");
        assert_eq!(toc.iter().map(|e| (e.title.as_str(), e.path.as_str())).collect::<Vec<_>>(), [("第一回", "OEBPS/text/c1.xhtml"), ("一节", "OEBPS/text/c1.xhtml")]);
    }

    fn doc(paras: &[&str], heading: &[usize], ids: &[(&str, usize)]) -> Doc {
        Doc {
            paras: paras.iter().map(|s| s.to_string()).collect(),
            heading: (0..paras.len()).map(|i| heading.contains(&i)).collect(),
            ids: ids.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            raw: String::new(),
        }
    }

    fn entry(title: &str, path: &str, frag: Option<&str>) -> TocEntry {
        TocEntry { title: title.into(), path: path.into(), frag: frag.map(Into::into) }
    }

    #[test]
    fn split_by_toc_with_fragments() {
        let docs = vec![
            ("cover".to_string(), doc(&["［插图］"], &[], &[])),
            ("a".to_string(), doc(&["第一回", "正文一", "第二回", "正文二"], &[0, 2], &[("c2", 2)])),
            ("a2".to_string(), doc(&["正文二续"], &[], &[])),
        ];
        let toc = vec![
            entry("第一卷", "a", None),
            entry("第一回", "a", None),
            entry("第二回", "a", Some("c2")),
            entry("坏的", "a", None), // 倒退：忽略
            entry("不存在", "zzz", None),
        ];
        let parts = split(&docs, &toc);
        assert_eq!(
            parts,
            vec![
                Part { title: "开篇".into(), paras: vec!["［插图］".into()] },
                Part { title: "第一卷 · 第一回".into(), paras: vec!["正文一".into()] },
                Part { title: "第二回".into(), paras: vec!["正文二".into(), "正文二续".into()] },
            ]
        );
    }

    #[test]
    fn split_without_toc_uses_headings() {
        let docs = vec![
            ("a".to_string(), doc(&["Chapter 1", "text"], &[0], &[])),
            ("a-split".to_string(), doc(&["more"], &[], &[])),
            ("b".to_string(), doc(&["Chapter 2", "x"], &[0], &[])),
        ];
        let parts = split(&docs, &[]);
        assert_eq!(parts.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Chapter 1", "Chapter 2"]);
        assert_eq!(parts[0].paras, ["text", "more"]);

        let plain = vec![("a".to_string(), doc(&["x"], &[], &[])), ("b".to_string(), doc(&["y"], &[], &[]))];
        let parts = split(&plain, &[]);
        assert_eq!(parts.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["第 1 部分", "第 2 部分"]);
    }

    #[test]
    fn useless_toc_is_detected() {
        let big = Part { title: "开篇".into(), paras: vec!["正文".repeat(30_000)] };
        let small = Part { title: "版权".into(), paras: vec!["x".into()] };
        assert!(lopsided(&[small, big]));
        let even: Vec<Part> = (0..4).map(|i| Part { title: format!("{i}"), paras: vec!["正文".repeat(20_000)] }).collect();
        assert!(!lopsided(&even));
    }

    #[test]
    fn raw_text_keeps_source_lines() {
        let d = Doc::parse("<body><p>第一回　甲\n乙丙。</p><p>丁\n第二回</p></body>");
        assert_eq!(d.raw, "第一回　甲\n乙丙。\n丁\n第二回\n");
    }

    #[test]
    fn drm_detection() {
        let font = r#"<encryption><EncryptedData><EncryptionMethod Algorithm="http://www.idpf.org/2008/embedding"/>
            <CipherData><CipherReference URI="OEBPS/fonts/a.otf"/></CipherData></EncryptedData></encryption>"#;
        assert!(!content_encrypted(font));
        let drm = r#"<encryption><EncryptedData><EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/>
            <CipherData><CipherReference URI="OEBPS/ch1.xhtml"/></CipherData></EncryptedData></encryption>"#;
        assert!(content_encrypted(drm));
    }

    /// 生成一本小 EPUB，压缩包和解压后的文件夹（Apple Books 的存法）都要能打开。
    fn sample_files() -> Vec<(&'static str, String)> {
        vec![
            ("mimetype", "application/epub+zip".into()),
            ("META-INF/container.xml", r#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.into()),
            ("OEBPS/content.opf", r#"<package><metadata><dc:title>測試之書</dc:title></metadata><manifest>
                <item id="nav" href="nav.xhtml" properties="nav" media-type="application/xhtml+xml"/>
                <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
                <item id="c2" href="c2.xhtml" media-type="application/xhtml+xml"/></manifest>
                <spine><itemref idref="c1"/><itemref idref="c2"/></spine></package>"#.into()),
            ("OEBPS/nav.xhtml", r#"<html><body><nav epub:type="toc"><ol><li><a href="c1.xhtml">第一回 石猴出世</a></li><li><a href="c2.xhtml">第二回 拜師</a></li></ol></nav></body></html>"#.into()),
            ("OEBPS/c1.xhtml", "<html><body><h1>第一回 石猴出世</h1><p>花果山上有一塊仙石。</p><p>石猴出世，目運兩道金光。</p></body></html>".into()),
            ("OEBPS/c2.xhtml", "<html><body><h2>第二回 拜師</h2><p>悟空拜師學藝。</p></body></html>".into()),
        ]
    }

    #[test]
    fn opens_zip_and_folder() {
        let dir = std::env::temp_dir().join(format!("nr-epub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("book.epub");
        for (name, body) in sample_files() {
            let p = folder.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        let zipped = dir.join("zipped.epub");
        let mut z = zip::ZipWriter::new(File::create(&zipped).unwrap());
        for (name, body) in sample_files() {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();

        for path in [&folder, &zipped] {
            let book = open(path, &LoadOptions::default()).unwrap();
            assert_eq!(book.title, "測試之書");
            assert_eq!(title(path).as_deref(), Some("測試之書"));
            assert_eq!(book.chapters.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["第一回 石猴出世", "第二回 拜師"]);
            let paras: Vec<&str> = book.paragraphs(0).into_iter().map(|r| &book.text[r]).collect();
            assert_eq!(paras, ["花果山上有一塊仙石。", "石猴出世，目運兩道金光。"]);
            assert_eq!(book.search("悟空").len(), 1);
        }

        // 繁简转换
        let opts = LoadOptions { convert: clean::ZhConvert::ToSimplified, ..Default::default() };
        let book = open(&zipped, &opts).unwrap();
        assert_eq!(book.title, "测试之书");
        assert_eq!(book.chapters[1].title, "第二回 拜师");
        assert!(book.text.contains("悟空拜师学艺。"));

        // 有 DRM
        std::fs::write(folder.join("META-INF/sinf.xml"), "<sinf/>").unwrap();
        assert!(open(&folder, &LoadOptions::default()).err().unwrap().contains("DRM"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 用真实文件检查：NR_EPUB=/path/to/book.epub cargo test --release live_epub -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_epub() {
        let path = std::env::var("NR_EPUB").expect("设置 NR_EPUB");
        for p in path.split(',') {
            let t = std::time::Instant::now();
            match open(Path::new(p), &LoadOptions { purify: true, ..Default::default() }) {
                Ok(book) => {
                    println!("{}：{} 章，{} 字节，{:?}", book.title, book.chapters.len(), book.text.len(), t.elapsed());
                    for (i, c) in book.chapters.iter().enumerate().take(8) {
                        let first = book.paragraphs(i).first().map(|r| book.text[r.clone()].chars().take(30).collect::<String>()).unwrap_or_default();
                        println!("  {}  | {}", c.title, first);
                    }
                    if book.chapters.len() > 8 {
                        println!("  … {}", book.chapters.last().unwrap().title);
                    }
                }
                Err(e) => println!("{p}：{e}"),
            }
        }
    }
}

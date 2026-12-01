//! 书籍加载：编码识别、章节切分、段落、全文搜索。
//!
//! 思路：整本书解码成一个 `String` 常驻内存（13MB 的书只占约 13MB），
//! 章节只保存字节区间；界面每次只排版“当前这一章”，所以再大的书翻页也不卡。

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::clean::{self, Cleaner, Reflow, ZhConvert, trim};
use serde::{Deserialize, Serialize};

/// 单章超过这个字节数（约 4 万汉字）就拆成几部分，避免一次排版过多文字。
const MAX_CHAPTER_BYTES: usize = 120_000;
/// 完全找不到章节标题时，按这个大小（约 1 万汉字）自动分段。
const CHUNK_BYTES: usize = 30_000;
/// 全文搜索最多返回的条数。
pub const MAX_HITS: usize = 500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encoding {
    #[default]
    Auto,
    Utf8,
    Gbk,
    Big5,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    pub const CHOICES: [Encoding; 6] = [
        Encoding::Auto,
        Encoding::Utf8,
        Encoding::Gbk,
        Encoding::Big5,
        Encoding::Utf16Le,
        Encoding::Utf16Be,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Encoding::Auto => "自动识别",
            Encoding::Utf8 => "UTF-8",
            Encoding::Gbk => "GBK / GB18030（简体）",
            Encoding::Big5 => "Big5（繁体）",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chapter {
    pub title: String,
    /// 标题行起点（用于把搜索结果归到正确的章）。
    pub head: usize,
    /// 正文字节区间（不含标题行）。
    pub body: Range<usize>,
    /// 净化时隐藏/修改的行数
    pub hidden: usize,
    /// 去掉的重复行数
    pub repeated: usize,
}

/// 打开一本书时的处理选项（任一项变化都需要重新处理整本书）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadOptions {
    pub encoding: Encoding,
    pub purify: bool,
    pub custom_rules: Vec<String>,
    pub reflow: bool,
    pub convert: ZhConvert,
}

pub struct Book {
    pub path: PathBuf,
    pub title: String,
    pub text: String,
    /// 实际使用的编码（Auto 时为识别结果）。
    pub encoding: Encoding,
    pub chapters: Vec<Chapter>,
    /// PDF：每章是一页、每页整页一段（见 pdf.rs）
    pub pdf: bool,
}

pub struct Hit {
    pub pos: usize,
    pub chapter: usize,
    pub snippet: String,
}

impl Book {
    pub fn open(path: &Path, opts: &LoadOptions) -> Result<Book, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("无法读取文件：{e}"))?;
        if bytes.is_empty() {
            return Err("这个文件是空的。".into());
        }
        let (raw, encoding) = decode(bytes, opts.encoding);
        let raw = clean::convert(raw, opts.convert);
        let (text, chapters) = process(&raw, split_chapters(&raw), opts);
        let title = path
            .file_stem()
            .map(|s| s.to_string_lossy().trim_matches(['《', '》', ' ']).to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未命名".into());
        Ok(Book {
            path: path.to_path_buf(),
            title,
            text,
            encoding,
            chapters,
            pdf: false,
        })
    }

    /// PDF：每页一章，页文字原样保留（字符序号要和 PDFium 对齐，所以不裁剪）。
    pub fn from_pages(path: &Path, title: String, pages: Vec<String>, titles: Vec<String>) -> Book {
        let mut text = String::with_capacity(pages.iter().map(|p| p.len() + 1).sum());
        let mut chapters = Vec::with_capacity(pages.len());
        for (i, page) in pages.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            let start = text.len();
            text.push_str(page);
            chapters.push(Chapter {
                title: titles.get(i).cloned().unwrap_or_else(|| format!("第 {} 页", i + 1)),
                head: start,
                body: start..text.len(),
                hidden: 0,
                repeated: 0,
            });
        }
        Book { path: path.to_path_buf(), title, text, encoding: Encoding::Utf8, chapters, pdf: true }
    }

    #[cfg(test)]
    pub fn from_str(raw: &str, opts: &LoadOptions) -> Book {
        let raw = clean::convert(raw.to_string(), opts.convert);
        let (text, chapters) = process(&raw, split_chapters(&raw), opts);
        Book { path: PathBuf::from("/test.txt"), title: "测试".into(), text, encoding: Encoding::Utf8, chapters, pdf: false }
    }

    /// 某一章的段落（处理后每段一行），返回字节区间。
    pub fn paragraphs(&self, chapter: usize) -> Vec<Range<usize>> {
        let Some(ch) = self.chapters.get(chapter) else {
            return Vec::new();
        };
        if self.pdf {
            return if ch.body.is_empty() { Vec::new() } else { vec![ch.body.clone()] };
        }
        let mut out = Vec::new();
        let mut pos = ch.body.start;
        for line in self.text[ch.body.clone()].split_inclusive('\n') {
            let start = pos;
            pos += line.len();
            let trimmed = trim(line);
            if !trimmed.is_empty() {
                let offset = trimmed.as_ptr() as usize - line.as_ptr() as usize;
                out.push(start + offset..start + offset + trimmed.len());
            }
        }
        out
    }

    /// 字节位置属于第几章。
    pub fn chapter_of(&self, pos: usize) -> usize {
        self.chapters
            .partition_point(|c| c.head <= pos)
            .saturating_sub(1)
    }

    /// 全书进度（0.0 ~ 1.0），`within` 是本章内的阅读比例。
    pub fn progress(&self, chapter: usize, within: f32) -> f32 {
        let Some(ch) = self.chapters.get(chapter) else {
            return 0.0;
        };
        if self.pdf {
            return ((chapter as f32 + within.clamp(0.0, 1.0)) / self.chapters.len() as f32).clamp(0.0, 1.0);
        }
        let len = self.text.len().max(1) as f32;
        let here = ch.head as f32 + (ch.body.end - ch.head) as f32 * within.clamp(0.0, 1.0);
        (here / len).clamp(0.0, 1.0)
    }

    pub fn search(&self, query: &str) -> Vec<Hit> {
        if query.is_empty() {
            return Vec::new();
        }
        if self.pdf {
            // PDF 的词可能被换行拆开：忽略空白查找，且不跨页
            return crate::pdf::find_loose(&self.text, query)
                .into_iter()
                .filter(|r| self.chapter_of(r.start) == self.chapter_of(r.end - 1))
                .take(MAX_HITS)
                .map(|r| Hit { pos: r.start, chapter: self.chapter_of(r.start), snippet: crate::pdf::tidy(&snippet(&self.text, r.start, r.len())) })
                .collect();
        }
        self.text
            .match_indices(query)
            .take(MAX_HITS)
            .map(|(pos, m)| Hit {
                pos,
                chapter: self.chapter_of(pos),
                snippet: snippet(&self.text, pos, m.len()),
            })
            .collect()
    }
}

fn snippet(text: &str, pos: usize, len: usize) -> String {
    let before: String = {
        let mut chars: Vec<char> = text[..pos].chars().rev().take(14).collect();
        chars.reverse();
        chars.into_iter().collect()
    };
    let after: String = text[pos + len..].chars().take(22).collect();
    format!("…{}{}{}…", before, &text[pos..pos + len], after)
        .replace(['\n', '\r'], " ")
        .replace('\u{3000}', "")
}


/// 按章重建正文：标题行原样保留，正文每段一行（已净化、已合并断行）。
pub fn process(raw: &str, chapters: Vec<Chapter>, opts: &LoadOptions) -> (String, Vec<Chapter>) {
    let cleaner = Cleaner::new(opts.purify, &opts.custom_rules);
    let reflow = Reflow {
        width: if opts.reflow { clean::detect_wrap_width(raw) } else { None },
        indent: clean::uses_indent(raw),
    };
    let mut out = String::with_capacity(raw.len());
    let mut result = Vec::with_capacity(chapters.len());
    // 上一部分的比对用文字：超长章节被拆开后，重复内容可能跨在两部分之间
    let mut prev_keys: Vec<String> = Vec::new();
    for ch in chapters {
        let head = out.len();
        let heading = &raw[ch.head..ch.body.start];
        out.push_str(heading);
        if !heading.is_empty() && !heading.ends_with('\n') {
            out.push('\n');
        }
        let body_start = out.len();
        let mut hidden = 0;

        // 第一遍：净化，收集行（None = 空行，表示段落结束）
        struct Line<'a> {
            raw: &'a str,
            raw_len: usize,
            text: std::borrow::Cow<'a, str>,
        }
        let mut lines: Vec<Option<Line>> = Vec::new();
        for line in raw[ch.body.clone()].split('\n') {
            let t = trim(line);
            if t.is_empty() {
                lines.push(None);
                continue;
            }
            let Some(text) = cleaner.clean(t) else {
                hidden += 1;
                continue;
            };
            if text != t {
                hidden += 1;
            }
            lines.push(Some(Line { raw: line, raw_len: line.trim_end().chars().count(), text }));
        }

        // 第二遍：找出和前文重复的行
        let continued = ch.head == ch.body.start && !result.is_empty();
        let ctx = if continued { std::mem::take(&mut prev_keys) } else { Vec::new() };
        let ctx_len = ctx.len();
        let mut keys = ctx;
        keys.extend(lines.iter().flatten().map(|l| clean::repeat_key(&l.text)));
        let dup = if opts.purify { clean::find_repeats(&keys, ctx_len) } else { vec![false; keys.len()] };
        let repeated = dup.iter().filter(|&&d| d).count();
        prev_keys = keys.split_off(ctx_len);

        // 第三遍：输出，必要时合并断行
        let mut dup = dup[ctx_len..].iter();
        // (当前段落, 它最后一行原始字数)
        let mut cur: Option<(String, usize)> = None;
        let flush = |cur: &mut Option<(String, usize)>, out: &mut String| {
            if let Some((p, _)) = cur.take() {
                out.push_str(&p);
                out.push('\n');
            }
        };
        for line in lines {
            let Some(line) = line else {
                flush(&mut cur, &mut out); // 空行 = 段落结束
                continue;
            };
            if dup.next() == Some(&true) {
                continue;
            }
            match &mut cur {
                Some((p, last)) if reflow.should_merge(*last, line.raw, &line.text) => {
                    clean::join(p, &line.text);
                    *last = line.raw_len;
                }
                _ => {
                    flush(&mut cur, &mut out);
                    cur = Some((line.text.into_owned(), line.raw_len));
                }
            }
        }
        flush(&mut cur, &mut out);
        result.push(Chapter {
            title: ch.title,
            head,
            body: body_start..out.len(),
            hidden,
            repeated,
        });
    }
    (out, result)
}

// ---------------------------------------------------------------------------
// 编码

pub fn decode(bytes: Vec<u8>, wanted: Encoding) -> (String, Encoding) {
    let (text, used) = match wanted {
        Encoding::Auto => decode_auto(bytes),
        Encoding::Utf8 => (lossy(encoding_rs::UTF_8, &bytes), Encoding::Utf8),
        Encoding::Gbk => (lossy(encoding_rs::GB18030, &bytes), Encoding::Gbk),
        Encoding::Big5 => (lossy(encoding_rs::BIG5, &bytes), Encoding::Big5),
        Encoding::Utf16Le => (lossy(encoding_rs::UTF_16LE, &bytes), Encoding::Utf16Le),
        Encoding::Utf16Be => (lossy(encoding_rs::UTF_16BE, &bytes), Encoding::Utf16Be),
    };
    (normalize_newlines(text), used)
}

fn decode_auto(bytes: Vec<u8>) -> (String, Encoding) {
    if let Some((enc, _)) = encoding_rs::Encoding::for_bom(&bytes) {
        let used = if enc == encoding_rs::UTF_16LE {
            Encoding::Utf16Le
        } else if enc == encoding_rs::UTF_16BE {
            Encoding::Utf16Be
        } else {
            Encoding::Utf8
        };
        let (text, _, _) = enc.decode(&bytes); // decode() 会去掉 BOM
        return (text.into_owned(), used);
    }
    match String::from_utf8(bytes) {
        Ok(text) => (text, Encoding::Utf8),
        Err(err) => {
            let bytes = err.into_bytes();
            // 绝大部分是合法 UTF-8、只有零星坏字节：仍按 UTF-8 读，避免整本变乱码
            let utf8 = lossy(encoding_rs::UTF_8, &bytes);
            let bad = utf8.matches('\u{fffd}').count();
            if bad * 1000 < utf8.chars().count().max(1) {
                (utf8, Encoding::Utf8)
            } else {
                (lossy(encoding_rs::GB18030, &bytes), Encoding::Gbk)
            }
        }
    }
}

fn lossy(enc: &'static encoding_rs::Encoding, bytes: &[u8]) -> String {
    enc.decode_without_bom_handling(bytes).0.into_owned()
}

fn normalize_newlines(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    }
}

// ---------------------------------------------------------------------------
// 章节

static NUMBERED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^第[0-9０-９零〇一二三四五六七八九十百千万两]{1,12}[章节節回卷集部篇](.*)$").unwrap()
});
static SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:序章|序言|序|楔子|引子|前言|尾声|尾聲|后记|後記|番外|终章|終章|完本感言|上架感言)(.*)$").unwrap()
});
static ENGLISH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^chapter\s*\d+(.*)$").unwrap());

fn is_separator(c: char) -> bool {
    c.is_whitespace() || "：:、.．-—·_（(【[「".contains(c)
}

/// 判断一行（已 trim）是不是章节标题。
pub fn is_heading(line: &str) -> bool {
    let n = line.chars().count();
    if n == 0 || n > 50 {
        return false;
    }
    let first = line.chars().next().unwrap();
    if !matches!(first, '第' | '序' | '楔' | '引' | '前' | '尾' | '后' | '後' | '番' | '终' | '終' | '完' | '上' | 'C' | 'c') {
        return false;
    }
    let rest = if let Some(c) = NUMBERED.captures(line) {
        c.get(1).unwrap().as_str()
    } else if let Some(c) = SPECIAL.captures(line).or_else(|| ENGLISH.captures(line)) {
        let rest = c.get(1).unwrap().as_str();
        // “序言写得很好。” 这类正文不能算标题
        if !rest.is_empty() && !rest.starts_with(is_separator) {
            return false;
        }
        rest
    } else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    if rest.contains(['。', '；']) {
        return false;
    }
    if rest.starts_with(is_separator) {
        return true;
    }
    // “第一章年关将至” 也算；但 “第二节课下课了，……” 这种正文不算
    rest.chars().count() <= 20 && !rest.contains(['，', '！', '？', '：', '、', '“', '”', '"'])
}

pub fn split_chapters(text: &str) -> Vec<Chapter> {
    // (标题行起点, 正文起点, 标题)
    let mut heads: Vec<(usize, usize, &str)> = Vec::new();
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        let start = pos;
        pos += line.len();
        let t = trim(line);
        if is_heading(t) {
            heads.push((start, pos, t));
        }
    }

    let mut chapters = Vec::new();
    if heads.is_empty() {
        push_chunks(&mut chapters, text, None, 0, 0..text.len(), CHUNK_BYTES);
        return chapters;
    }

    let first = heads[0].0;
    if !trim(&text[..first]).is_empty() {
        push_split(&mut chapters, text, "开篇".into(), 0, 0..first);
    }

    // 只有标题没有正文的（比如 “第一卷 xxx” 紧跟着 “第1章”），把标题并到下一章
    let mut carry: Option<(usize, String)> = None;
    for (i, &(head, body_start, title)) in heads.iter().enumerate() {
        let end = heads.get(i + 1).map_or(text.len(), |h| h.0);
        let (head, title) = match carry.take() {
            Some((h, prev)) => (h, format!("{prev} · {title}")),
            None => (head, title.to_string()),
        };
        if trim(&text[body_start..end]).is_empty() && i + 1 < heads.len() {
            carry = Some((head, title));
            continue;
        }
        push_split(&mut chapters, text, title, head, body_start..end);
    }
    chapters
}

pub fn push_split(chapters: &mut Vec<Chapter>, text: &str, title: String, head: usize, body: Range<usize>) {
    if body.len() <= MAX_CHAPTER_BYTES {
        chapters.push(Chapter { title, head, body, hidden: 0, repeated: 0 });
    } else {
        push_chunks(chapters, text, Some(&title), head, body, MAX_CHAPTER_BYTES);
    }
}

/// 在换行处把 `body` 切成不超过 `limit` 字节的若干块。
fn push_chunks(
    chapters: &mut Vec<Chapter>,
    text: &str,
    title: Option<&str>,
    head: usize,
    body: Range<usize>,
    limit: usize,
) {
    let mut ranges = Vec::new();
    let mut start = body.start;
    while start < body.end {
        let mut end = (start + limit).min(body.end);
        if end < body.end {
            // 先退到字符边界，再尽量在换行处断开（没有换行就在该字符处断开）
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if let Some(p) = text[start..end].rfind('\n') {
                end = start + p + 1;
            }
        }
        ranges.push(start..end);
        start = end;
    }
    let n = ranges.len();
    for (k, r) in ranges.into_iter().enumerate() {
        let title = match title {
            Some(t) if n > 1 => format!("{t}（{}/{n}）", k + 1),
            Some(t) => t.to_string(),
            None => format!("第 {} 部分", k + 1),
        };
        let h = if k == 0 { head } else { r.start };
        chapters.push(Chapter { title, head: h, body: r, hidden: 0, repeated: 0 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings() {
        for yes in [
            "第1章",
            "第12章 年关将至",
            "第一千二百章 大结局",
            "第一章年关将至",
            "第三卷：风起",
            "第５章 突破！",
            "序章",
            "楔子 天外来客",
            "番外 悟空的童年",
            "Chapter 3 The Gourd",
        ] {
            assert!(is_heading(yes), "应识别为标题：{yes}");
        }
        for no in [
            "第二天一早，悟空就出门了。",
            "第二节课下课了，大家都跑出去玩",
            "序言写得很好。",
            "前面有一座山。",
            "上山",
            "",
        ] {
            assert!(!is_heading(no), "不应识别为标题：{no}");
        }
    }

    #[test]
    fn split_basic() {
        let text = "《书名》\n作者：某某\n第1章 开始\n　　正文一。\n\n　　正文二。\n第2章 继续\n正文三。\n";
        let chs = split_chapters(text);
        let titles: Vec<_> = chs.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["开篇", "第1章 开始", "第2章 继续"]);
        assert!(text[chs[1].body.clone()].contains("正文二"));
        assert!(!text[chs[1].body.clone()].contains("第1章"));
    }

    #[test]
    fn volume_title_merged() {
        let text = "第一卷 风起\n第1章 开始\n正文。\n第2章 继续\n正文。\n";
        let chs = split_chapters(text);
        assert_eq!(chs[0].title, "第一卷 风起 · 第1章 开始");
        assert_eq!(chs[0].head, 0);
        assert_eq!(chs.len(), 2);
    }

    #[test]
    fn no_headings_chunks() {
        let line = "这是一行没有标题的文字。\n";
        let text = line.repeat(10_000);
        let chs = split_chapters(&text);
        assert!(chs.len() > 1);
        assert_eq!(chs[0].title, "第 1 部分");
        assert_eq!(chs.last().unwrap().body.end, text.len());
        for c in &chs {
            assert!(text.is_char_boundary(c.body.start) && text.is_char_boundary(c.body.end));
        }
    }

    #[test]
    fn huge_chapter_split() {
        let body = "很长很长的一段话。\n".repeat(20_000);
        let text = format!("第1章 长\n{body}第2章 短\n结束。\n");
        let chs = split_chapters(&text);
        assert!(chs[0].title.starts_with("第1章 长（1/"));
        assert_eq!(chs.last().unwrap().title, "第2章 短");
    }

    #[test]
    fn decode_gbk_and_bom() {
        let (gbk, _, _) = encoding_rs::GB18030.encode("第1章 石猴\r\n悟空");
        let (text, enc) = decode(gbk.into_owned(), Encoding::Auto);
        assert_eq!(enc, Encoding::Gbk);
        assert_eq!(text, "第1章 石猴\n悟空");

        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("你好".as_bytes());
        assert_eq!(decode(bom, Encoding::Auto), ("你好".to_string(), Encoding::Utf8));

        let mut utf16: Vec<u8> = vec![0xFF, 0xFE];
        for u in "你好".encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode(utf16, Encoding::Auto), ("你好".to_string(), Encoding::Utf16Le));
    }

    #[test]
    fn mostly_utf8_stays_utf8() {
        let mut bytes = "正常的中文内容。".repeat(1000).into_bytes();
        bytes.push(0xFF);
        let (_, enc) = decode(bytes, Encoding::Auto);
        assert_eq!(enc, Encoding::Utf8);
    }

    #[test]
    fn paragraphs_and_search() {
        let text = "第1章 开始\n　　悟空出门。\n\n　　石猴发光。\n第2章 继续\n石猴又亮了。\n".to_string();
        let book = Book {
            path: PathBuf::new(),
            title: "t".into(),
            chapters: split_chapters(&text),
            text,
            encoding: Encoding::Utf8,
            pdf: false,
        };
        let paras = book.paragraphs(0);
        assert_eq!(paras.len(), 2);
        assert_eq!(&book.text[paras[1].clone()], "石猴发光。");
        let hits = book.search("石猴");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].chapter, 0);
        assert_eq!(hits[1].chapter, 1);
        assert_eq!(book.chapter_of(book.chapters[1].head), 1);
    }

    #[test]
    fn process_purifies_and_keeps_headings() {
        let raw = "第1章 出世\n石猴出世。\n天才一秒记住本站地址：www.example.com\n他看了看四周。www.biquge.com\n\n第2章 拜师\n悟空拜师。\n";
        let opts = LoadOptions { purify: true, reflow: true, ..Default::default() };
        let (text, chs) = process(raw, split_chapters(raw), &opts);
        assert_eq!(chs.len(), 2);
        assert_eq!(chs[0].hidden, 2);
        assert_eq!(&text[chs[0].body.clone()], "石猴出世。\n他看了看四周。\n");
        assert!(text[chs[1].head..].starts_with("第2章 拜师\n"));
        assert_eq!(chs[1].hidden, 0);

        let off = LoadOptions::default();
        let (text, chs) = process(raw, split_chapters(raw), &off);
        assert_eq!(chs[0].hidden, 0);
        assert!(text.contains("www.example.com"));
    }

    #[test]
    fn process_removes_repeated_tail() {
        let body = "悟空拜别了菩提祖师，驾起筋斗云回到花果山。\n众猴见大王回来，一齐跪下磕头。\n“大王，你可算回来了！”\n";
        let raw = format!("第1章 回山\n{body}他大怒。\n{body}…………\n第2章 下海\n悟空去东海借兵器。\n");
        let opts = LoadOptions { purify: true, ..Default::default() };
        let (text, chs) = process(&raw, split_chapters(&raw), &opts);
        assert_eq!(chs[0].repeated, 4);
        assert_eq!(&text[chs[0].body.clone()], format!("{body}他大怒。\n"));
        assert_eq!(chs[1].repeated, 0);
        // 关掉净化就原样保留
        let (_, chs) = process(&raw, split_chapters(&raw), &LoadOptions::default());
        assert_eq!(chs[0].repeated, 0);
    }

    #[test]
    fn process_reflows_hard_wrapped_text() {
        // 每行硬切 20 字，段首用全角空格缩进
        let para = "天地玄黄宇宙洪荒日月盈昃辰宿列张寒来暑往秋收冬藏闰余成岁律吕调阳云腾致雨露结为霜金生丽水。";
        let mut raw = String::from("第一章 开篇\n");
        for _ in 0..30 {
            let chars: Vec<char> = format!("　　{para}").chars().collect();
            for chunk in chars.chunks(22) {
                raw.push_str(&chunk.iter().collect::<String>());
                raw.push('\n');
            }
        }
        let opts = LoadOptions { reflow: true, ..Default::default() };
        let (text, chs) = process(&raw, split_chapters(&raw), &opts);
        let book = Book { path: PathBuf::new(), title: "t".into(), text, encoding: Encoding::Utf8, chapters: chs, pdf: false };
        let paras = book.paragraphs(0);
        assert_eq!(paras.len(), 30, "每段应合并成一行");
        assert_eq!(&book.text[paras[0].clone()], para);
    }

    #[test]
    fn traditional_headings() {
        assert!(is_heading("第一節 入門"));
        assert!(is_heading("尾聲"));
        assert!(is_heading("後記"));
    }

    /// 用真实文件检查：NOVEL=/path/to/book.txt cargo test --release real_file -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_file() {
        let path = std::env::var("NOVEL").expect("设置 NOVEL 环境变量");
        let t = std::time::Instant::now();
        let book = Book::open(Path::new(&path), &LoadOptions { purify: true, reflow: true, ..Default::default() }).unwrap();
        let open = t.elapsed();
        let t = std::time::Instant::now();
        let hits = book.search("石猴");
        println!(
            "{} bytes, {:?}, {} 章, 打开 {:?}, 搜索 {} 处 {:?}",
            book.text.len(), book.encoding, book.chapters.len(), open, hits.len(), t.elapsed()
        );
        for c in book.chapters.iter().take(3).chain(book.chapters.iter().rev().take(2)) {
            println!("  {}  ({} 字节)", c.title, c.body.len());
        }
        let hidden: usize = book.chapters.iter().map(|c| c.hidden).sum();
        let repeated: usize = book.chapters.iter().map(|c| c.repeated).sum();
        let rep_chs = book.chapters.iter().filter(|c| c.repeated > 0).count();
        println!("  净化 {hidden} 处，去重 {repeated} 行（{rep_chs} 章）");
        for c in book.chapters.iter().filter(|c| c.hidden > 0).take(3) {
            println!("    {} 隐藏 {}", c.title, c.hidden);
        }
        for r in book.paragraphs(1).iter().take(4) {
            println!("  | {}", &book.text[r.clone()]);
        }
        // 处理后仍在同一章里出现两次的长句（应该很少）
        let mut left = 0;
        for (i, c) in book.chapters.iter().enumerate() {
            let mut seen = std::collections::HashSet::new();
            for r in book.paragraphs(i) {
                let p = &book.text[r];
                if p.chars().count() >= 20 && !seen.insert(p) {
                    left += 1;
                    if left <= 5 {
                        println!("  残留重复 {}：{p}", c.title);
                    }
                }
            }
        }
        println!("  残留重复长句 {left} 处");
        if let Ok(dump) = std::env::var("DUMP") {
            std::fs::write(dump, &book.text).unwrap();
        }
        let biggest = book.chapters.iter().map(|c| c.body.len()).max().unwrap();
        println!("  最长一章 {biggest} 字节");
    }
}

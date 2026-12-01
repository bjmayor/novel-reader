//! 划线与笔记：数据、定位与重定位、合并、分段着色、导出。
//!
//! 正文会被净化、去重、繁简转换改动，所以划线除了位置（章、段、段内第几个字）
//! 还保存原文摘录；位置对不上时按摘录重新找。

use std::ops::Range;
use std::path::PathBuf;

use eframe::egui::Color32;
use serde::{Deserialize, Serialize};

use crate::book::Book;
use crate::clean::{self, ZhConvert};
use crate::state;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HlColor {
    #[default]
    Yellow,
    Green,
    Blue,
    Pink,
}

impl HlColor {
    pub const ALL: [HlColor; 4] = [HlColor::Yellow, HlColor::Green, HlColor::Blue, HlColor::Pink];

    pub fn label(self) -> &'static str {
        match self {
            Self::Yellow => "黄",
            Self::Green => "绿",
            Self::Blue => "蓝",
            Self::Pink => "粉",
        }
    }

    /// 荧光笔底色；夜间用暗色版本，保证浅色文字仍清楚。
    pub fn fill(self, dark: bool) -> Color32 {
        match (self, dark) {
            (Self::Yellow, false) => Color32::from_rgb(0xFF, 0xE5, 0x8A),
            (Self::Green, false) => Color32::from_rgb(0xBF, 0xE8, 0xAE),
            (Self::Blue, false) => Color32::from_rgb(0xB4, 0xD8, 0xF7),
            (Self::Pink, false) => Color32::from_rgb(0xF8, 0xC0, 0xD4),
            (Self::Yellow, true) => Color32::from_rgb(0x5E, 0x50, 0x1C),
            (Self::Green, true) => Color32::from_rgb(0x2D, 0x52, 0x30),
            (Self::Blue, true) => Color32::from_rgb(0x25, 0x45, 0x63),
            (Self::Pink, true) => Color32::from_rgb(0x5E, 0x2C, 0x44),
        }
    }

    /// 标记点、色块按钮用的饱和色。
    pub fn solid(self) -> Color32 {
        match self {
            Self::Yellow => Color32::from_rgb(0xE8, 0xB4, 0x00),
            Self::Green => Color32::from_rgb(0x4C, 0xAF, 0x50),
            Self::Blue => Color32::from_rgb(0x3A, 0x8E, 0xE6),
            Self::Pink => Color32::from_rgb(0xE5, 0x5B, 0x8F),
        }
    }
}

/// 处理后正文里的位置：本章第几段、段内第几个字（char）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TextPos {
    pub para: usize,
    pub ch: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    pub chapter: usize,
    pub start: TextPos,
    pub end: TextPos,
    /// 原文摘录；跨段时段与段之间是 '\n'
    pub quote: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Highlight {
    pub id: u64,
    pub anchor: Anchor,
    pub color: HlColor,
    #[serde(default)]
    pub note: String,
    pub created: u64,
    pub updated: u64,
    /// 本次打开时找不到原文（不保存）
    #[serde(skip)]
    pub lost: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoteFile {
    pub highlights: Vec<Highlight>,
}

pub fn path_for(book_id: &str) -> Option<PathBuf> {
    state::data_dir().map(|d| d.join("notes").join(format!("{book_id}.json")))
}

pub fn load(book_id: &str) -> NoteFile {
    path_for(book_id)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// 没有划线时删除文件。
pub fn store(book_id: &str, notes: &NoteFile) -> std::io::Result<()> {
    let Some(path) = path_for(book_id) else { return Ok(()) };
    if notes.highlights.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    state::write_atomic(&path, &serde_json::to_vec_pretty(notes).map_err(std::io::Error::other)?)
}

// ---------------------------------------------------------------------------
// 定位

/// 段内字符位置 → book.text 的字节位置。
fn byte_of(text: &str, paras: &[Range<usize>], p: TextPos) -> Option<usize> {
    let r = paras.get(p.para)?;
    let s = &text[r.clone()];
    let off = match s.char_indices().nth(p.ch) {
        Some((i, _)) => i,
        None if s.chars().count() == p.ch => s.len(),
        None => return None,
    };
    Some(r.start + off)
}

/// book.text 的字节位置 → 本章段内位置（落在段尾的 '\n' 上算上一段末尾）。
pub fn pos_of(text: &str, paras: &[Range<usize>], byte: usize) -> TextPos {
    if paras.is_empty() {
        return TextPos::default();
    }
    let i = paras.partition_point(|r| r.end < byte).min(paras.len() - 1);
    let r = &paras[i];
    let b = byte.clamp(r.start, r.end);
    TextPos { para: i, ch: text[r.start..b].chars().count() }
}

/// 取出 [start, end) 的文字；跨段时段间是 '\n'。
pub fn text_between(book: &Book, paras: &[Range<usize>], start: TextPos, end: TextPos) -> Option<String> {
    let (b0, b1) = (byte_of(&book.text, paras, start)?, byte_of(&book.text, paras, end)?);
    (b0 <= b1).then(|| book.text[b0..b1].to_string())
}

/// 在当前处理结果里找划线：先核对原位置，再按摘录（含繁/简两种写法）在本章、全书搜索。
pub fn resolve(book: &Book, a: &Anchor) -> Option<Anchor> {
    if a.quote.is_empty() {
        return None;
    }
    if a.chapter < book.chapters.len() {
        let paras = book.paragraphs(a.chapter);
        if text_between(book, &paras, a.start, a.end).as_deref() == Some(a.quote.as_str()) {
            return Some(a.clone());
        }
    }
    let mut quotes = vec![a.quote.clone()];
    for mode in [ZhConvert::ToSimplified, ZhConvert::ToTraditional] {
        let q = clean::convert(a.quote.clone(), mode);
        if !quotes.contains(&q) {
            quotes.push(q);
        }
    }
    let in_body = |i: usize| book.chapters[book.chapter_of(i)].body.contains(&i);
    for q in &quotes {
        let in_chapter = book.chapters.get(a.chapter).and_then(|c| {
            book.text[c.body.clone()].find(q.as_str()).map(|i| c.body.start + i)
        });
        // 全书：选离原章节最近、且在正文（不是标题）里的一处
        let found = in_chapter.or_else(|| {
            book.text
                .match_indices(q.as_str())
                .map(|(i, _)| i)
                .filter(|&i| in_body(i))
                .min_by_key(|&i| book.chapter_of(i).abs_diff(a.chapter))
        });
        if let Some(b0) = found {
            let chapter = book.chapter_of(b0);
            let paras = book.paragraphs(chapter);
            return Some(Anchor {
                chapter,
                start: pos_of(&book.text, &paras, b0),
                end: pos_of(&book.text, &paras, b0 + q.len()),
                quote: q.clone(),
            });
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 合并与着色

fn overlaps(a: &Anchor, b: &Anchor) -> bool {
    a.chapter == b.chapter && a.start < b.end && b.start < a.end
}

/// 加一条划线；和同章已有划线重叠时合并（范围取并集、笔记拼接、保留最早创建时间）。
/// `text` 根据起止位置取原文。返回新划线 id。
pub fn add(
    list: &mut Vec<Highlight>,
    mut anchor: Anchor,
    color: HlColor,
    text: impl Fn(TextPos, TextPos) -> String,
    now: u64,
) -> u64 {
    let mut notes = Vec::new();
    let mut created = now;
    // 范围扩大后可能又碰到别的划线，所以反复合并直到没有重叠
    let mut merged: Vec<Highlight> = Vec::new();
    while let Some(i) = list.iter().position(|h| !h.lost && overlaps(&h.anchor, &anchor)) {
        let h = list.remove(i);
        anchor.start = anchor.start.min(h.anchor.start);
        anchor.end = anchor.end.max(h.anchor.end);
        merged.push(h);
    }
    merged.sort_by_key(|h| h.anchor.start);
    for h in &merged {
        if !h.note.trim().is_empty() {
            notes.push(h.note.clone());
        }
        created = created.min(h.created);
    }
    anchor.quote = text(anchor.start, anchor.end);
    let id = list.iter().map(|h| h.id).max().unwrap_or(0).max(now * 1000) + 1;
    list.push(Highlight { id, anchor, color, note: notes.join("\n"), created, updated: now, lost: false });
    id
}

/// 某段上的划线：(段内字符区间, 颜色, 划线 id)。
pub fn para_spans(list: &[Highlight], chapter: usize, para: usize, para_len: usize) -> Vec<(Range<usize>, HlColor, u64)> {
    list.iter()
        .filter(|h| !h.lost && h.anchor.chapter == chapter && h.anchor.start.para <= para && para <= h.anchor.end.para)
        .map(|h| {
            let s = if h.anchor.start.para == para { h.anchor.start.ch } else { 0 };
            let e = if h.anchor.end.para == para { h.anchor.end.ch } else { para_len };
            (s.min(para_len)..e.min(para_len), h.color, h.id)
        })
        .filter(|(r, ..)| !r.is_empty())
        .collect()
}

/// 按字符区间着色的若干层（后面的覆盖前面的）→ 按字节切好的片段。
pub fn segments<T: Copy + PartialEq>(text: &str, layers: &[(Range<usize>, T)]) -> Vec<(Range<usize>, Option<T>)> {
    let bytes: Vec<usize> = text.char_indices().map(|(i, _)| i).chain(std::iter::once(text.len())).collect();
    let n = bytes.len() - 1;
    let mut cuts = vec![0, n];
    for (r, _) in layers {
        cuts.push(r.start.min(n));
        cuts.push(r.end.min(n));
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut out: Vec<(Range<usize>, Option<T>)> = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let v = layers.iter().rev().find(|(r, _)| r.start <= a && a < r.end).map(|(_, v)| *v);
        match out.last_mut() {
            Some((r, last)) if *last == v => r.end = bytes[b],
            _ => out.push((bytes[a]..bytes[b], v)),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 导出

pub fn export_markdown(title: &str, book: &Book, list: &[Highlight]) -> String {
    fn entry(out: &mut String, h: &Highlight) {
        // PDF 的摘录带排版空格，去掉（TXT 里汉字之间本来就没有空格，不受影响）
        for line in crate::pdf::tidy(&h.anchor.quote).lines() {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        if !h.note.trim().is_empty() {
            out.push_str(h.note.trim());
            out.push_str("\n\n");
        }
    }
    let mut out = format!("# {title} · 笔记\n\n");
    let mut found: Vec<&Highlight> = list.iter().filter(|h| !h.lost).collect();
    found.sort_by_key(|h| (h.anchor.chapter, h.anchor.start));
    let mut last = None;
    for h in found {
        if last != Some(h.anchor.chapter) {
            let t = book.chapters.get(h.anchor.chapter).map_or("", |c| c.title.as_str());
            out.push_str(&format!("## {t}\n\n"));
            last = Some(h.anchor.chapter);
        }
        entry(&mut out, h);
    }
    let lost: Vec<&Highlight> = list.iter().filter(|h| h.lost).collect();
    if !lost.is_empty() {
        out.push_str("## 找不到原文的划线\n\n");
        for h in lost {
            entry(&mut out, h);
        }
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::LoadOptions;

    fn sample(convert: ZhConvert) -> Book {
        let raw = "第1章 出世\n东胜神洲有一座花果山。\n山顶有一块仙石。\n石头里蹦出一只猴子。\n第2章 学艺\n猴王漂洋过海去学艺。\n";
        Book::from_str(raw, &LoadOptions { convert, ..Default::default() })
    }

    fn hl(id: u64, ch: usize, s: (usize, usize), e: (usize, usize), note: &str) -> Highlight {
        Highlight {
            id,
            anchor: Anchor {
                chapter: ch,
                start: TextPos { para: s.0, ch: s.1 },
                end: TextPos { para: e.0, ch: e.1 },
                quote: String::new(),
            },
            color: HlColor::Yellow,
            note: note.into(),
            created: id,
            updated: id,
            lost: false,
        }
    }

    #[test]
    fn sample_layout() {
        let b = sample(ZhConvert::None);
        let titles: Vec<&str> = b.chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["第1章 出世", "第2章 学艺"]);
    }

    #[test]
    fn notefile_roundtrip_skips_lost() {
        let mut h = hl(1, 2, (0, 1), (1, 3), "好");
        h.lost = true;
        let f = NoteFile { highlights: vec![h] };
        let back: NoteFile = serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
        assert!(!back.highlights[0].lost);
        assert_eq!(back.highlights[0].anchor, f.highlights[0].anchor);
    }

    #[test]
    fn text_between_spans_paragraphs() {
        let b = sample(ZhConvert::None);
        let paras = b.paragraphs(0);
        let t = text_between(&b, &paras, TextPos { para: 0, ch: 7 }, TextPos { para: 1, ch: 2 }).unwrap();
        assert_eq!(t, "花果山。\n山顶");
        assert_eq!(pos_of(&b.text, &paras, paras[1].start + "山顶".len()), TextPos { para: 1, ch: 2 });
        assert_eq!(text_between(&b, &paras, TextPos { para: 0, ch: 99 }, TextPos { para: 1, ch: 0 }), None);
    }

    #[test]
    fn resolve_keeps_valid_and_relocates() {
        let b = sample(ZhConvert::None);
        let a = Anchor { chapter: 0, start: TextPos { para: 1, ch: 0 }, end: TextPos { para: 1, ch: 4 }, quote: "山顶有一".into() };
        assert_eq!(resolve(&b, &a), Some(a.clone()));
        // 位置错了，但摘录还在本章
        let moved = Anchor { start: TextPos { para: 0, ch: 0 }, end: TextPos { para: 0, ch: 4 }, ..a.clone() };
        assert_eq!(resolve(&b, &moved), Some(a.clone()));
        // 章号也变了：全书搜索
        let far = Anchor { chapter: 0, start: TextPos::default(), end: TextPos::default(), quote: "漂洋过海".into() };
        let r = resolve(&b, &far).unwrap();
        assert_eq!((r.chapter, r.start, r.end), (1, TextPos { para: 0, ch: 2 }, TextPos { para: 0, ch: 6 }));
        // 原文没了
        let gone = Anchor { quote: "金箍棒".into(), ..a };
        assert_eq!(resolve(&b, &gone), None);
    }

    #[test]
    fn resolve_survives_zh_conversion() {
        let a = Anchor { chapter: 0, start: TextPos { para: 2, ch: 0 }, end: TextPos { para: 2, ch: 4 }, quote: "石头里蹦".into() };
        let trad = sample(ZhConvert::ToTraditional);
        let r = resolve(&trad, &a).unwrap();
        assert_eq!(r.quote, "石頭裏蹦");
        assert_eq!((r.start, r.end), (a.start, a.end));
        // 再切回简体（摘录已更新成繁体）
        let simp = sample(ZhConvert::None);
        assert_eq!(resolve(&simp, &r).unwrap().quote, "石头里蹦");
    }

    #[test]
    fn add_merges_overlaps() {
        let mut list = vec![hl(1, 0, (0, 2), (0, 5), "甲"), hl(2, 0, (1, 0), (1, 3), "乙"), hl(3, 1, (0, 0), (0, 9), "")];
        let new = Anchor { chapter: 0, start: TextPos { para: 0, ch: 4 }, end: TextPos { para: 1, ch: 1 }, quote: String::new() };
        let id = add(&mut list, new, HlColor::Green, |s, e| format!("{}-{}", s.para, e.para), 10);
        assert_eq!(list.len(), 2, "1、2 被并进新划线，3 在别的章不动");
        let m = list.iter().find(|h| h.id == id).unwrap();
        assert_eq!((m.anchor.start, m.anchor.end), (TextPos { para: 0, ch: 2 }, TextPos { para: 1, ch: 3 }));
        assert_eq!((m.color, m.note.as_str(), m.created, m.anchor.quote.as_str()), (HlColor::Green, "甲\n乙", 1, "0-1"));
        // 首尾相接不算重叠
        let next = Anchor { chapter: 0, start: TextPos { para: 1, ch: 3 }, end: TextPos { para: 1, ch: 5 }, quote: String::new() };
        add(&mut list, next, HlColor::Pink, |_, _| String::new(), 11);
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn spans_and_segments() {
        let list = vec![hl(1, 0, (0, 2), (1, 1), ""), hl(2, 0, (2, 0), (2, 1), "")];
        assert_eq!(para_spans(&list, 0, 0, 6).iter().map(|s| s.0.clone()).collect::<Vec<_>>(), vec![2..6]);
        assert_eq!(para_spans(&list, 0, 1, 4)[0].0, 0..1);
        assert!(para_spans(&list, 1, 0, 4).is_empty());
        // 后面的层盖住前面的层
        let segs = segments("一二三四五", &[(1..4, 'a'), (2..3, 'b')]);
        assert_eq!(segs, vec![(0..3, None), (3..6, Some('a')), (6..9, Some('b')), (9..12, Some('a')), (12..15, None)]);
        assert_eq!(segments("", &[(0..3, 'a')]), vec![]);
    }

    #[test]
    fn export_groups_by_chapter() {
        let b = sample(ZhConvert::None);
        let mut a = hl(1, 0, (0, 0), (0, 2), "开头");
        a.anchor.quote = "东胜".into();
        let mut c = hl(2, 0, (1, 0), (2, 2), "");
        c.anchor.quote = "山顶有一块仙石。\n石头".into();
        let mut d = hl(4, 1, (0, 0), (0, 2), "");
        d.anchor.quote = "猴王".into();
        let mut lost = hl(3, 0, (0, 0), (0, 1), "丢了");
        lost.anchor.quote = "金箍棒".into();
        lost.lost = true;
        let md = export_markdown("西游记", &b, &[d, c, a, lost]);
        assert_eq!(
            md,
            "# 西游记 · 笔记\n\n## 第1章 出世\n\n> 东胜\n\n开头\n\n> 山顶有一块仙石。\n> 石头\n\n## 第2章 学艺\n\n> 猴王\n\n## 找不到原文的划线\n\n> 金箍棒\n\n丢了\n"
        );
    }
}

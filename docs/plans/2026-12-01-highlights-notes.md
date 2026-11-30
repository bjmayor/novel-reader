# 划线与笔记（一期）Implementation Plan

> **For Claude:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** 在 TXT 正文上拖动选字、划线（4 色）、写笔记；笔记面板浏览/跳转/导出 Markdown；划线在改净化/繁简设置后仍能找回。

**Architecture:** 纯逻辑放新模块 `src/notes.rs`（数据结构、存取、定位/重定位、合并、分段着色、导出），全部单元测试覆盖；`src/app.rs` 只负责交互和绘制：段落改为手动 `allocate_exact_size + painter.galley`，在整块正文区域上用一个 `click_and_drag` 的 Response 实现跨段选区。每本书在 `BookRecord` 里有固定 `id`，笔记存 `storage_dir/notes/<id>.json`。

**Tech Stack:** Rust 2024，eframe/egui 0.37（`Galley::cursor_from_pos` / `pos_from_cursor`，`CCursor{index: CharIndex}` 为字符序号），serde_json，rfd 保存对话框。

设计见 `docs/plans/2026-12-01-highlights-tts-pdf-design.md`（一期部分）。

## 关键事实（实现前必读）

- 处理后的 `book.text` 每段一行、已 trim、非空；`Book::paragraphs(ch)` 返回本章各段字节区间，相邻段之间恰好隔一个 `'\n'`。所以跨段摘录 = `book.text[b0..b1]`（段间自带 `'\n'`），按摘录搜索也直接在 `book.text` 上做。
- 段首缩进开启时，`paragraph_job` 先 append 了 `"\u{3000}\u{3000}"`（2 个字符），galley 的字符序号要减去缩进字符数才是段内序号。
- `CCursor.index` 是 `CharIndex(pub usize)`，按 char 计。
- 桌面上 ScrollArea 默认不支持拖动滚动（`DragScroll::OnTouch`），不会和拖选冲突。
- 现有 `egui::Label` 默认可选中文字（`selectable_labels`），换成手动绘制后不再有这个行为。

---

### Task 1: 书的固定编号与数据目录

**Files:**
- Modify: `src/state.rs`

**Step 1: 写失败的测试**（加到 `state.rs` 末尾）

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_assigns_stable_id() {
        let mut s = Saved::default();
        let p = Path::new("/tmp/a.txt");
        let id = s.touch(p, "a").id.clone();
        assert_eq!(id.len(), 16);
        s.touch(Path::new("/tmp/b.txt"), "b");
        assert_eq!(s.touch(p, "a").id, id, "再次打开不应换编号");
        // 旧存档里没有 id 字段也能读
        let old = r#"{"books":[{"path":"/x.txt","title":"x","chapter":0,"chapter_title":"","scroll":0,"progress":0,"last_read":0}]}"#;
        let s: Saved = serde_json::from_str(old).unwrap();
        assert!(s.books[0].id.is_empty());
    }
}
```

**Step 2:** `cargo test touch_assigns` → 编译失败（没有 `id` 字段）。

**Step 3: 实现**
- `BookRecord` 加 `#[serde(default)] pub id: String`（放在 `encoding` 后）；`touch()` 新建记录时 `id: String::new()`，并在返回前 `if rec.id.is_empty() { rec.id = new_id(path); }`。
- 新增：
```rust
pub fn data_dir() -> Option<PathBuf> {
    eframe::storage_dir("novel-reader")
}

/// 新书编号：路径 + 当前纳秒的哈希，16 位十六进制。
pub fn new_id(seed: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut h);
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0).hash(&mut h);
    format!("{:016x}", h.finish())
}

/// 先写临时文件再改名。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}
```
- `store_path()` 改用 `data_dir()`；`store()` 改用 `write_atomic`。

**Step 4:** `cargo test` 全绿。

**Step 5:** `git commit -am "feat(state): 书架记录加固定编号"`

---

### Task 2: notes 模块——数据结构与存取

**Files:**
- Create: `src/notes.rs`
- Modify: `src/main.rs`（`mod notes;`）、`src/book.rs`（测试辅助）

**Step 1: 测试辅助**——`book.rs` 的 `impl Book` 里加：
```rust
#[cfg(test)]
pub fn from_str(raw: &str, opts: &LoadOptions) -> Book {
    let raw = clean::convert(raw.to_string(), opts.convert);
    let (text, chapters) = process(&raw, split_chapters(&raw), opts);
    Book { path: PathBuf::from("/test.txt"), title: "测试".into(), text, encoding: Encoding::Utf8, chapters }
}
```

**Step 2: 数据结构**（`src/notes.rs`）
```rust
//! 划线与笔记：数据、定位与重定位、合并、分段着色、导出。

use std::ops::Range;
use std::path::PathBuf;

use eframe::egui::Color32;
use serde::{Deserialize, Serialize};

use crate::book::Book;
use crate::clean::{self, ZhConvert};
use crate::state;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HlColor { #[default] Yellow, Green, Blue, Pink }

impl HlColor {
    pub const ALL: [HlColor; 4] = [HlColor::Yellow, HlColor::Green, HlColor::Blue, HlColor::Pink];
    pub fn label(self) -> &'static str { match self { Self::Yellow => "黄", Self::Green => "绿", Self::Blue => "蓝", Self::Pink => "粉" } }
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
pub struct TextPos { pub para: usize, pub ch: usize }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Anchor { pub chapter: usize, pub start: TextPos, pub end: TextPos, pub quote: String }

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
pub struct NoteFile { pub highlights: Vec<Highlight> }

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
```

**Step 3: 测试**
```rust
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notefile_roundtrip_skips_lost() {
        let h = Highlight { id: 1, anchor: Anchor { chapter: 2, start: TextPos { para: 0, ch: 1 }, end: TextPos { para: 1, ch: 3 }, quote: "猴王\n出世".into() }, color: HlColor::Blue, note: "好".into(), created: 5, updated: 6, lost: true };
        let f = NoteFile { highlights: vec![h] };
        let back: NoteFile = serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
        assert!(!back.highlights[0].lost);
        assert_eq!(back.highlights[0].anchor, f.highlights[0].anchor);
    }
}
```

**Step 4:** `cargo test notes` 通过（`dead_code` 警告可暂时忽略，最后一个任务前必须清零）。

**Step 5:** commit `feat(notes): 划线数据结构与存取`

---

### Task 3: 取文字、按位置/按摘录定位

**Files:** Modify `src/notes.rs`

**Step 1: 失败的测试**
```rust
fn sample(convert: ZhConvert) -> Book {
    let raw = "第1章 出世\n东胜神洲有一座花果山。\n山顶有一块仙石。\n石头里蹦出一只猴子。\n第2章 学艺\n猴王漂洋过海去学艺。\n";
    Book::from_str(raw, &crate::book::LoadOptions { convert, ..Default::default() })
}

#[test]
fn text_between_spans_paragraphs() {
    let b = sample(ZhConvert::None);
    let paras = b.paragraphs(1);
    let t = text_between(&b, &paras, TextPos { para: 0, ch: 7 }, TextPos { para: 1, ch: 2 }).unwrap();
    assert_eq!(t, "花果山。\n山顶");
    assert_eq!(pos_of(&b.text, &paras, paras[1].start + "山顶".len()), TextPos { para: 1, ch: 2 });
}

#[test]
fn resolve_keeps_valid_and_relocates() {
    let b = sample(ZhConvert::None);
    let a = Anchor { chapter: 1, start: TextPos { para: 1, ch: 0 }, end: TextPos { para: 1, ch: 4 }, quote: "山顶有一".into() };
    assert_eq!(resolve(&b, &a), Some(a.clone()));
    // 位置错了，但摘录还在本章
    let moved = Anchor { start: TextPos { para: 0, ch: 0 }, end: TextPos { para: 0, ch: 4 }, ..a.clone() };
    assert_eq!(resolve(&b, &moved), Some(a.clone()));
    // 章号也变了：全书搜索
    let far = Anchor { chapter: 2, start: TextPos::default(), end: TextPos::default(), quote: "漂洋过海".into() };
    let r = resolve(&b, &far).unwrap();
    assert_eq!((r.chapter, r.start, r.end), (2, TextPos { para: 0, ch: 2 }, TextPos { para: 0, ch: 6 }));
    // 原文没了
    let gone = Anchor { quote: "金箍棒".into(), ..a };
    assert_eq!(resolve(&b, &gone), None);
}

#[test]
fn resolve_survives_zh_conversion() {
    let a = Anchor { chapter: 1, start: TextPos { para: 2, ch: 0 }, end: TextPos { para: 2, ch: 4 }, quote: "石头里蹦".into() };
    let trad = sample(ZhConvert::ToTraditional);
    let r = resolve(&trad, &a).unwrap();
    assert_eq!(r.quote, "石頭裡蹦");
    // 再切回简体（摘录已更新成繁体）
    let simp = sample(ZhConvert::None);
    assert_eq!(resolve(&simp, &r).unwrap().quote, "石头里蹦");
}
```
（`chapters[0]` 是“开篇”还是第1章取决于 split 规则：开头就是标题时没有“开篇”，所以第1章下标是 0。**先跑一次测试确认章节下标**，按实际调整测试里的 `chapter` 值，而不是改实现。）

**Step 2:** `cargo test notes` → 编译失败。

**Step 3: 实现**
```rust
/// 段内字符位置 → book.text 的字节位置。
fn byte_of(text: &str, paras: &[Range<usize>], p: TextPos) -> Option<usize> {
    let r = paras.get(p.para)?;
    let s = &text[r.clone()];
    if p.ch == 0 { return Some(r.start); }
    let off = s.char_indices().nth(p.ch).map(|(i, _)| i).or_else(|| (s.chars().count() == p.ch).then_some(s.len()))?;
    Some(r.start + off)
}

/// book.text 的字节位置 → 本章段内位置（落在段尾 '\n' 上算上一段末尾）。
pub fn pos_of(text: &str, paras: &[Range<usize>], byte: usize) -> TextPos {
    let i = paras.partition_point(|r| r.end < byte).min(paras.len().saturating_sub(1));
    let r = &paras[i];
    let b = byte.clamp(r.start, r.end);
    TextPos { para: i, ch: text[r.start..b].chars().count() }
}

pub fn text_between(book: &Book, paras: &[Range<usize>], start: TextPos, end: TextPos) -> Option<String> {
    let (b0, b1) = (byte_of(&book.text, paras, start)?, byte_of(&book.text, paras, end)?);
    (b0 <= b1).then(|| book.text[b0..b1].to_string())
}

/// 在当前处理结果里找划线：先核对原位置，再在本章、全书按摘录（含繁/简两种写法）搜索。
pub fn resolve(book: &Book, a: &Anchor) -> Option<Anchor> {
    if a.quote.is_empty() { return None; }
    if a.chapter < book.chapters.len() {
        let paras = book.paragraphs(a.chapter);
        if text_between(book, &paras, a.start, a.end).as_deref() == Some(a.quote.as_str()) {
            return Some(a.clone());
        }
    }
    let mut quotes = vec![a.quote.clone()];
    for mode in [ZhConvert::ToSimplified, ZhConvert::ToTraditional] {
        let q = clean::convert(a.quote.clone(), mode);
        if !quotes.contains(&q) { quotes.push(q); }
    }
    for q in &quotes {
        let in_chapter = book.chapters.get(a.chapter).and_then(|c| {
            book.text[c.body.clone()].find(q.as_str()).map(|i| c.body.start + i)
        });
        let found = in_chapter.or_else(|| {
            // 全书：选离原章节最近、且落在正文（不是标题）里的一处
            book.text.match_indices(q.as_str()).map(|(i, _)| i)
                .filter(|&i| { let c = book.chapter_of(i); book.chapters[c].body.contains(&i) })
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
```
（实现前看一眼 `Book::chapter_of` 的签名，确认它接收字节位置、返回章下标。）

**Step 4:** `cargo test notes` 全绿。

**Step 5:** commit `feat(notes): 按位置和摘录定位划线`

---

### Task 4: 合并重叠划线、每段着色区间、分段

**Files:** Modify `src/notes.rs`

**Step 1: 测试**
```rust
fn hl(id: u64, ch: usize, s: (usize, usize), e: (usize, usize), note: &str) -> Highlight {
    Highlight { id, anchor: Anchor { chapter: ch, start: TextPos { para: s.0, ch: s.1 }, end: TextPos { para: e.0, ch: e.1 }, quote: String::new() }, color: HlColor::Yellow, note: note.into(), created: id, updated: id, lost: false }
}

#[test]
fn add_merges_overlaps() {
    let mut list = vec![hl(1, 0, (0, 2), (0, 5), "甲"), hl(2, 0, (1, 0), (1, 3), ""), hl(3, 1, (0, 0), (0, 9), "")];
    let new = Anchor { chapter: 0, start: TextPos { para: 0, ch: 4 }, end: TextPos { para: 1, ch: 1 }, quote: String::new() };
    let id = add(&mut list, new, HlColor::Green, |s, e| format!("{}-{}", s.para, e.para), 10);
    assert_eq!(list.len(), 2, "1、2 被并进新划线，3 在别的章不动");
    let m = list.iter().find(|h| h.id == id).unwrap();
    assert_eq!((m.anchor.start, m.anchor.end), (TextPos { para: 0, ch: 2 }, TextPos { para: 1, ch: 3 }));
    assert_eq!((m.color, m.note.as_str(), m.created, m.anchor.quote.as_str()), (HlColor::Green, "甲", 1, "0-1"));
}

#[test]
fn spans_and_segments() {
    let list = vec![hl(1, 0, (0, 2), (1, 1), ""), hl(2, 0, (2, 0), (2, 1), "")];
    assert_eq!(para_spans(&list, 0, 0, 6).iter().map(|s| s.0.clone()).collect::<Vec<_>>(), vec![2..6]);
    assert_eq!(para_spans(&list, 0, 1, 4)[0].0, 0..1);
    // 后面的层盖住前面的层
    let segs = segments("一二三四五", &[(1..4, 'a'), (2..3, 'b')]);
    assert_eq!(segs, vec![(0..3, None), (3..6, Some('a')), (6..9, Some('b')), (9..12, Some('a')), (12..15, None)]);
}
```

**Step 2:** 跑测试 → 编译失败。

**Step 3: 实现**
```rust
fn overlaps(a: &Anchor, b: &Anchor) -> bool {
    a.chapter == b.chapter && a.start < b.end && b.start < a.end
}

/// 加一条划线；和同章已有划线重叠时合并（范围取并集、笔记拼接、保留最早创建时间）。返回新划线 id。
pub fn add(list: &mut Vec<Highlight>, mut anchor: Anchor, color: HlColor, text: impl Fn(TextPos, TextPos) -> String, now: u64) -> u64 {
    let mut notes = Vec::new();
    let mut created = now;
    list.retain(|h| {
        if h.lost || !overlaps(&h.anchor, &anchor) { return true; }
        anchor.start = anchor.start.min(h.anchor.start);
        anchor.end = anchor.end.max(h.anchor.end);
        if !h.note.trim().is_empty() { notes.push(h.note.clone()); }
        created = created.min(h.created);
        false
    });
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

/// 按字符区间着色的层（后面的覆盖前面的）→ 按字节切好的片段。
pub fn segments<T: Copy + PartialEq>(text: &str, layers: &[(Range<usize>, T)]) -> Vec<(Range<usize>, Option<T>)> {
    let bytes: Vec<usize> = text.char_indices().map(|(i, _)| i).chain(std::iter::once(text.len())).collect();
    let n = bytes.len() - 1;
    let mut cuts = vec![0, n];
    for (r, _) in layers { cuts.push(r.start.min(n)); cuts.push(r.end.min(n)); }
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
```

**Step 4:** 测试通过。**Step 5:** commit `feat(notes): 合并重叠划线与分段着色`

---

### Task 5: 导出 Markdown

**Files:** Modify `src/notes.rs`

**Step 1: 测试**
```rust
#[test]
fn export_groups_by_chapter() {
    let b = sample(ZhConvert::None);
    let mut a = hl(1, 0, (0, 0), (0, 2), "开头");
    a.anchor.quote = "东胜".into();
    let mut c = hl(2, 0, (1, 0), (2, 2), "");
    c.anchor.quote = "山顶有一块仙石。\n石头".into();
    let mut lost = hl(3, 0, (0, 0), (0, 1), "丢了");
    lost.anchor.quote = "金箍棒".into();
    lost.lost = true;
    let md = export_markdown("西游记", &b, &[c, a, lost]);
    assert_eq!(md, "# 西游记 · 笔记\n\n## 第1章 出世\n\n> 东胜\n\n开头\n\n> 山顶有一块仙石。\n> 石头\n\n## 找不到原文的划线\n\n> 金箍棒\n\n丢了\n");
}
```
（章节标题以 `b.chapters[i].title` 为准，跑一次确认后修正期望字符串。）

**Step 2:** 跑测试 → 失败。

**Step 3: 实现**
```rust
pub fn export_markdown(title: &str, book: &Book, list: &[Highlight]) -> String {
    fn entry(out: &mut String, h: &Highlight) {
        for line in h.anchor.quote.lines() {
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
        for h in lost { entry(&mut out, h); }
    }
    while out.ends_with("\n\n") { out.pop(); }
    out
}
```

**Step 4:** 通过。**Step 5:** commit `feat(notes): 导出 Markdown`

---

### Task 6: 加载/重定位笔记，段落改为手动绘制并显示划线

**Files:** Modify `src/app.rs`

**Step 1: 状态**——`ReaderApp` 新增字段（并在 `new()` 里初始化）：
```rust
// 划线笔记
notes: notes::NoteFile,
notes_book: Option<String>,          // 当前笔记属于哪个书编号
sel: Option<(TextPos, TextPos)>,     // (按下处, 当前处)，未排序
selecting: bool,
menu: Option<Menu>,
note_edit: Option<NoteEdit>,
last_color: HlColor,
show_notes: bool,
notes_filter: Option<HlColor>,
notes_only_text: bool,
confirm_remove: Option<PathBuf>,
```
```rust
enum Menu { Selection(egui::Pos2), Highlight(u64, egui::Pos2) }
struct NoteEdit { id: Option<u64>, quote: String, text: String }   // id=None：从选区新建
```

**Step 2: 加载与重定位**——新方法，`install_book` 末尾调用：
```rust
fn load_notes(&mut self) {
    let Some(book) = &self.book else { return };
    let Some(id) = self.saved.record(&book.path).map(|r| r.id.clone()) else { return };
    if self.notes_book.as_deref() != Some(id.as_str()) {
        self.notes = notes::load(&id);
        self.notes_book = Some(id);
    }
    let mut changed = false;
    for h in &mut self.notes.highlights {
        match notes::resolve(book, &h.anchor) {
            Some(a) => { changed |= a != h.anchor; h.anchor = a; h.lost = false; }
            None => h.lost = true,
        }
    }
    if changed { self.save_notes(); }
}

fn save_notes(&mut self) {
    if let Some(id) = &self.notes_book && let Err(e) = notes::store(id, &self.notes) {
        self.error = Some(format!("保存笔记失败：{e}"));
    }
}
```
`go_to()` 里切章时清空 `self.sel = None; self.menu = None;`。

**Step 3: 段落着色**——把 `paragraph_job` 改成接收已切好的片段：
```rust
fn paragraph_job(text: &str, s: &Settings, width: f32, segs: &[(Range<usize>, Option<Color32>)]) -> LayoutJob {
    // fmt 同原来
    // 缩进照旧 append
    for (r, bg) in segs {
        let mut f = fmt.clone();
        if let Some(c) = bg { f.background = *c; }
        job.append(&text[r.clone()], 0.0, f);
    }
    job
}
```
`reading()` 里每段构造层：搜索命中（`theme.highlight()`，用 `match_indices` 转成字符区间）→ 划线（`HlColor::fill(theme.dark())`）→ 选区（夜间 `#3A5A80`，其他 `#B3D4FC`），调用 `notes::segments`。

**Step 4: 手动绘制**——循环里替换 `ui.add(egui::Label::new(galley))`：
```rust
let (rect, _) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
ui.painter().galley(rect.min, galley.clone(), theme.text());
laid.push((rect, galley));
```
`indent_chars = if settings.indent { 2 } else { 0 }`；`para_lens: Vec<usize>` 为每段 char 数（每帧算即可，只算当前章）。

**Step 5:** `cargo run --release` 手动看：正文显示与之前一致；手动往笔记 JSON 里放一条划线后能看到底色。commit `feat(app): 正文手动绘制并显示划线`

---

### Task 7: 拖动选字

**Files:** Modify `src/app.rs`

**Step 1:** 命中测试辅助（`app.rs` 底部自由函数）：
```rust
/// 屏幕坐标 → 段内位置。指针在段与段之间时取上面那段。
fn hit(laid: &[(egui::Rect, std::sync::Arc<egui::Galley>)], lens: &[usize], indent: usize, pos: egui::Pos2) -> Option<TextPos> {
    let first = laid.first()?;
    if pos.y < first.0.top() { return Some(TextPos::default()); }
    let i = laid.iter().rposition(|(r, _)| r.top() <= pos.y)?;
    let (r, g) = &laid[i];
    let c = g.cursor_from_pos(pos - r.min).index.0;
    Some(TextPos { para: i, ch: c.saturating_sub(indent).min(lens[i]) })
}

/// 段内位置 → 屏幕坐标（该字符的矩形）。
fn caret_rect(laid: &[(egui::Rect, std::sync::Arc<egui::Galley>)], indent: usize, p: TextPos) -> Option<egui::Rect> {
    let (r, g) = laid.get(p.para)?;
    Some(g.pos_from_cursor(egui::text::CCursor::new(p.ch + indent)).translate(r.min.to_vec2()))
}
```

**Step 2:** 段落循环之后，在所有段的并集上建交互：
```rust
let text_rect = laid.iter().fold(egui::Rect::NOTHING, |a, (r, _)| a.union(*r));
let resp = ui.interact(text_rect, ui.id().with("reader-text"), egui::Sense::click_and_drag())
    .on_hover_cursor(egui::CursorIcon::Text);
```
- `resp.drag_started()`：用 `ui.input(|i| i.pointer.press_origin())` 求起点，`sel = Some((p, p))`，`selecting = true`，`menu = None`。
- `resp.dragged() && selecting`：用 `resp.interact_pointer_pos()` 更新 `sel.1`；指针在可见区（`ui.clip_rect()`）上/下沿 30px 内时 `pending_scroll = scroll_y ∓ 12`，并 `request_repaint()`。
- `resp.drag_stopped()`：`selecting = false`；起止相同则 `sel = None`，否则 `menu = Some(Menu::Selection(caret_rect(end).right_bottom()))`。
- `resp.clicked()`：命中某条划线（`para_spans` 包含该位置）→ `menu = Some(Menu::Highlight(id, pointer))`；否则清空 `sel` 和 `menu`。

因为 `self.book` 被借用，这些结果先存进局部变量，闭包结束后再写回 `self`（与现有 `nav`/`jump_y` 的写法一致）。

**Step 3: 快捷键**——`handle_keys`：有选区时 `⌘C` → `ctx.copy_text(选中文字)`；`Esc` 先清选区/菜单，再按原逻辑。

**Step 4:** 手动验证：能拖选、跨段、拖到窗口边缘自动滚动，⌘C 粘贴到别处正确；单击空白取消选区。commit `feat(app): 拖动选字与复制`

---

### Task 8: 选区工具条、划线菜单、笔记编辑框

**Files:** Modify `src/app.rs`

**Step 1:** 新方法 `fn popups(&mut self, ctx)`（在 `ui()` 中 `reading()` 之后调用）：
- `Menu::Selection(pos)`：`egui::Area::new(Id::new("sel-menu")).order(egui::Order::Foreground).fixed_pos(pos + vec2(0, 6)).constrain(true)`，里面 `Frame::popup` 横排：4 个色块按钮（`Button::new("").fill(c.solid()).min_size([22.0,22.0].into())`，悬停提示“划线（黄）”…）→ `add_highlight(color)`；“写笔记”→ 打开 `NoteEdit{id: None,..}`；“复制”。
- `Menu::Highlight(id, pos)`：4 个色块（改颜色）、“写笔记/改笔记”、“删除”。
- 点击菜单外部（`ctx.input(|i| i.pointer.any_pressed())` 且指针不在菜单矩形里）由 Task 7 的 click 逻辑处理；滚动距离变化超过 1px 时关闭菜单（`reading()` 里比较新旧 `scroll_y`）。

**Step 2:** `add_highlight(&mut self, color) -> Option<u64>`：从 `sel` 得到有序 `(start, end)`，`notes::add(&mut self.notes.highlights, Anchor{chapter, start, end, quote: String::new()}, color, |s, e| text_between(...).unwrap_or_default(), state::now())`，清空选区和菜单，`last_color = color`，`save_notes()`。

**Step 3:** 笔记编辑框（`egui::Modal`）：显示摘录（最多 120 字，弱化色），多行输入框（6 行，宽 380，自动聚焦），“保存”“取消”。保存时：`id=None` → 先 `add_highlight(last_color)` 再写 note；否则修改对应划线的 `note` 与 `updated`。

**Step 4:** 笔记标记与悬停：`reading()` 里对本章每条 `note` 非空的划线，在 `caret_rect(end)` 右上角画半径 3 的 `solid()` 圆点；`resp.hovered()` 时若指针命中有笔记的划线，`resp.on_hover_ui_at_pointer(|ui| { ui.set_max_width(320.0); ui.label(note) })`。

**Step 5:** 手动验证 4 种颜色、合并、改色、删除、新建/修改笔记、悬停显示；夜间主题下颜色可读。commit `feat(app): 划线工具条与笔记编辑`

---

### Task 9: 笔记面板与导出

**Files:** Modify `src/app.rs`

**Step 1:** 工具栏在“搜索”旁加 `toggle_value(&mut self.show_notes, format!("📝 笔记 {n}"))`（n 为本书划线数，0 时不显示数字）。打开笔记面板时关闭搜索面板，反之亦然（两者都在右侧）。

**Step 2:** `fn notes_panel(&mut self, ui)`：`egui::Panel::right("notes")`，内容：
- 标题行“笔记”+“导出…”按钮（无划线时禁用）。
- 筛选：“全部” + 4 个色块（`selectable` 风格）+ 复选框“只看写了笔记的”。
- 列表（`ScrollArea`）：按 `(chapter, start)` 排序，章节变化时插入章节标题（弱化、小号）；每条：左侧 4px 色条（`painter.rect_filled`）、摘录（最多 3 行，`Label::new(..).truncate()` 不够就截 90 字加 “…”）、笔记（正常色）、`state::ago(updated)`（弱化）。整条可点击 → `go_to(chapter, Target::Para(start.para))`。
- 找不到原文的划线放最后一组“找不到原文”，不可点击，带“删除”按钮。

**Step 3:** 导出：`rfd::FileDialog::new().set_file_name(format!("{} 笔记.md", book.title)).add_filter("Markdown", &["md"]).save_file()`，写入 `notes::export_markdown(...)`；失败写 `self.error`。

**Step 4:** 手动验证跳转、筛选、导出文件内容。commit `feat(app): 笔记面板与导出`

---

### Task 10: 移出书架时询问是否删除笔记

**Files:** Modify `src/app.rs`

**Step 1:** `ShelfAction::Remove(path)`：若记录有 `id` 且 `notes::path_for(id)` 存在 → `confirm_remove = Some(path)`，否则直接移出（原逻辑）。

**Step 2:** `overlays()` 里加 Modal：“这本书有 N 条划线/笔记。” 按钮：“只移出书架（保留笔记）”“连笔记一起删除”“取消”。删除笔记 = `std::fs::remove_file(path_for(id))`；若删的是当前书，同时清空 `self.notes`。

**Step 3:** 手动验证。commit `feat(app): 移出书架时可一并删除笔记`

---

### Task 11: 收尾

**Step 1:** 设置窗口“键盘快捷键”里加：“拖动鼠标 → 选中文字（可划线、写笔记、复制）”“Ctrl/⌘ + C → 复制选中的文字”。

**Step 2:** README 功能列表加“划线与笔记”一条；`Cargo.toml` 版本改 `0.2.0`。

**Step 3:** `cargo clippy --all-targets -- -D warnings` 零警告；`cargo test` 全绿。

**Step 4:** 打包 `./scripts/package-macos.sh`，在真书上走一遍：划线 → 改繁简 → 划线仍在 → 改回 → 仍在；导出；重启后仍在。**测完删除测试划线，恢复用户原来的设置和阅读位置**（先备份 `library.json`，结束时比对）。

**Step 5:** commit `feat: 划线与笔记（v0.2.0）`；推送、等 CI、打 `v0.2.0` 标签需征得用户同意。

//! 界面。

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Button, Color32, FontFamily, FontId, Galley, Id, Key, Layout, Modifiers, Pos2, Rect, RichText,
    Sense, Stroke, TextFormat, Vec2, ViewportCommand, text::LayoutJob,
};

use crate::apple_books;
use crate::book::{Book, Encoding, Hit, LoadOptions, MAX_HITS};
use crate::dict;
use crate::epub::{self, is_epub};
use crate::pdf::{self, OpenError};
use crate::clean::ZhConvert;
use crate::fonts::{self, FontOption, READER_FAMILY};
use crate::notes::{self, Anchor, HlColor, TextPos};
use crate::state::{self, AloudMode, Saved, Settings, Theme};
use crate::tts::engine::{Cmd, Event, Narrator};
use crate::tts::providers::Voice;
use crate::tts::{self, Source, TtsConfig, TtsError};

mod bilingual;
mod pdf_view;
use bilingual::{Bilingual, Shown};
use pdf_view::{Jump, PdfView};

const APP_TITLE: &str = "小说阅读器";

#[derive(PartialEq, Eq, Clone, Copy)]
enum View {
    Shelf,
    Read,
}

/// 跳到某章后滚动到哪里。
#[derive(Clone, Copy)]
enum Target {
    Top,
    Bottom,
    /// TXT：本章内像素；PDF：页内比例
    Offset(f32),
    Para(usize),
    /// 某段某字（TXT 跳到那段，PDF 跳到那个字）
    Pos(TextPos),
}

/// 打开结果：PDF 还带着文档本身，交给渲染线程。
type Opened = (Book, Option<(pdf::Info, pdfium_render::prelude::PdfDocument<'static>)>);

struct Loading {
    path: PathBuf,
    opts: LoadOptions,
    rx: Receiver<Result<Opened, OpenError>>,
}

/// 加密 PDF 等密码。
struct PasswordAsk {
    path: PathBuf,
    text: String,
    wrong: bool,
}

/// 选区工具条 / 点击划线后的菜单（屏幕坐标）。
#[derive(Clone, Copy)]
enum Menu {
    Selection(Pos2),
    Highlight(u64, Pos2),
}

enum MenuAct {
    Color(HlColor),
    Note,
    Copy,
    Delete,
    Read,
    Lookup,
}

/// 查词典的小窗：位置、查的词、结果（None = 没查到）。
struct DictPopup {
    pos: Pos2,
    term: String,
    entry: Option<dict::Entry>,
}

/// 正在朗读的一章。
struct Aloud {
    id: u64,
    chapter: usize,
    sentences: Vec<tts::Sentence>,
    cur: usize,
    status: AloudStatus,
    notice: Option<String>,
    /// 读什么（原文 / 只读英文 / 中英文都读）
    mode: AloudMode,
    /// 从哪里开始读（等翻译时记下来，翻好了从这里开始）
    from: Option<TextPos>,
}

#[derive(PartialEq)]
enum AloudStatus {
    /// 读译文时：先等本章的译文翻好（已翻好, 总共）
    Translating(usize, usize),
    Waiting,
    Playing,
    Paused,
    Failed(String),
}

/// 定时关闭。
#[derive(PartialEq, Clone, Copy)]
enum Sleep {
    Off,
    At(Instant),
    ChapterEnd,
}

const SPEEDS: [f32; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];
const TRIAL_TEXT: &str = "这是朗读试听。花果山福地，水帘洞洞天。";
const TRIAL_TEXT_EN: &str = "This is a voice preview. It was the best of times, it was the worst of times.";

/// 正在编辑的笔记；id 为 None 表示从当前选区新建划线。
struct NoteEdit {
    id: Option<u64>,
    quote: String,
    text: String,
    focus: bool,
}

type VoicesResult = (Source, Result<Vec<Voice>, TtsError>);

/// 正在下载本地 AI 声音的模型。
struct ModelDownload {
    rx: Receiver<ModelEvent>,
    cancel: Arc<AtomicBool>,
    done: u64,
    total: u64,
}

enum ModelEvent {
    Progress(u64, u64),
    /// `Ok(false)` 是取消了
    Done(Result<bool, String>),
}

enum ModelAct {
    Download,
    Cancel,
    Remove,
}

/// 本帧排好版的段落：屏幕位置 + 排版结果。
type Laid = Vec<(Rect, Arc<Galley>)>;

struct Import {
    /// 正在后台读取书库
    rx: Option<Receiver<Result<Vec<apple_books::Entry>, String>>>,
    entries: Vec<apple_books::Entry>,
    chosen: Vec<bool>,
    filter: String,
    /// 上次点的那本（按住 Shift 再点另一本，就选中中间一段）
    anchor: Option<usize>,
}

enum ShelfAction {
    Continue(PathBuf),
    Remove(PathBuf),
    Relocate(PathBuf),
}

pub struct ReaderApp {
    saved: Saved,
    view: View,
    book: Option<Book>,
    loading: Option<Loading>,
    error: Option<String>,

    // 当前章（PDF：当前页）
    chapter: usize,
    pdf: Option<PdfView>,
    ask_password: Option<PasswordAsk>,
    paras: Vec<Range<usize>>,
    pending_scroll: Option<f32>,
    jump_to_para: Option<usize>,
    scroll_y: f32,
    viewport_h: f32,
    content_h: f32,

    // 目录
    show_toc: bool,
    toc_filter: String,
    toc_scroll_pending: bool,

    // 搜索
    show_search: bool,
    search_input: String,
    search_query: String,
    hits: Vec<Hit>,
    focus_search: bool,

    // 设置 / 字体
    show_settings: bool,
    font_options: Vec<FontOption>,
    custom_font: Option<FontOption>,
    fonts_rx: Option<Receiver<Vec<FontOption>>>,
    applied_font: Option<Option<String>>,
    applied_theme: Option<Theme>,

    fullscreen: bool,
    window_title: String,

    /// 当前这本书是用哪些处理选项打开的；设置变了就重新处理
    loaded_opts: Option<LoadOptions>,
    rules_edit: String,

    /// 最近一次写到磁盘的内容，用来判断是否需要再写
    written: Saved,
    written_at: std::time::Instant,

    // 划线笔记
    notes: notes::NoteFile,
    /// 当前笔记属于哪个书编号
    notes_book: Option<String>,
    /// (按下处, 当前处)，未排序
    sel: Option<(TextPos, TextPos)>,
    /// 选区在哪一章（PDF 连续滚动时不一定是当前页）
    sel_chapter: usize,
    selecting: bool,
    menu: Option<Menu>,
    note_edit: Option<NoteEdit>,
    last_color: HlColor,
    show_notes: bool,
    notes_filter: Option<HlColor>,
    notes_only_text: bool,
    confirm_remove: Option<PathBuf>,
    /// 从“图书”App 导入的对话框
    import: Option<Import>,
    shelf_filter: String,
    /// 双语对照
    bi: Bilingual,
    dict: Option<DictPopup>,

    // 朗读
    tts_cfg: TtsConfig,
    /// 已写盘 / 已发给引擎的设置，以及最后一次改动的时间（改完停一会儿再生效）
    tts_written: TtsConfig,
    tts_sent: TtsConfig,
    tts_seen: TtsConfig,
    tts_changed: Instant,
    narrator: Option<Narrator>,
    aloud: Option<Aloud>,
    next_aloud_id: u64,
    aloud_follow: bool,
    sleep: Sleep,
    /// 屏幕上第一段（朗读从这里开始）
    first_visible: usize,
    voice_list: Option<(Source, Vec<Voice>)>,
    voices_rx: Option<Receiver<VoicesResult>>,
    voices_msg: Option<String>,
    model_dl: Option<ModelDownload>,
    model_msg: Option<String>,
    trial_id: Option<u64>,
    trial_msg: Option<String>,
    show_tts_settings: bool,
}

impl ReaderApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        let saved = state::load();

        // 先注册正文字体族（未选字体前与界面字体相同），否则用到它时会报错
        fonts::apply(&cc.egui_ctx, None);

        // 在后台查找系统中文字体
        let (tx, rx) = mpsc::channel();
        let ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(fonts::discover());
            ctx.request_repaint();
        });

        let custom_font = saved
            .settings
            .font
            .as_deref()
            .and_then(|k| k.strip_prefix("file:"))
            .and_then(|p| fonts::load_file(Path::new(p)).ok());

        let tts_cfg = tts::load();
        let mut app = Self {
            saved,
            view: View::Shelf,
            book: None,
            loading: None,
            error: None,
            chapter: 0,
            pdf: None,
            ask_password: None,
            paras: Vec::new(),
            pending_scroll: None,
            jump_to_para: None,
            scroll_y: 0.0,
            viewport_h: 600.0,
            content_h: 0.0,
            show_toc: false,
            toc_filter: String::new(),
            toc_scroll_pending: false,
            show_search: false,
            search_input: String::new(),
            search_query: String::new(),
            hits: Vec::new(),
            focus_search: false,
            show_settings: false,
            font_options: Vec::new(),
            custom_font,
            fonts_rx: Some(rx),
            applied_font: None,
            applied_theme: None,
            fullscreen: false,
            window_title: String::new(),
            loaded_opts: None,
            rules_edit: String::new(),
            written: Saved::default(),
            written_at: std::time::Instant::now(),
            notes: notes::NoteFile::default(),
            notes_book: None,
            sel: None,
            sel_chapter: 0,
            selecting: false,
            menu: None,
            note_edit: None,
            last_color: HlColor::Yellow,
            show_notes: false,
            notes_filter: None,
            notes_only_text: false,
            confirm_remove: None,
            import: None,
            shelf_filter: String::new(),
            bi: Bilingual::new(),
            dict: None,
            tts_cfg: tts_cfg.clone(),
            tts_written: tts_cfg.clone(),
            tts_sent: tts_cfg.clone(),
            tts_seen: tts_cfg,
            tts_changed: Instant::now(),
            narrator: None,
            aloud: None,
            next_aloud_id: 1,
            aloud_follow: false,
            sleep: Sleep::Off,
            first_visible: 0,
            voice_list: None,
            voices_rx: None,
            voices_msg: None,
            model_dl: None,
            model_msg: None,
            trial_id: None,
            trial_msg: None,
            show_tts_settings: false,
        };
        app.written = app.saved.clone();
        app.rules_edit = app.saved.settings.custom_rules.join("\n");

        // 命令行 / “打开方式” 传进来的文件优先，否则自动打开上次读的书
        let start = initial.or_else(|| {
            app.saved
                .books
                .first()
                .map(|b| b.path.clone())
                .filter(|p| p.exists())
        });
        if let Some(path) = start {
            app.open(&cc.egui_ctx, path, None);
        }
        app
    }

    // -----------------------------------------------------------------------
    // 打开 / 切换

    fn load_options(&self, path: &Path, encoding: Option<Encoding>) -> LoadOptions {
        let s = &self.saved.settings;
        LoadOptions {
            encoding: encoding
                .or_else(|| self.saved.record(path).map(|r| r.encoding))
                .unwrap_or_default(),
            purify: s.purify,
            custom_rules: s.custom_rules.clone(),
            reflow: s.reflow,
            convert: s.convert,
        }
    }

    fn open(&mut self, ctx: &egui::Context, path: PathBuf, encoding: Option<Encoding>) {
        self.open_with(ctx, path, encoding, None);
    }

    fn open_with(&mut self, ctx: &egui::Context, path: PathBuf, encoding: Option<Encoding>, password: Option<String>) {
        let opts = self.load_options(&path, encoding);
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let (p, o) = (path.clone(), opts.clone());
        std::thread::spawn(move || {
            let r = if is_pdf(&p) {
                pdf::open(&p, password.as_deref()).map(|o| (o.book, Some((o.info, o.doc))))
            } else if is_epub(&p) {
                epub::open(&p, &o).map(|b| (b, None)).map_err(OpenError::Other)
            } else {
                Book::open(&p, &o).map(|b| (b, None)).map_err(OpenError::Other)
            };
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.loading = Some(Loading { path, opts, rx });
    }

    fn pick_and_open(&mut self, ctx: &egui::Context) {
        if let Some(path) = pick_txt() {
            self.open(ctx, path, None);
        }
    }

    fn install_book(&mut self, ctx: &egui::Context, (book, pdf): Opened, opts: LoadOptions) {
        let rec = self.saved.touch(&book.path, &book.title);
        rec.encoding = opts.encoding;
        self.loaded_opts = Some(opts);
        let last = book.chapters.len().saturating_sub(1);
        let (chapter, scroll) = if rec.chapter <= last {
            (rec.chapter, rec.scroll)
        } else {
            (0, 0.0)
        };
        // PDF 进度存的是页内比例；旧记录或 TXT 改成 PDF 时可能超出范围
        let scroll = if book.pdf { scroll.clamp(0.0, 1.0) } else { scroll };
        self.pdf = pdf.map(|(info, doc)| PdfView::new(ctx, info, doc));
        self.paras.clear();
        self.book = Some(book);
        self.view = View::Read;
        self.hits.clear();
        self.search_query.clear();
        self.toc_filter.clear();
        self.sel = None;
        self.menu = None;
        self.stop_aloud();
        self.go_to(chapter, Target::Offset(scroll));
        self.load_notes();
    }

    // -----------------------------------------------------------------------
    // 划线笔记

    /// 读入本书笔记，并在当前处理结果里重新定位每条划线。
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
                Some(a) => {
                    changed |= a != h.anchor;
                    h.anchor = a;
                    h.lost = false;
                }
                None => h.lost = true,
            }
        }
        if changed {
            self.save_notes();
        }
    }

    fn save_notes(&mut self) {
        if let Some(id) = &self.notes_book
            && let Err(e) = notes::store(id, &self.notes)
        {
            self.error = Some(format!("保存笔记失败：{e}"));
        }
    }

    /// 排好序的选区（空选区返回 None）。
    fn sel_range(&self) -> Option<(TextPos, TextPos)> {
        let (a, b) = self.sel?;
        (a != b).then(|| (a.min(b), a.max(b)))
    }

    fn selected_text(&self) -> Option<String> {
        let (a, b) = self.sel_range()?;
        let book = self.book.as_ref()?;
        notes::text_between(book, &book.paragraphs(self.sel_chapter), a, b)
    }

    /// 复制用：PDF 去掉排版空格。
    fn copy_text(&self) -> Option<String> {
        let t = self.selected_text()?;
        Some(if self.is_pdf() { pdf::tidy(&t) } else { t })
    }

    fn is_pdf(&self) -> bool {
        self.book.as_ref().is_some_and(|b| b.pdf)
    }

    /// 把当前选区划线；返回新划线 id。
    fn add_highlight(&mut self, color: HlColor) -> Option<u64> {
        let (start, end) = self.sel_range()?;
        let book = self.book.as_ref()?;
        let paras = book.paragraphs(self.sel_chapter);
        let anchor = Anchor { chapter: self.sel_chapter, start, end, quote: String::new() };
        let id = notes::add(
            &mut self.notes.highlights,
            anchor,
            color,
            |s, e| notes::text_between(book, &paras, s, e).unwrap_or_default(),
            state::now(),
        );
        self.last_color = color;
        self.sel = None;
        self.menu = None;
        self.save_notes();
        Some(id)
    }

    fn highlight_mut(&mut self, id: u64) -> Option<&mut notes::Highlight> {
        self.notes.highlights.iter_mut().find(|h| h.id == id)
    }

    // -----------------------------------------------------------------------
    // 朗读

    fn narrator(&mut self, ctx: &egui::Context) -> &Narrator {
        self.narrator.get_or_insert_with(|| {
            let ctx = ctx.clone();
            Narrator::spawn(move || ctx.request_repaint())
        })
    }

    /// 从某章某处开始读；`from` 为 None 时从章节标题读起。
    fn start_aloud(&mut self, ctx: &egui::Context, chapter: usize, from: Option<TextPos>) {
        let Some(book) = &self.book else { return };
        let mode = if book.pdf { AloudMode::Original } else { self.saved.settings.aloud_mode };
        let english = mode.needs_translation();
        // PDF 不读“第 N 页”；没有文字的页（插图、扫描页）跳过。只读英文时没有英文的章也跳过
        let (mut chapter, mut from) = (chapter, from);
        let sentences = loop {
            let Some(ch) = book.chapters.get(chapter) else { break Vec::new() };
            let s = if english {
                match self.aloud_sentences(mode, chapter, from.map_or(0, |p| p.para)) {
                    Ok(s) => s,
                    Err((done, total)) => {
                        // 段落还没有译文：先翻译，翻好了再从头调用这里（见 poll_aloud）
                        if let Some(n) = &self.narrator {
                            n.send(Cmd::Stop);
                        }
                        let id = self.next_aloud_id;
                        self.next_aloud_id += 1;
                        let status = AloudStatus::Translating(done, total);
                        self.aloud = Some(Aloud { id, chapter, sentences: Vec::new(), cur: 0, status, notice: None, mode, from });
                        self.aloud_follow = true;
                        // 读的是译文，打开双语对照才看得到读到哪了
                        self.saved.settings.bilingual = true;
                        return;
                    }
                }
            } else {
                let paras = book.paragraphs(chapter);
                let texts: Vec<&str> = paras.iter().map(|r| &book.text[r.clone()]).collect();
                tts::split(if book.pdf { "" } else { &ch.title }, &texts)
            };
            if !s.is_empty() || !(book.pdf || english) {
                break s;
            }
            chapter += 1;
            from = None;
        };
        if sentences.is_empty() {
            if self.pdf.as_ref().is_some_and(|v| !v.info.has_text) {
                self.error = Some("这个 PDF 是扫描的图片，里面没有文字，所以不能朗读。".into());
            } else if mode == AloudMode::English {
                self.error = Some("从这里往后没有可以读的英文（翻译失败的段落会跳过）。".into());
            }
            self.aloud = None;
            return;
        }
        let pdf = book.pdf;
        // 读的是译文，打开双语对照才看得到读到哪了
        if sentences.iter().any(|s| s.trans) {
            self.saved.settings.bilingual = true;
        }
        let start = from.map_or(0, |p| bilingual::start_index(&sentences, p.para, p.ch));
        let id = self.next_aloud_id;
        self.next_aloud_id += 1;
        self.trial_id = None;
        let cfg = self.tts_cfg.clone();
        self.tts_sent = cfg.clone();
        let texts = sentences.iter().map(|s| if pdf { pdf::tidy(&s.text) } else { s.text.clone() }).collect();
        self.narrator(ctx).send(Cmd::Load { id, texts, start, cfg });
        self.aloud = Some(Aloud { id, chapter, sentences, cur: start, status: AloudStatus::Waiting, notice: None, mode, from: None });
        self.aloud_follow = true;
    }

    fn stop_aloud(&mut self) {
        if let Some(n) = &self.narrator
            && (self.aloud.is_some() || self.trial_id.is_some())
        {
            n.send(Cmd::Stop);
        }
        self.aloud = None;
        self.trial_id = None;
        self.sleep = Sleep::Off;
    }

    /// 播放 / 暂停；还没开始读时从屏幕顶上那段开始。
    fn toggle_aloud(&mut self, ctx: &egui::Context) {
        let Some(a) = &mut self.aloud else {
            if let (Some(view), Some(book)) = (&self.pdf, &self.book) {
                let (page, from) = view.reading_start(book);
                self.start_aloud(ctx, page, from);
                return;
            }
            let from = (self.scroll_y > 5.0).then_some(TextPos { para: self.first_visible, ch: 0 });
            self.start_aloud(ctx, self.chapter, from);
            return;
        };
        // 还在等翻译：暂停就是不读了；翻译出错了：重试
        if a.sentences.is_empty() {
            match a.status {
                AloudStatus::Failed(_) => {
                    let (chapter, from) = (a.chapter, a.from);
                    self.bi.reset();
                    self.start_aloud(ctx, chapter, from);
                }
                _ => self.stop_aloud(),
            }
            return;
        }
        let cmd = match a.status {
            AloudStatus::Translating(..) => return,
            AloudStatus::Playing | AloudStatus::Waiting => {
                a.status = AloudStatus::Paused;
                Cmd::Pause
            }
            AloudStatus::Paused | AloudStatus::Failed(_) => {
                a.status = AloudStatus::Waiting;
                a.notice = None;
                self.aloud_follow = true;
                Cmd::Resume
            }
        };
        self.narrator(ctx).send(cmd);
    }

    fn seek_aloud(&mut self, ctx: &egui::Context, delta: isize) {
        let Some(a) = &mut self.aloud else { return };
        let Some(i) = a.cur.checked_add_signed(delta).filter(|i| *i < a.sentences.len()) else { return };
        a.cur = i;
        if a.status != AloudStatus::Paused {
            a.status = AloudStatus::Waiting;
        }
        self.aloud_follow = true;
        self.narrator(ctx).send(Cmd::Seek(i));
    }

    /// 处理朗读事件、定时关闭、设置变化。
    fn poll_aloud(&mut self, ctx: &egui::Context) {
        let events: Vec<Event> = self.narrator.as_ref().map(|n| n.rx.try_iter().collect()).unwrap_or_default();
        let mut finished = false;
        for e in events {
            let id = match &e {
                Event::Playing { id, .. }
                | Event::Waiting { id, .. }
                | Event::Finished { id }
                | Event::Notice { id, .. }
                | Event::Failed { id, .. } => *id,
            };
            if Some(id) == self.trial_id {
                self.trial_msg = match e {
                    Event::Failed { msg, .. } => Some(format!("试听失败：{msg}")),
                    Event::Notice { msg, .. } => Some(msg),
                    Event::Waiting { .. } => Some("正在合成…".into()),
                    Event::Playing { .. } => Some("正在试听…".into()),
                    Event::Finished { .. } => None,
                };
                continue;
            }
            let Some(a) = self.aloud.as_mut().filter(|a| a.id == id) else { continue };
            match e {
                Event::Playing { idx, .. } => {
                    a.cur = idx;
                    if a.status != AloudStatus::Paused {
                        a.status = AloudStatus::Playing;
                    }
                    self.aloud_follow = true;
                }
                Event::Waiting { idx, .. } => {
                    a.cur = idx;
                    if a.status != AloudStatus::Paused {
                        a.status = AloudStatus::Waiting;
                    }
                }
                Event::Notice { msg, .. } => a.notice = Some(msg),
                Event::Failed { idx, msg, .. } => {
                    a.cur = idx;
                    a.status = AloudStatus::Failed(msg);
                }
                Event::Finished { .. } => finished = true,
            }
        }
        if finished && let Some(a) = self.aloud.take() {
            let total = self.book.as_ref().map_or(0, |b| b.chapters.len());
            if self.sleep == Sleep::ChapterEnd || a.chapter + 1 >= total {
                self.sleep = Sleep::Off;
            } else {
                // 读完这章：接着读下一章；正在看这一章的话页面也跟过去（PDF 连续滚动，由朗读跟随处理）
                if self.chapter == a.chapter && !self.is_pdf() {
                    self.go_to(a.chapter + 1, Target::Top);
                }
                self.start_aloud(ctx, a.chapter + 1, None);
            }
        }

        // 读译文：等的译文翻好了就开始读；翻译出错就停下来提示
        if let Some(a) = &self.aloud
            && let AloudStatus::Translating(..) = a.status
        {
            let (chapter, from, mode) = (a.chapter, a.from, a.mode);
            match self.aloud_sentences(mode, chapter, from.map_or(0, |p| p.para)) {
                Ok(_) => self.start_aloud(ctx, chapter, from),
                Err(progress) => {
                    let err = self.bi.error.as_ref().map(|e| match e {
                        crate::translate::TrError::NotInstalled(_) => "要先下载翻译语言包（点上面的“下载语言包”）".to_string(),
                        e => format!("翻译出错：{}", e.message()),
                    });
                    if let Some(a) = &mut self.aloud {
                        a.status = match err {
                            Some(m) => AloudStatus::Failed(m),
                            None => AloudStatus::Translating(progress.0, progress.1),
                        };
                    }
                }
            }
        }
        // 换了“朗读内容”：从正在读的地方按新方式重新开始
        let mode = if self.is_pdf() { AloudMode::Original } else { self.saved.settings.aloud_mode };
        if let Some(a) = &self.aloud
            && a.mode != mode
        {
            let from = match a.sentences.get(a.cur) {
                Some(s) if s.para != tts::TITLE => Some(TextPos { para: s.para, ch: if s.trans { 0 } else { s.start } }),
                Some(_) => None,
                None => a.from,
            };
            let (chapter, paused) = (a.chapter, a.status == AloudStatus::Paused);
            self.start_aloud(ctx, chapter, from);
            if paused && self.aloud.as_ref().is_some_and(|a| !a.sentences.is_empty()) {
                self.toggle_aloud(ctx);
            }
        }

        if let Sleep::At(t) = self.sleep {
            let now = Instant::now();
            if now >= t {
                self.sleep = Sleep::Off;
                if let Some(a) = &mut self.aloud
                    && a.status != AloudStatus::Paused
                {
                    a.status = AloudStatus::Paused;
                    a.notice = Some("定时到了，已暂停".into());
                    self.narrator(ctx).send(Cmd::Pause);
                }
            } else {
                ctx.request_repaint_after((t - now).min(Duration::from_secs(30)));
            }
        }

        // 设置改完停 0.6 秒再生效（打字时别每个字都重新合成）
        if self.tts_cfg != self.tts_seen {
            self.tts_seen = self.tts_cfg.clone();
            self.tts_changed = Instant::now();
        }
        if self.tts_cfg != self.tts_sent || self.tts_cfg != self.tts_written {
            let wait = Duration::from_millis(600);
            if self.tts_changed.elapsed() >= wait {
                self.flush_tts_cfg();
            } else {
                ctx.request_repaint_after(wait);
            }
        }

        if let Some(rx) = &self.voices_rx {
            match rx.try_recv() {
                Ok((src, r)) => {
                    self.voices_rx = None;
                    match r {
                        Ok(list) if list.is_empty() => self.voices_msg = Some("没有找到中文或英文音色".into()),
                        Ok(list) => {
                            self.voices_msg = None;
                            self.voice_list = Some((src, list));
                        }
                        Err(e) => self.voices_msg = Some(format!("获取失败：{e}")),
                    }
                }
                Err(TryRecvError::Disconnected) => self.voices_rx = None,
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(dl) = &mut self.model_dl {
            let mut finished = None;
            loop {
                match dl.rx.try_recv() {
                    Ok(ModelEvent::Progress(done, total)) => (dl.done, dl.total) = (done, total),
                    Ok(ModelEvent::Done(r)) => finished = Some(r),
                    Err(TryRecvError::Disconnected) if finished.is_none() => finished = Some(Err("下载意外中断了".into())),
                    Err(_) => break,
                }
            }
            if let Some(r) = finished {
                self.model_dl = None;
                self.model_msg = match r {
                    Ok(true) => Some("下载好了。正在朗读的话，停一下再点朗读就会用它".into()),
                    Ok(false) => None,
                    Err(e) => Some(format!("下载失败：{e}")),
                };
            }
        }
    }

    fn model_action(&mut self, ctx: &egui::Context, act: ModelAct) {
        match act {
            ModelAct::Download if self.model_dl.is_none() => {
                let (tx, rx) = mpsc::channel();
                let cancel = Arc::new(AtomicBool::new(false));
                let (stop, ctx) = (cancel.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let r = tts::local::download(&stop, &mut |done, total| {
                        let _ = tx.send(ModelEvent::Progress(done, total));
                        ctx.request_repaint();
                    });
                    let _ = tx.send(ModelEvent::Done(r));
                    ctx.request_repaint();
                });
                self.model_dl = Some(ModelDownload { rx, cancel, done: 0, total: tts::local::MODEL_BYTES });
                self.model_msg = None;
            }
            ModelAct::Download => {}
            ModelAct::Cancel => {
                if let Some(dl) = &self.model_dl {
                    dl.cancel.store(true, Ordering::SeqCst);
                }
            }
            ModelAct::Remove => {
                self.model_msg = tts::local::remove().err().map(|e| format!("删除失败：{e}"));
            }
        }
    }

    fn flush_tts_cfg(&mut self) {
        if self.tts_cfg != self.tts_sent {
            self.tts_sent = self.tts_cfg.clone();
            if let Some(n) = &self.narrator {
                n.send(Cmd::Config(self.tts_cfg.clone()));
            }
            // 换了声音，之前的出错提示就过时了
            if let Some(a) = &mut self.aloud {
                a.notice = None;
                // 引擎收到新设置会自己接着读
                if let AloudStatus::Failed(_) = a.status {
                    a.status = AloudStatus::Waiting;
                }
            }
        }
        if self.tts_cfg != self.tts_written {
            self.tts_written = self.tts_cfg.clone();
            if let Err(e) = tts::store(&self.tts_cfg) {
                eprintln!("保存朗读设置失败：{e}");
            }
        }
    }

    fn fetch_voices(&mut self, ctx: &egui::Context, src: Source) {
        let (tx, rx) = mpsc::channel();
        let cfg = self.tts_cfg.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((src, tts::providers::voices(&cfg, src)));
            ctx.request_repaint();
        });
        self.voices_rx = Some(rx);
        self.voices_msg = None;
    }

    fn trial(&mut self, ctx: &egui::Context, text: &str) {
        self.stop_aloud();
        let id = self.next_aloud_id;
        self.next_aloud_id += 1;
        let cfg = self.tts_cfg.clone();
        self.tts_sent = cfg.clone();
        self.narrator(ctx).send(Cmd::Load { id, texts: vec![text.into()], start: 0, cfg });
        self.trial_id = Some(id);
        self.trial_msg = Some("正在合成…".into());
    }

    fn go_to(&mut self, chapter: usize, target: Target) {
        let Some(book) = &self.book else { return };
        let chapter = chapter.min(book.chapters.len().saturating_sub(1));
        if chapter != self.chapter || self.paras.is_empty() {
            self.paras = book.paragraphs(chapter);
            if !book.pdf {
                self.content_h = 0.0;
            }
            self.sel = None;
            self.menu = None;
        }
        self.chapter = chapter;
        if let Some(view) = &mut self.pdf {
            view.jump = Some((
                chapter,
                match target {
                    Target::Top | Target::Para(_) => Jump::Frac(0.0),
                    Target::Bottom => Jump::Bottom,
                    Target::Offset(f) => Jump::Frac(f),
                    Target::Pos(p) => Jump::Char(p.ch),
                },
            ));
            self.toc_scroll_pending = true;
            return;
        }
        self.jump_to_para = None;
        self.pending_scroll = match target {
            Target::Top => Some(0.0),
            Target::Bottom => Some(f32::MAX / 4.0), // ScrollArea 会自动截到最底
            Target::Offset(y) => Some(y),
            Target::Para(i) | Target::Pos(TextPos { para: i, .. }) => {
                self.jump_to_para = Some(i);
                None
            }
        };
        self.scroll_y = self.pending_scroll.unwrap_or(self.scroll_y);
        self.toc_scroll_pending = true;
    }

    fn next_chapter(&mut self) {
        if let Some(book) = &self.book
            && self.chapter + 1 < book.chapters.len()
        {
            self.go_to(self.chapter + 1, Target::Top);
        }
    }

    fn prev_chapter(&mut self, target: Target) {
        if self.chapter > 0 {
            self.go_to(self.chapter - 1, target);
        }
    }

    /// 翻一屏；到本章末尾/开头时自动进入下一章/上一章。
    fn page(&mut self, dir: f32) {
        let max = (self.content_h - self.viewport_h).max(0.0);
        if self.is_pdf() {
            let step = (self.viewport_h - 48.0).max(40.0);
            self.pending_scroll = Some((self.scroll_y + dir * step).clamp(0.0, max));
            return;
        }
        let step = (self.viewport_h - self.line_height() * 1.5).max(self.line_height());
        if dir > 0.0 && self.scroll_y >= max - 2.0 {
            self.next_chapter();
        } else if dir < 0.0 && self.scroll_y <= 1.0 {
            self.prev_chapter(Target::Bottom);
        } else {
            self.pending_scroll = Some((self.scroll_y + dir * step).clamp(0.0, max));
        }
    }

    fn scroll_lines(&mut self, lines: f32) {
        let max = (self.content_h - self.viewport_h).max(0.0);
        self.pending_scroll = Some((self.scroll_y + lines * self.line_height()).clamp(0.0, max));
    }

    fn line_height(&self) -> f32 {
        self.saved.settings.font_size * self.saved.settings.line_spacing
    }

    fn run_search(&mut self) {
        let q = self.search_input.trim().to_string();
        self.hits = match &self.book {
            Some(book) => book.search(&q),
            None => Vec::new(),
        };
        self.search_query = q;
    }

    fn jump_to_hit(&mut self, pos: usize, chapter: usize) {
        if let Some(book) = &self.book
            && book.pdf
        {
            let start = book.chapters[chapter].body.start;
            let ch = book.text[start..pos.max(start)].chars().count();
            self.go_to(chapter, Target::Pos(TextPos { para: 0, ch }));
            return;
        }
        self.go_to(chapter, Target::Top);
        if let Some(i) = self.paras.iter().position(|r| r.contains(&pos)) {
            self.go_to(chapter, Target::Para(i));
        }
    }

    /// 把当前进度写进书架记录。
    fn sync_progress(&mut self) {
        let Some(book) = &self.book else { return };
        // PDF：记屏幕顶部在哪页、页内比例（和缩放无关）
        let (chapter, scroll, within) = match &self.pdf {
            Some(v) if v.last_scale_known() => (v.top.0, v.top.1, v.top.1),
            Some(_) => return, // 还没排过版，别把进度覆盖成第 1 页
            None => {
                let within = if self.content_h > 0.0 {
                    (self.scroll_y + self.viewport_h * 0.5) / self.content_h
                } else {
                    0.0
                };
                (self.chapter, self.scroll_y, within)
            }
        };
        let progress = book.progress(chapter, within);
        let title = book.chapters.get(self.chapter).map(|c| c.title.clone());
        if let Some(rec) = self.saved.record_mut(&book.path) {
            rec.chapter = chapter;
            rec.scroll = scroll;
            rec.progress = progress;
            if let Some(t) = title {
                rec.chapter_title = t;
            }
        }
    }

    /// 写存档：书/章节/设置/书架变化立即写；只是滚动位置变化则最多每 2 秒写一次。
    fn persist(&mut self, force: bool) {
        if self.saved == self.written {
            return;
        }
        let only_scroll = {
            let strip = |s: &Saved| {
                let mut s = s.clone();
                for b in &mut s.books {
                    b.scroll = 0.0;
                    b.progress = 0.0;
                }
                s
            };
            strip(&self.saved) == strip(&self.written)
        };
        if !force && only_scroll && self.written_at.elapsed() < std::time::Duration::from_secs(2) {
            return;
        }
        if let Err(e) = state::store(&self.saved) {
            eprintln!("保存阅读进度失败：{e}");
        }
        self.written = self.saved.clone();
        self.written_at = std::time::Instant::now();
    }

    // -----------------------------------------------------------------------
    // 每帧的后台事务

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.fonts_rx {
            match rx.try_recv() {
                Ok(list) => {
                    self.font_options = list;
                    self.fonts_rx = None;
                }
                Err(TryRecvError::Disconnected) => self.fonts_rx = None,
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(loading) = &self.loading {
            match loading.rx.try_recv() {
                Ok(Ok(opened)) => {
                    let opts = loading.opts.clone();
                    self.loading = None;
                    self.install_book(ctx, opened, opts);
                }
                Ok(Err(OpenError::Password { wrong })) => {
                    let path = loading.path.clone();
                    self.loading = None;
                    self.ask_password = Some(PasswordAsk { path, text: String::new(), wrong });
                }
                Ok(Err(OpenError::Other(e))) => {
                    self.error = Some(format!("打不开 “{}”\n\n{e}", file_name(&loading.path)));
                    // 重新处理当前这本书失败时，别反复重试
                    if self.book.as_ref().is_some_and(|b| b.path == loading.path) {
                        self.loaded_opts = Some(loading.opts.clone());
                    }
                    self.loading = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("打开文件时出错了。".into());
                    self.loading = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        // 净化 / 断行 / 繁简设置变了：用新选项重新处理当前这本书（位置会保留）
        if self.loading.is_none()
            && let Some(path) = self.book.as_ref().filter(|b| !b.pdf).map(|b| b.path.clone())
            && self.loaded_opts.as_ref() != Some(&self.load_options(&path, None))
        {
            self.sync_progress();
            self.open(ctx, path, None);
        }

        // 字体：系统字体找完之后（或选的是字体文件）再安装
        let want = self.saved.settings.font.clone();
        if self.applied_font.as_ref() != Some(&want) {
            let ready = self.fonts_rx.is_none() || want.as_deref().is_some_and(|k| k.starts_with("file:"));
            if ready {
                let opt = want.as_deref().and_then(|k| {
                    if k.starts_with("file:") {
                        self.custom_font.as_ref().filter(|f| f.key == k)
                    } else {
                        self.font_options.iter().find(|f| f.key == k)
                    }
                });
                fonts::apply(ctx, opt);
                self.applied_font = Some(want);
            }
        }

        let theme = self.saved.settings.theme;
        if self.applied_theme != Some(theme) {
            ctx.set_visuals(if theme.dark() {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            });
            self.applied_theme = Some(theme);
        }

        let title = match (&self.book, self.view) {
            (Some(b), View::Read) => format!("{} - {APP_TITLE}", b.title),
            _ => APP_TITLE.to_string(),
        };
        if title != self.window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }

        // 拖进窗口的文件
        let dropped = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| !p.as_os_str().is_empty()));
        if let Some(path) = dropped {
            self.open(ctx, path, None);
        }
        self.poll_aloud(ctx);
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        let cmd = Modifiers::COMMAND;
        let none = Modifiers::NONE;
        let (find, open, bigger, smaller, esc, full) = ctx.input_mut(|i| {
            (
                i.consume_key(cmd, Key::F),
                i.consume_key(cmd, Key::O),
                i.consume_key(cmd, Key::Equals) || i.consume_key(cmd, Key::Plus),
                i.consume_key(cmd, Key::Minus),
                i.consume_key(none, Key::Escape),
                i.consume_key(none, Key::F11) || i.consume_key(cmd | Modifiers::CTRL, Key::F),
            )
        });
        if find {
            self.show_search = true;
            self.show_notes = false;
            self.focus_search = true;
        }
        if open {
            self.pick_and_open(ctx);
        }
        let pdf_open = self.is_pdf() && self.view == View::Read;
        if bigger {
            if pdf_open {
                self.saved.settings.pdf_zoom = pdf_view::zoom_step(self.saved.settings.pdf_zoom, 1);
            } else {
                self.saved.settings.font_size = (self.saved.settings.font_size + 1.0).min(48.0);
            }
        }
        if smaller {
            if pdf_open {
                self.saved.settings.pdf_zoom = pdf_view::zoom_step(self.saved.settings.pdf_zoom, -1);
            } else {
                self.saved.settings.font_size = (self.saved.settings.font_size - 1.0).max(12.0);
            }
        }
        if full {
            self.set_fullscreen(ctx, !self.fullscreen);
        }
        if esc {
            if self.dict.is_some() {
                self.dict = None;
            } else if self.menu.is_some() || self.sel.is_some() {
                self.menu = None;
                self.sel = None;
            } else if self.fullscreen {
                self.set_fullscreen(ctx, false);
            } else if self.show_tts_settings {
                self.show_tts_settings = false;
            } else if self.show_settings {
                self.show_settings = false;
            } else if self.show_search {
                self.show_search = false;
            } else if self.show_notes {
                self.show_notes = false;
            } else {
                self.show_toc = false;
            }
        }
        if typing || self.view != View::Read || self.book.is_none() {
            return;
        }
        // Ctrl/⌘+C 在 egui 里是 Copy 事件，不是按键
        if self.sel.is_some()
            && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
            && let Some(t) = self.copy_text()
        {
            ctx.copy_text(t);
        }
        let (right, left, pgdn, pgup, down, up, home, end, space) = ctx.input_mut(|i| {
            (
                i.consume_key(none, Key::ArrowRight),
                i.consume_key(none, Key::ArrowLeft),
                i.consume_key(none, Key::PageDown),
                i.consume_key(none, Key::PageUp) || i.consume_key(Modifiers::SHIFT, Key::Space),
                i.consume_key(none, Key::ArrowDown),
                i.consume_key(none, Key::ArrowUp),
                i.consume_key(none, Key::Home),
                i.consume_key(none, Key::End),
                i.consume_key(none, Key::Space),
            )
        });
        // 朗读时空格是播放 / 暂停，否则是翻页
        if space {
            if self.aloud.is_some() {
                self.toggle_aloud(ctx);
            } else {
                self.page(1.0);
            }
        }
        if right {
            self.next_chapter();
        }
        if left {
            self.prev_chapter(Target::Top);
        }
        if pgdn {
            self.page(1.0);
        }
        if pgup {
            self.page(-1.0);
        }
        if down {
            self.scroll_lines(3.0);
        }
        if up {
            self.scroll_lines(-3.0);
        }
        if home {
            self.pending_scroll = Some(0.0);
        }
        if end {
            self.pending_scroll = Some(f32::MAX / 4.0);
        }
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(on));
    }

    // -----------------------------------------------------------------------
    // 界面

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let reading = self.view == View::Read && self.book.is_some();
                if ui
                    .selectable_label(self.view == View::Shelf, "📚 书架")
                    .on_hover_text("查看最近读过的书")
                    .clicked()
                {
                    self.sync_progress();
                    self.view = View::Shelf;
                }
                if ui.button("📂 打开…").on_hover_text("打开 TXT 小说、EPUB 或 PDF（Ctrl/⌘+O）").clicked() {
                    self.pick_and_open(&ctx);
                }
                if self.book.is_some() && self.view == View::Shelf && ui.button("📖 回到阅读").clicked() {
                    self.view = View::Read;
                }
                if reading {
                    ui.separator();
                    if ui.toggle_value(&mut self.show_toc, "☰ 目录").clicked() && self.show_toc {
                        self.toc_scroll_pending = true;
                    }
                    if ui
                        .toggle_value(&mut self.show_search, "🔍 搜索")
                        .on_hover_text("在全书中查找文字（Ctrl/⌘+F）")
                        .clicked()
                        && self.show_search
                    {
                        self.focus_search = true;
                        self.show_notes = false;
                    }
                    let n = self.notes.highlights.len();
                    let label = if n > 0 { format!("📝 笔记 {n}") } else { "📝 笔记".into() };
                    if ui
                        .toggle_value(&mut self.show_notes, label)
                        .on_hover_text("本书的划线和笔记")
                        .clicked()
                        && self.show_notes
                    {
                        self.show_search = false;
                    }
                    let on = self.aloud.is_some();
                    let tip = if on { "停止朗读" } else { "从屏幕顶上这段开始朗读（选中文字后也可以从那里读）" };
                    if ui.selectable_label(on, "🔊 朗读").on_hover_text(tip).clicked() {
                        if on {
                            self.stop_aloud();
                        } else {
                            self.toggle_aloud(&ctx);
                        }
                    }
                    let bi = self.saved.settings.bilingual;
                    let pdf = self.is_pdf();
                    let resp = ui
                        .add_enabled_ui(!pdf, |ui| ui.selectable_label(bi && !pdf, "🌐 双语"))
                        .inner
                        .on_hover_text("每段下面显示译文：外文配中文，中文配英文")
                        .on_disabled_hover_text("PDF 暂不支持双语对照");
                    if resp.clicked() {
                        self.saved.settings.bilingual = !bi;
                        self.bi.error = None;
                    }
                }
                ui.toggle_value(&mut self.show_settings, "Aa 设置")
                    .on_hover_text("字号、背景、字体等");

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if self.fullscreen { "退出全屏" } else { "⛶ 全屏" };
                    if ui.button(label).on_hover_text("F11").clicked() {
                        self.set_fullscreen(&ctx, !self.fullscreen);
                    }
                    if let (Some(book), true) = (&self.book, reading) {
                        ui.add(egui::Label::new(RichText::new(&book.title).strong()).truncate());
                    }
                });
            });
            ui.add_space(2.0);
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let Some(book) = &self.book else { return };
        let total = book.chapters.len();
        let title = book.chapters.get(self.chapter).map(|c| c.title.clone()).unwrap_or_default();
        let within = if self.content_h > self.viewport_h {
            self.scroll_y / (self.content_h - self.viewport_h)
        } else {
            1.0
        };
        let pct = book.progress(self.chapter, within) * 100.0;
        let mut go: Option<bool> = None;
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(self.chapter > 0, Button::new("← 上一章")).clicked() {
                    go = Some(false);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(self.chapter + 1 < total, Button::new("下一章 →"))
                        .clicked()
                    {
                        go = Some(true);
                    }
                    ui.label(
                        RichText::new(format!("全书 {pct:.1}%")).weak(),
                    );
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(title).truncate());
                    });
                });
            });
            ui.add_space(1.0);
        });
        match go {
            Some(true) => self.next_chapter(),
            Some(false) => self.prev_chapter(Target::Top),
            None => {}
        }
    }

    /// 朗读播放条（在状态栏上面）。
    fn aloud_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(a) = &self.aloud else { return };
        let (cur, total, chapter) = (a.cur, a.sentences.len(), a.chapter);
        let status = match &a.status {
            AloudStatus::Translating(d, t) => {
                let what = if a.mode.is_pair() { "翻译" } else { "翻成英文" };
                Some(format!("正在把{}{what}… {d}/{t}", if self.pdf.is_some() { "本页" } else { "本章" }))
            }
            AloudStatus::Waiting => None,
            AloudStatus::Playing => Some(String::new()),
            AloudStatus::Paused => Some("已暂停".to_string()),
            AloudStatus::Failed(m) => Some(m.clone()),
        };
        let failed = matches!(a.status, AloudStatus::Failed(_));
        let translating = matches!(a.status, AloudStatus::Translating(..));
        let paused = matches!(a.status, AloudStatus::Paused | AloudStatus::Failed(_));
        let notice = a.notice.clone();
        let other_chapter = match &self.pdf {
            Some(v) => !v.visible.contains(&chapter),
            None => chapter != self.chapter,
        };
        let sentence_at = a.sentences.get(cur).map(|s| TextPos { para: s.para, ch: if s.trans { 0 } else { s.start } });
        let chapter_word = if self.pdf.is_some() { "本页" } else { "本章" };
        let chapter_title = self.book.as_ref().and_then(|b| b.chapters.get(chapter)).map(|c| c.title.clone()).unwrap_or_default();
        let src = self.tts_cfg.source;
        let filled = self.tts_cfg.get(src).filled(src);
        let voices: Vec<_> = self
            .voice_list
            .as_ref()
            .filter(|(s, _)| *s == src)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| tts::providers::builtin_voices(src, self.tts_cfg.get(src)))
            .into_iter()
            .chain(tts::providers::builtin_voices_en(src))
            .collect();
        let name_of = |id: &str| match voices.iter().find(|v| v.id == id) {
            Some(v) => v.name.clone(),
            None if id.is_empty() => "系统默认".to_string(),
            None => id.to_string(),
        };
        // 中英文都读时两个声音都列出来
        let voice_name = match a.mode {
            AloudMode::Original => name_of(&filled.voice),
            AloudMode::English => name_of(&filled.voice_en),
            AloudMode::ZhEn | AloudMode::EnZh => format!("{} + {}", name_of(&filled.voice), name_of(&filled.voice_en)),
        };
        let mut mode = self.saved.settings.aloud_mode;
        let can_english = self.pdf.is_none();

        #[derive(Clone, Copy)]
        enum Act {
            Prev,
            Toggle,
            Next,
            Stop,
            Back,
            Settings,
            DismissNotice,
        }
        let mut act = None;
        let mut speed = self.tts_cfg.speed();
        let mut sleep = self.sleep;
        egui::Panel::bottom("aloud").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(cur > 0, Button::new("⏮ 上一句")).clicked() {
                    act = Some(Act::Prev);
                }
                let label = if paused { "▶ 继续" } else { "⏸ 暂停" };
                if ui.add(Button::new(RichText::new(label).strong()).min_size([72.0, 0.0].into())).on_hover_text("空格键").clicked() {
                    act = Some(Act::Toggle);
                }
                if ui.add_enabled(cur + 1 < total, Button::new("下一句 ⏭")).clicked() {
                    act = Some(Act::Next);
                }
                if ui.button("■ 停止").clicked() {
                    act = Some(Act::Stop);
                }
                ui.separator();
                egui::ComboBox::from_id_salt("aloud-speed")
                    .selected_text(format!("语速 {speed}×"))
                    .width(90.0)
                    .show_ui(ui, |ui| {
                        for v in SPEEDS {
                            ui.selectable_value(&mut speed, v, format!("{v}×"));
                        }
                    });
                let sleep_text = match sleep {
                    Sleep::Off => "定时关闭".to_string(),
                    Sleep::ChapterEnd => format!("读完{chapter_word}停"),
                    Sleep::At(t) => {
                        let m = t.saturating_duration_since(Instant::now()).as_secs().div_ceil(60);
                        format!("{m} 分钟后停")
                    }
                };
                egui::ComboBox::from_id_salt("aloud-sleep").selected_text(sleep_text).width(110.0).show_ui(ui, |ui| {
                    if ui.selectable_label(sleep == Sleep::Off, "不定时").clicked() {
                        sleep = Sleep::Off;
                    }
                    for m in [15u64, 30, 60, 90] {
                        if ui.selectable_label(false, format!("{m} 分钟后")).clicked() {
                            sleep = Sleep::At(Instant::now() + Duration::from_secs(m * 60));
                        }
                    }
                    if ui.selectable_label(sleep == Sleep::ChapterEnd, format!("读完{chapter_word}")).clicked() {
                        sleep = Sleep::ChapterEnd;
                    }
                });
                ui.separator();
                if can_english {
                    egui::ComboBox::from_id_salt("aloud-mode")
                        .selected_text(mode.label())
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for m in AloudMode::ALL {
                                ui.selectable_value(&mut mode, m, m.label()).on_hover_text(m.hint());
                            }
                        })
                        .response
                        .on_hover_text("朗读内容：读原文、只读英文，或者每段中文英文都读（用双语对照的翻译）");
                    ui.separator();
                }
                match &status {
                    None => {
                        ui.spinner();
                        ui.label(RichText::new("正在合成…").weak());
                    }
                    Some(m) if translating => {
                        ui.spinner();
                        ui.label(RichText::new(m).weak());
                    }
                    Some(m) if failed => {
                        ui.label(RichText::new(format!("⚠ {m}")).color(ui.visuals().error_fg_color));
                        if ui.button("重试").clicked() {
                            act = Some(Act::Toggle);
                        }
                        if ui.button("换个声音…").clicked() {
                            act = Some(Act::Settings);
                        }
                    }
                    Some(m) => {
                        ui.label(RichText::new(m).weak());
                    }
                }
                if other_chapter {
                    if ui.button(format!("回到正在读的 {chapter_title}")).clicked() {
                        act = Some(Act::Back);
                    }
                } else if let Some(n) = &notice {
                    ui.label(RichText::new(n).weak());
                    if ui.small_button("×").on_hover_text("关掉这条提示").clicked() {
                        act = Some(Act::DismissNotice);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("声音…").on_hover_text("换声音、填 Key").clicked() {
                        act = Some(Act::Settings);
                    }
                    ui.add(egui::Label::new(RichText::new(format!("{} · {voice_name}", src.short())).weak()).truncate());
                });
            });
            ui.add_space(2.0);
        });
        if speed != self.tts_cfg.speed() {
            self.tts_cfg.speed = speed;
        }
        self.saved.settings.aloud_mode = mode;
        self.sleep = sleep;
        match act {
            Some(Act::Prev) => self.seek_aloud(&ctx, -1),
            Some(Act::Next) => self.seek_aloud(&ctx, 1),
            Some(Act::Toggle) => self.toggle_aloud(&ctx),
            Some(Act::Stop) => self.stop_aloud(),
            Some(Act::Back) => {
                match sentence_at.filter(|p| self.pdf.is_some() && p.para != tts::TITLE) {
                    Some(p) => self.go_to(chapter, Target::Pos(p)),
                    None => self.go_to(chapter, Target::Top),
                }
                self.aloud_follow = true;
            }
            Some(Act::Settings) => self.show_tts_settings = true,
            Some(Act::DismissNotice) => {
                if let Some(a) = &mut self.aloud {
                    a.notice = None;
                }
            }
            None => {}
        }
    }

    fn toc_panel(&mut self, ui: &mut egui::Ui) {
        let Some(book) = &self.book else { return };
        // 目录条目：(标题, 跳到第几章/页)。PDF 有书签就用书签，否则列出每一页
        let outline = self.pdf.as_ref().map(|v| &v.info.outline).filter(|o| !o.is_empty());
        let entries: Vec<(String, usize)> = match outline {
            Some(o) => o.iter().map(|e| (format!("{}{}", "　".repeat(e.level.min(6)), e.title), e.page)).collect(),
            None => book.chapters.iter().enumerate().map(|(i, c)| (c.title.clone(), i)).collect(),
        };
        // 当前位置：最后一个不晚于当前章/页的条目（第一个书签之前的页没有）
        let current = entries.iter().rposition(|(_, c)| *c <= self.chapter);
        let unit = if book.pdf { "页" } else { "章" };
        let total = book.chapters.len();
        let mut jump = None;
        egui::Panel::left("toc")
            .resizable(true)
            .default_size(280.0)
            .min_size(180.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.heading("目录");
                    ui.label(RichText::new(format!("共 {total} {unit}")).weak());
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.toc_filter)
                        .hint_text(if book.pdf { "输入页码或标题筛选" } else { "输入章节号或标题筛选" })
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(4.0);

                let filter = self.toc_filter.trim();
                let items: Vec<usize> = if filter.is_empty() {
                    (0..entries.len()).collect()
                } else {
                    (0..entries.len()).filter(|&i| entries[i].0.contains(filter)).collect()
                };
                let row_h = ui.spacing().interact_size.y;
                let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if self.toc_scroll_pending && filter.is_empty() {
                    let step = row_h + ui.spacing().item_spacing.y;
                    area = area.vertical_scroll_offset((current.unwrap_or(0) as f32 * step - 200.0).max(0.0));
                    self.toc_scroll_pending = false;
                }
                area.show_rows(ui, row_h, items.len(), |ui, range| {
                    for &i in &items[range] {
                        let r = ui.add_sized(
                            [ui.available_width(), row_h],
                            Button::selectable(Some(i) == current, &entries[i].0)
                                .truncate()
                                .right_text(""),
                        );
                        if r.clicked() {
                            jump = Some(entries[i].1);
                        }
                    }
                });
            });
        if let Some(i) = jump {
            self.go_to(i, Target::Top);
        }
    }

    fn search_panel(&mut self, ui: &mut egui::Ui) {
        let mut jump = None;
        let mut run = false;
        egui::Panel::right("search")
            .resizable(true)
            .default_size(320.0)
            .min_size(220.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.heading("全书搜索");
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.search_input)
                            .hint_text("输入要找的文字，按回车")
                            .desired_width(ui.available_width() - 56.0),
                    );
                    if self.focus_search {
                        r.request_focus();
                        self.focus_search = false;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        run = true;
                    }
                    if ui.button("搜索").clicked() {
                        run = true;
                    }
                });
                if !self.search_query.is_empty() {
                    let n = self.hits.len();
                    let msg = if n == 0 {
                        "没有找到".to_string()
                    } else if n >= MAX_HITS {
                        format!("找到很多处，只显示前 {MAX_HITS} 处")
                    } else {
                        format!("找到 {n} 处")
                    };
                    ui.label(RichText::new(msg).weak());
                }
                ui.separator();
                let Some(book) = &self.book else { return };
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    for hit in &self.hits {
                        let title = &book.chapters[hit.chapter].title;
                        let r = ui
                            .add(
                                Button::new(
                                    RichText::new(format!("{title}\n{}", hit.snippet)),
                                )
                                .wrap()
                                .frame(false)
                                .min_size([ui.available_width(), 0.0].into()),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if r.clicked() {
                            jump = Some((hit.pos, hit.chapter));
                        }
                        ui.separator();
                    }
                });
            });
        if run {
            self.run_search();
        }
        if let Some((pos, ch)) = jump {
            self.jump_to_hit(pos, ch);
        }
    }

    fn notes_panel(&mut self, ui: &mut egui::Ui) {
        let Some(book) = &self.book else { return };
        let mut jump = None;
        let mut export = false;
        let mut delete = None;
        egui::Panel::right("notes")
            .resizable(true)
            .default_size(320.0)
            .min_size(220.0)
            .show(ui, |ui| {
                ui.style_mut().interaction.selectable_labels = false;
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.heading("笔记");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let any = !self.notes.highlights.is_empty();
                        if ui
                            .add_enabled(any, Button::new("导出…"))
                            .on_hover_text("存成 Markdown 文件，可粘贴到备忘录、Obsidian 等")
                            .clicked()
                        {
                            export = true;
                        }
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.selectable_label(self.notes_filter.is_none(), "全部").clicked() {
                        self.notes_filter = None;
                    }
                    for c in HlColor::ALL {
                        let mut b = Button::new("").fill(c.solid()).min_size([18.0, 18.0].into()).corner_radius(9.0);
                        if self.notes_filter == Some(c) {
                            b = b.stroke(Stroke::new(2.0, ui.visuals().strong_text_color()));
                        }
                        if ui.add(b).on_hover_text(format!("只看{}色", c.label())).clicked() {
                            self.notes_filter = Some(c);
                        }
                    }
                    ui.checkbox(&mut self.notes_only_text, "只看写了笔记的");
                });
                ui.separator();

                let mut list: Vec<&notes::Highlight> = self
                    .notes
                    .highlights
                    .iter()
                    .filter(|h| self.notes_filter.is_none_or(|c| h.color == c))
                    .filter(|h| !self.notes_only_text || !h.note.trim().is_empty())
                    .collect();
                list.sort_by_key(|h| (h.lost, h.anchor.chapter, h.anchor.start));
                if list.is_empty() {
                    ui.label(
                        RichText::new(if self.notes.highlights.is_empty() {
                            "还没有划线。\n\n在正文上按住鼠标拖动选中文字，就能划线、写笔记。"
                        } else {
                            "没有符合筛选条件的划线。"
                        })
                        .weak(),
                    );
                }
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let mut group: Option<Option<usize>> = None;
                    for h in list {
                        let g = (!h.lost).then_some(h.anchor.chapter);
                        if group != Some(g) {
                            ui.add_space(4.0);
                            let title = match g {
                                Some(c) => book.chapters.get(c).map_or(String::new(), |c| c.title.clone()),
                                None => "找不到原文（书的内容变了）".into(),
                            };
                            ui.label(RichText::new(title).small().weak());
                            group = Some(g);
                        }
                        let item = egui::Frame::new()
                            .inner_margin(egui::Margin { left: 12, right: 4, top: 4, bottom: 4 })
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let mut quote: String = h.anchor.quote.chars().take(90).collect();
                                if h.anchor.quote.chars().count() > 90 {
                                    quote.push('…');
                                }
                                ui.label(if book.pdf { pdf::tidy(&quote) } else { quote.replace('\n', " ") });
                                if !h.note.trim().is_empty() {
                                    ui.label(RichText::new(format!("📝 {}", h.note.trim())).strong());
                                }
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(state::ago(h.updated)).small().weak());
                                    if h.lost && ui.small_button("删除").clicked() {
                                        delete = Some(h.id);
                                    }
                                });
                            })
                            .response;
                        let bar = Rect::from_min_size(item.rect.min, Vec2::new(4.0, item.rect.height()));
                        ui.painter().rect_filled(bar, 2.0, h.color.solid());
                        if !h.lost {
                            let r = ui
                                .interact(item.rect, Id::unique(("note-item", h.id)), Sense::click())
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("跳到原文");
                            if r.hovered() {
                                ui.painter().rect_stroke(
                                    item.rect,
                                    4.0,
                                    Stroke::new(1.0, ui.visuals().weak_text_color()),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if r.clicked() {
                                jump = Some((h.anchor.chapter, h.anchor.start));
                            }
                        }
                        ui.separator();
                    }
                });
            });
        if let Some(id) = delete {
            self.notes.highlights.retain(|h| h.id != id);
            self.save_notes();
        }
        if let Some((c, p)) = jump {
            self.go_to(c, Target::Pos(p));
        }
        if export && let Some(book) = &self.book {
            let md = notes::export_markdown(&book.title, book, &self.notes.highlights);
            if let Some(path) = rfd::FileDialog::new()
                .set_title("导出笔记")
                .set_file_name(format!("{} 笔记.md", book.title))
                .add_filter("Markdown", &["md"])
                .save_file()
                && let Err(e) = std::fs::write(&path, md)
            {
                self.error = Some(format!("导出失败：{e}"));
            }
        }
    }

    fn reading(&mut self, ui: &mut egui::Ui) {
        if self.pdf.is_some() {
            self.pdf_reading(ui);
            return;
        }
        let Some(book) = &self.book else { return };
        let settings = &self.saved.settings;
        let theme = settings.theme;
        let highlight = (self.show_search && !self.search_query.is_empty()).then_some(self.search_query.as_str());
        let jump = self.jump_to_para.take();
        let mut jump_y: Option<f32> = None;
        let pending = self.pending_scroll.take();
        let mut nav: Option<i32> = None;
        let mut toc = false;

        // 选区 / 菜单的变化先记下来，闭包外再写回（闭包里借用着 self.book）
        let dark = theme.dark();
        let indent = if settings.indent { 2 } else { 0 };
        let sel_bg = if dark { Color32::from_rgb(0x3A, 0x5A, 0x80) } else { Color32::from_rgb(0xB3, 0xD4, 0xFC) };
        let sel = self.sel_range();
        let mut sel_update: Option<Option<(TextPos, TextPos)>> = None;
        let mut sel_chapter: Option<usize> = None;
        let mut selecting_update: Option<bool> = None;
        let mut menu_update: Option<Option<Menu>> = None;
        let mut dict_update: Option<DictPopup> = None;
        // 译文的位置和排版（点译文里的词查词典）
        let mut trans_laid: Vec<(Rect, Arc<Galley>)> = Vec::new();
        let mut autoscroll: Option<f32> = None;
        let old_scroll = self.scroll_y;

        // 正在朗读的句子（只在看的就是朗读那章时显示）
        let aloud_span = self
            .aloud
            .as_ref()
            .filter(|a| a.chapter == self.chapter)
            .and_then(|a| a.sentences.get(a.cur))
            .filter(|s| s.para != tts::TITLE)
            .map(|s| (s.para, s.start..s.end, s.trans));
        let follow = self.aloud_follow && aloud_span.is_some() && !self.selecting && self.menu.is_none();
        let bi_tag = self.bilingual_on().then(|| self.bi.cfg.tag());
        let mut follow_y: Option<f32> = None;
        let mut first_visible: Option<usize> = None;

        let out = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme.background()))
            .show(ui, |ui| {
                let mut area = egui::ScrollArea::vertical()
                    .id_salt("reader")
                    .auto_shrink([false, false]);
                if let Some(y) = pending {
                    area = area.vertical_scroll_offset(y);
                }
                area.show(ui, |ui| {
                    let content_top = ui.min_rect().top();
                    let avail = ui.available_width();
                    let margin = 32.0_f32.min(avail * 0.06);
                    let col = (avail - margin * 2.0).min(settings.max_width).max(160.0);
                    let pad = ((avail - col) / 2.0).max(0.0);
                    let fs = settings.font_size;
                    let family = FontFamily::Name(READER_FAMILY.into());

                    ui.add_space(fs * 1.6);
                    ui.horizontal_top(|ui| {
                        ui.add_space(pad);
                        ui.vertical(|ui| {
                            ui.set_width(col);
                            ui.spacing_mut().item_spacing.y = fs * settings.para_spacing;

                            let ch = &book.chapters[self.chapter];
                            ui.label(
                                RichText::new(&ch.title)
                                    .font(FontId::new(fs * 1.4, family.clone()))
                                    .color(theme.text())
                                    .strong(),
                            );
                            ui.add_space(fs * 0.8);

                            let mut laid: Laid = Vec::with_capacity(self.paras.len());
                            let mut lens = Vec::with_capacity(self.paras.len());
                            for (i, r) in self.paras.iter().enumerate() {
                                let text = &book.text[r.clone()];
                                let len = text.chars().count();
                                // 着色层：搜索命中 < 划线 < 选区
                                let mut layers: Vec<(Range<usize>, Color32)> = Vec::new();
                                if let Some(q) = highlight.filter(|q| !q.is_empty()) {
                                    for (b, m) in text.match_indices(q) {
                                        let s = text[..b].chars().count();
                                        layers.push((s..s + m.chars().count(), theme.highlight()));
                                    }
                                }
                                for (rg, c, _) in notes::para_spans(&self.notes.highlights, self.chapter, i, len) {
                                    layers.push((rg, c.fill(dark)));
                                }
                                if let Some((a, b)) = sel
                                    && a.para <= i
                                    && i <= b.para
                                {
                                    let s = if a.para == i { a.ch } else { 0 };
                                    let e = if b.para == i { b.ch } else { len };
                                    if s < e {
                                        layers.push((s..e, sel_bg));
                                    }
                                }
                                let segs = notes::segments(text, &layers);
                                let reading_now = aloud_span.as_ref().filter(|(p, _, t)| *p == i && !*t).map(|(_, r, _)| {
                                    let b = |c: usize| text.char_indices().nth(c).map_or(text.len(), |(b, _)| b);
                                    b(r.start)..b(r.end)
                                });
                                let job = paragraph_job(text, settings, col, &segs, reading_now.clone());
                                let galley = ui.painter().layout_job(job);
                                let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
                                ui.painter().galley(rect.min, galley.clone(), theme.text());
                                if jump == Some(i) {
                                    jump_y = Some(rect.top() - content_top);
                                }
                                let clip = ui.clip_rect();
                                if first_visible.is_none() && rect.bottom() > clip.top() {
                                    first_visible = Some(i);
                                }
                                // 朗读到的句子不在屏幕里：滚过去
                                if follow && let Some((_, r, _)) = aloud_span.as_ref().filter(|(p, _, t)| *p == i && !*t) {
                                    let caret = |c: usize| {
                                        galley.pos_from_cursor(egui::text::CCursor::new(c + indent)).translate(rect.min.to_vec2())
                                    };
                                    let (top, bottom) = (caret(r.start).top(), caret(r.end).bottom());
                                    let lh = settings.font_size * settings.line_spacing;
                                    if top < clip.top() + 4.0 || bottom > clip.bottom() - lh {
                                        follow_y = Some(top - content_top);
                                    }
                                }
                                laid.push((rect, galley));
                                lens.push(len);

                                // 双语对照：译文排在原文下面，小一号、淡一些
                                if let Some(tag) = &bi_tag {
                                    let shown = match self.translation_for(tag, text) {
                                        Shown::Text(t) => Some((t, 0.6)),
                                        Shown::Pending => Some(("翻译中…", 0.35)),
                                        Shown::Nothing => None,
                                    };
                                    if let Some((t, alpha)) = shown {
                                        ui.add_space(-ui.spacing().item_spacing.y * 0.6);
                                        let size = fs * 0.82;
                                        let tf = TextFormat {
                                            font_id: FontId::new(size, family.clone()),
                                            color: theme.text().gamma_multiply(alpha),
                                            line_height: Some(size * 1.6),
                                            valign: Align::Center,
                                            ..Default::default()
                                        };
                                        let mut job = LayoutJob::default();
                                        job.wrap.max_width = col;
                                        if settings.indent {
                                            job.append("\u{3000}\u{3000}", 0.0, tf.clone());
                                        }
                                        // 只读英文时正在读译文里的这句：和原文一样标出来
                                        let reading = aloud_span.as_ref().filter(|(p, _, tr)| *p == i && *tr).map(|(_, r, _)| {
                                            let b = |c: usize| t.char_indices().nth(c).map_or(t.len(), |(b, _)| b);
                                            b(r.start)..b(r.end)
                                        });
                                        match &reading {
                                            Some(rg) => {
                                                let mut hl = tf.clone();
                                                hl.color = theme.text();
                                                hl.underline = Stroke::new(2.0, Color32::from_rgb(0xE0, 0x7A, 0x2E));
                                                hl.background = Color32::from_rgba_unmultiplied(0xE0, 0x7A, 0x2E, if dark { 0x38 } else { 0x26 });
                                                job.append(&t[..rg.start], 0.0, tf.clone());
                                                job.append(&t[rg.clone()], 0.0, hl);
                                                job.append(&t[rg.end..], 0.0, tf);
                                            }
                                            None => job.append(t, 0.0, tf),
                                        }
                                        let g = ui.painter().layout_job(job);
                                        let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                                        ui.painter().galley(r.min, g.clone(), theme.text());
                                        if follow && let Some((_, cr, _)) = aloud_span.as_ref().filter(|(p, _, tr)| *p == i && *tr) {
                                            let caret = |c: usize| g.pos_from_cursor(egui::text::CCursor::new(c + indent)).translate(r.min.to_vec2());
                                            let (top, bottom) = (caret(cr.start).top(), caret(cr.end).bottom());
                                            let clip = ui.clip_rect();
                                            if top < clip.top() + 4.0 || bottom > clip.bottom() - size * 1.6 {
                                                follow_y = Some(top - content_top);
                                            }
                                        }
                                        if alpha > 0.5 {
                                            trans_laid.push((r, g));
                                        }
                                    }
                                }
                            }

                            // 有笔记的划线：末尾画个小圆点
                            for h in self.notes.highlights.iter().filter(|h| {
                                !h.lost && h.anchor.chapter == self.chapter && !h.note.trim().is_empty()
                            }) {
                                if let Some(rc) = caret_rect(&laid, indent, h.anchor.end) {
                                    // 行高比字高，字在行内垂直居中：圆点放在字的右上角
                                    let glyph_top = rc.top() + (rc.height() - settings.font_size) / 2.0;
                                    let dot = Pos2::new(rc.right() + 3.0, glyph_top + 2.0);
                                    ui.painter().circle_filled(dot, 3.5, h.color.solid());
                                }
                            }

                            // 拖动选字 / 点击划线
                            if let Some((first, _)) = laid.first() {
                                let bottom = laid.last().map_or(first.bottom(), |(r, _)| r.bottom());
                                let area = Rect::from_min_max(first.min, Pos2::new(first.left() + col, bottom));
                                let resp = ui
                                    .interact(area, Id::unique("reader-text"), Sense::click_and_drag())
                                    .on_hover_cursor(egui::CursorIcon::Text);
                                let at = |p: Pos2| hit(&laid, &lens, indent, p);
                                let highlight_at = |t: TextPos, with_note: bool| {
                                    notes::para_spans(&self.notes.highlights, self.chapter, t.para, lens[t.para])
                                        .into_iter()
                                        .rev()
                                        .filter(|(r, ..)| r.contains(&t.ch))
                                        .map(|(.., id)| id)
                                        .find(|id| {
                                            !with_note
                                                || self.notes.highlights.iter().any(|h| h.id == *id && !h.note.trim().is_empty())
                                        })
                                };
                                if resp.drag_started() {
                                    if let Some(p) = ui.input(|i| i.pointer.press_origin()).and_then(at) {
                                        sel_update = Some(Some((p, p)));
                                        sel_chapter = Some(self.chapter);
                                        selecting_update = Some(true);
                                        menu_update = Some(None);
                                    }
                                } else if resp.dragged()
                                    && self.selecting
                                    && let Some(pp) = resp.interact_pointer_pos()
                                {
                                    if let (Some(p), Some((a, _))) = (at(pp), self.sel) {
                                        sel_update = Some(Some((a, p)));
                                    }
                                    // 拖到可见区上下边缘时自动滚动
                                    let clip = ui.clip_rect();
                                    if pp.y > clip.bottom() - 30.0 {
                                        autoscroll = Some(14.0);
                                    } else if pp.y < clip.top() + 30.0 {
                                        autoscroll = Some(-14.0);
                                    }
                                }
                                if resp.drag_stopped() {
                                    selecting_update = Some(false);
                                    match sel_update.flatten().or(self.sel) {
                                        Some((a, b)) if a != b => {
                                            let pos = caret_rect(&laid, indent, a.max(b))
                                                .map_or(first.left_bottom(), |r| r.left_bottom());
                                            menu_update = Some(Some(Menu::Selection(pos)));
                                        }
                                        _ => sel_update = Some(None),
                                    }
                                }
                                // 查词典：单击译文里的词，或双击原文里的词
                                let word_at = |p: Pos2| -> Option<(String, Option<dict::Entry>)> {
                                    if let Some((r, g)) = trans_laid.iter().find(|(r, _)| r.expand(2.0).contains(p)) {
                                        let i = g.cursor_from_pos(p - r.min).index.0;
                                        let e = dict::lookup_at(g.text(), i)?;
                                        return Some((e.term.clone(), Some(e)));
                                    }
                                    None
                                };
                                if dict::available()
                                    && resp.clicked()
                                    && let Some(p) = resp.interact_pointer_pos()
                                    && let Some((term, entry)) = word_at(p)
                                {
                                    dict_update = Some(DictPopup { pos: p, term, entry });
                                } else if dict::available()
                                    && resp.double_clicked()
                                    && let Some(p) = resp.interact_pointer_pos()
                                    && let Some(t) = at(p)
                                    && let Some(e) = dict::lookup_at(&book.text[self.paras[t.para].clone()], t.ch)
                                {
                                    sel_update = Some(None);
                                    menu_update = Some(None);
                                    dict_update = Some(DictPopup { pos: p, term: e.term.clone(), entry: Some(e) });
                                } else if resp.clicked() {
                                    let p = resp.interact_pointer_pos();
                                    sel_update = Some(None);
                                    menu_update = Some(
                                        p.and_then(|p| at(p).and_then(|t| highlight_at(t, false)).map(|id| Menu::Highlight(id, p))),
                                    );
                                }
                                if !self.selecting
                                    && let Some(p) = resp.hover_pos()
                                    && let Some(id) = at(p).and_then(|t| highlight_at(t, true))
                                    && let Some(h) = self.notes.highlights.iter().find(|h| h.id == id)
                                {
                                    let note = h.note.trim().to_string();
                                    resp.on_hover_ui_at_pointer(|ui| {
                                        ui.set_max_width(320.0);
                                        ui.label(note);
                                    });
                                }
                            }

                            let note = match (ch.hidden, ch.repeated) {
                                (0, 0) => None,
                                (h, 0) => Some(format!("本章已净化 {h} 处广告")),
                                (0, r) => Some(format!("本章已去掉 {r} 行重复内容")),
                                (h, r) => Some(format!("本章已净化 {h} 处广告、去掉 {r} 行重复内容")),
                            };
                            if let Some(note) = note {
                                ui.label(
                                    RichText::new(format!("{note}（可在设置里关闭）"))
                                        .size(13.0)
                                        .color(theme.text().gamma_multiply(0.5)),
                                );
                            }
                            ui.add_space(fs * 2.0);
                            ui.separator();
                            ui.add_space(fs);
                            ui.horizontal(|ui| {
                                let big = |t: &str| Button::new(RichText::new(t).size(17.0)).min_size([120.0, 40.0].into());
                                if ui.add_enabled(self.chapter > 0, big("← 上一章")).clicked() {
                                    nav = Some(-1);
                                }
                                if ui.add(big("☰ 目录")).clicked() {
                                    toc = true;
                                }
                                let has_next = self.chapter + 1 < book.chapters.len();
                                let next = if has_next { "下一章 →" } else { "已经是最后一章" };
                                if ui.add_enabled(has_next, big(next)).clicked() {
                                    nav = Some(1);
                                }
                            });
                            ui.add_space(fs * 6.0);
                        });
                    });
                })
            });
        let area = out.inner;
        self.scroll_y = area.state.clamped_offset().y;
        self.viewport_h = area.inner_rect.height();
        self.content_h = area.content_size.y;

        if let Some(s) = sel_update {
            self.sel = s;
        }
        if let Some(c) = sel_chapter {
            self.sel_chapter = c;
        }
        if let Some(s) = selecting_update {
            self.selecting = s;
        }
        if let Some(d) = dict_update {
            self.dict = Some(d);
        }
        if let Some(m) = menu_update {
            self.menu = m;
        } else if (self.scroll_y - old_scroll).abs() > 1.0 {
            self.menu = None; // 菜单是按屏幕位置放的，滚动后就对不上了
        }
        if let Some(d) = autoscroll {
            let max = (self.content_h - self.viewport_h).max(0.0);
            self.pending_scroll = Some((self.scroll_y + d).clamp(0.0, max));
            ui.ctx().request_repaint();
        }
        if let Some(y) = jump_y {
            // 把搜索命中的段落放在屏幕上方约 1/3 处
            self.pending_scroll = Some((y - self.viewport_h * 0.33).max(0.0));
            ui.ctx().request_repaint();
        }
        if follow {
            self.aloud_follow = false;
            if let Some(y) = follow_y {
                self.pending_scroll = Some((y - self.viewport_h * 0.25).max(0.0));
                ui.ctx().request_repaint();
            }
        }
        if let Some(i) = first_visible {
            self.first_visible = i;
        }

        match nav {
            Some(1) => self.next_chapter(),
            Some(_) => self.prev_chapter(Target::Top),
            None => {}
        }
        if toc {
            self.show_toc = true;
            self.toc_scroll_pending = true;
        }
    }

    fn shelf(&mut self, ui: &mut egui::Ui) {
        let mut action = None;
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let avail = ui.available_width();
                let col = avail.min(680.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(((avail - col) / 2.0).max(0.0));
                    ui.vertical(|ui| {
                        ui.set_width(col);
                        ui.add_space(28.0);
                        ui.heading(RichText::new("我的书架").size(26.0));
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            let open = Button::new(RichText::new("📂  打开 TXT / EPUB / PDF…").size(18.0))
                                .min_size([280.0, 46.0].into());
                            if ui.add(open).clicked() {
                                self.pick_and_open(&ctx);
                            }
                            if cfg!(target_os = "macos") {
                                let import = Button::new(RichText::new("📚  从“图书”App 导入…").size(18.0))
                                    .min_size([220.0, 46.0].into());
                                if ui.add(import).on_hover_text("把“图书”App 里的 EPUB / PDF 加到书架（不复制文件）").clicked() {
                                    self.start_import(&ctx);
                                }
                            }
                        });
                        ui.label(RichText::new("也可以直接把 .txt、.epub 或 .pdf 文件拖进这个窗口").weak());
                        ui.add_space(20.0);

                        if self.saved.books.is_empty() {
                            ui.label("书架还是空的。打开一本小说后，这里会记住你读到哪里，下次接着读。");
                        }
                        if self.saved.books.len() > 6 {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.shelf_filter)
                                    .hint_text("🔍 按书名查找")
                                    .desired_width(240.0),
                            );
                            ui.add_space(8.0);
                        }
                        let filter = self.shelf_filter.trim().to_lowercase();
                        for rec in self.saved.books.iter().filter(|r| filter.is_empty() || r.title.to_lowercase().contains(&filter)) {
                            let exists = rec.path.exists();
                            egui::Frame::group(ui.style()).inner_margin(12.0).show(ui, |ui| {
                                ui.set_width(col - 26.0);
                                ui.label(RichText::new(&rec.title).size(19.0).strong());
                                if rec.chapter_title.is_empty() {
                                    ui.label("还没开始读");
                                } else {
                                    ui.label(format!("读到：{}　（{:.1}%）", rec.chapter_title, rec.progress * 100.0));
                                }
                                ui.add(egui::ProgressBar::new(rec.progress).desired_height(6.0));
                                if rec.last_read > 0 {
                                    ui.label(RichText::new(format!("上次阅读：{}", state::ago(rec.last_read))).weak());
                                }
                                if !exists {
                                    ui.colored_label(
                                        Color32::from_rgb(0xC0, 0x39, 0x2B),
                                        format!("找不到文件了（可能被移动或删除）：{}", rec.path.display()),
                                    );
                                }
                                ui.horizontal(|ui| {
                                    if exists {
                                        let label = if rec.chapter_title.is_empty() { "开始阅读" } else { "继续阅读" };
                                        if ui.button(label).clicked() {
                                            action = Some(ShelfAction::Continue(rec.path.clone()));
                                        }
                                    } else if ui.button("重新找到这本书…").clicked() {
                                        action = Some(ShelfAction::Relocate(rec.path.clone()));
                                    }
                                    if ui.button("移出书架").on_hover_text("只是从列表中去掉，不会删除文件").clicked() {
                                        action = Some(ShelfAction::Remove(rec.path.clone()));
                                    }
                                });
                            });
                            ui.add_space(6.0);
                        }
                    });
                });
            });
        });

        match action {
            Some(ShelfAction::Continue(path)) => {
                if self.book.as_ref().is_some_and(|b| b.path == path) {
                    self.view = View::Read;
                } else {
                    self.sync_progress();
                    self.open(&ctx, path, None);
                }
            }
            Some(ShelfAction::Remove(path)) => {
                let has_notes = self
                    .saved
                    .record(&path)
                    .and_then(|r| notes::path_for(&r.id))
                    .is_some_and(|p| p.exists());
                if has_notes {
                    self.confirm_remove = Some(path);
                } else {
                    self.remove_book(&path, false);
                }
            }
            Some(ShelfAction::Relocate(old)) => {
                if let Some(new) = pick_txt() {
                    if let Some(rec) = self.saved.record_mut(&old) {
                        rec.path = new.clone();
                    }
                    self.open(&ctx, new, None);
                }
            }
            None => {}
        }
    }

    // -----------------------------------------------------------------------
    // 从“图书”App 导入

    fn start_import(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        // 第一次读“图书”App 的目录时系统会弹窗询问，放到后台免得界面卡住
        std::thread::spawn(move || {
            let _ = tx.send(apple_books::scan());
            ctx.request_repaint();
        });
        self.import = Some(Import { rx: Some(rx), entries: Vec::new(), chosen: Vec::new(), filter: String::new(), anchor: None });
    }

    fn import_dialog(&mut self, ctx: &egui::Context) {
        let Some(imp) = &mut self.import else { return };
        if let Some(rx) = &imp.rx {
            match rx.try_recv() {
                Ok(Ok(entries)) => {
                    imp.chosen = vec![false; entries.len()];
                    imp.entries = entries;
                    imp.rx = None;
                }
                Ok(Err(e)) => {
                    self.error = Some(e);
                    self.import = None;
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("读取“图书”App 的书库时出错了。".into());
                    self.import = None;
                    return;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let saved = &self.saved;
        let mut done: Option<bool> = None; // Some(true) 加入书架
        let resp = egui::Modal::new(Id::unique("import-books")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading("从“图书”App 导入");
            ui.add_space(4.0);
            if imp.rx.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("正在读取书库…（如果系统询问是否允许访问其他 App 的数据，请点“允许”）");
                });
            } else if imp.entries.is_empty() {
                ui.label("“图书”App 里没有 EPUB 或 PDF。");
            } else {
                ui.label(RichText::new("书不会复制，书架直接打开“图书”App 里的文件。商店买的书有版权保护，只能在“图书”App 里读。").weak());
                ui.add_space(6.0);
                let f = imp.filter.trim().to_lowercase();
                let matches = |e: &apple_books::Entry| {
                    f.is_empty() || e.title.to_lowercase().contains(&f) || e.author.to_lowercase().contains(&f)
                };
                let selectable = |i: usize, e: &apple_books::Entry| {
                    let _ = i;
                    e.status == apple_books::Status::Ok && saved.record(&e.path).is_none()
                };
                // 当前列表里能选的（有查找词时只算找到的）
                let visible: Vec<usize> =
                    (0..imp.entries.len()).filter(|&i| selectable(i, &imp.entries[i]) && matches(&imp.entries[i])).collect();
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut imp.filter).hint_text("🔍 按书名或作者查找").desired_width(220.0));
                    let all = !visible.is_empty() && visible.iter().all(|&i| imp.chosen[i]);
                    let label = if all {
                        "☐ 全不选".to_string()
                    } else if f.is_empty() {
                        format!("☑ 全选（{} 本）", visible.len())
                    } else {
                        format!("☑ 全选找到的 {} 本", visible.len())
                    };
                    if ui.add_enabled(!visible.is_empty(), Button::new(RichText::new(label).strong())).clicked() {
                        for &i in &visible {
                            imp.chosen[i] = !all;
                        }
                    }
                });
                ui.label(RichText::new("提示：按住 Shift 再点一本，会选中两本之间的所有书。").weak().small());
                ui.add_space(4.0);
                let shift = ui.input(|i| i.modifiers.shift);
                egui::ScrollArea::vertical().max_height(ctx.content_rect().height() * 0.6).auto_shrink([false, true]).show(ui, |ui| {
                    for (i, e) in imp.entries.iter().enumerate() {
                        if !matches(e) {
                            continue;
                        }
                        let on_shelf = saved.record(&e.path).is_some();
                        let ok = e.status == apple_books::Status::Ok && !on_shelf;
                        ui.horizontal(|ui| {
                            let mut c = imp.chosen[i] && ok;
                            let label = if e.author.is_empty() {
                                e.title.clone()
                            } else {
                                let author: String = e.author.chars().take(20).collect();
                                let more = if e.author.chars().count() > 20 { "…" } else { "" };
                                format!("{}　— {author}{more}", e.title)
                            };
                            if ui.add_enabled(ok, egui::Checkbox::new(&mut c, label)).changed() {
                                match imp.anchor.filter(|_| shift) {
                                    // Shift：把上次点的那本到这本之间（列表里看得到、能选的）都设成同样的状态
                                    Some(a) => {
                                        for j in a.min(i)..=a.max(i) {
                                            let ej = &imp.entries[j];
                                            if ej.status == apple_books::Status::Ok && saved.record(&ej.path).is_none() && matches(ej) {
                                                imp.chosen[j] = c;
                                            }
                                        }
                                    }
                                    None => imp.chosen[i] = c,
                                }
                                imp.anchor = Some(i);
                            }
                            let note = match e.status {
                                _ if on_shelf => "已在书架".to_string(),
                                apple_books::Status::Drm => "有版权保护".to_string(),
                                apple_books::Status::Missing => "还在 iCloud 里，先在“图书”App 里下载".to_string(),
                                apple_books::Status::Ok => e.kind.label().to_string(),
                            };
                            ui.label(RichText::new(note).weak().small());
                        });
                    }
                });
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let n = imp.chosen.iter().filter(|&&c| c).count();
                if ui.add_enabled(n > 0, Button::new(format!("加入书架（{n} 本）"))).clicked() {
                    done = Some(true);
                }
                if ui.button("取消").clicked() {
                    done = Some(false);
                }
            });
        });
        if resp.should_close() && done.is_none() {
            done = Some(false);
        }
        if let Some(add) = done {
            let imp = self.import.take().unwrap();
            if add {
                for (e, _) in imp.entries.iter().zip(&imp.chosen).filter(|(_, c)| **c) {
                    self.saved.add(&e.path, &e.title);
                }
            }
        }
    }

    fn remove_book(&mut self, path: &Path, delete_notes: bool) {
        if delete_notes
            && let Some(p) = self.saved.record(path).and_then(|r| notes::path_for(&r.id))
            && let Err(e) = std::fs::remove_file(p)
        {
            self.error = Some(format!("删除笔记失败：{e}"));
        }
        self.saved.books.retain(|b| b.path != path);
        if self.book.as_ref().is_some_and(|b| b.path == path) {
            self.book = None;
            self.pdf = None;
            self.notes = notes::NoteFile::default();
            self.notes_book = None;
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        let mut reopen: Option<Encoding> = None;
        let mut pick_font = false;
        let mut open_tts = false;
        let mut open_translate = false;
        egui::Window::new("阅读设置")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::RIGHT_TOP, [-12.0, 48.0])
            .show(ctx, |ui| {
                let s = &mut self.saved.settings;
                let pdf = self.book.as_ref().is_some_and(|b| b.pdf) && self.view == View::Read;
                if pdf {
                    ui.label(RichText::new("正在看 PDF：字号、字体、净化等只对 TXT 小说有效，所以是灰的。").weak());
                    ui.add_space(4.0);
                }
                egui::Grid::new("settings").num_columns(2).spacing([16.0, 12.0]).show(ui, |ui| {
                    if pdf {
                        ui.label("PDF 缩放");
                        ui.horizontal(|ui| {
                            if ui.button("－").clicked() {
                                s.pdf_zoom = pdf_view::zoom_step(s.pdf_zoom, -1);
                            }
                            ui.label(format!("{:.0}%", s.pdf_zoom * 100.0));
                            if ui.button("＋").clicked() {
                                s.pdf_zoom = pdf_view::zoom_step(s.pdf_zoom, 1);
                            }
                            if ui.button("适合宽度").clicked() {
                                s.pdf_zoom = 1.0;
                            }
                        });
                        ui.end_row();
                        ui.label("PDF 夜间");
                        ui.add_enabled(s.theme.dark(), egui::Checkbox::new(&mut s.pdf_invert, "夜间背景下反色显示（白纸变黑）"));
                        ui.end_row();
                    }
                    ui.label("字号");
                    ui.add_enabled_ui(!pdf, |ui| ui.horizontal(|ui| {
                        if ui.button("A-").clicked() {
                            s.font_size = (s.font_size - 1.0).max(12.0);
                        }
                        ui.add(egui::Slider::new(&mut s.font_size, 12.0..=48.0).step_by(1.0));
                        if ui.button("A+").clicked() {
                            s.font_size = (s.font_size + 1.0).min(48.0);
                        }
                    }));
                    ui.end_row();

                    ui.label("行距");
                    ui.add_enabled(!pdf, egui::Slider::new(&mut s.line_spacing, 1.2..=3.0).step_by(0.1));
                    ui.end_row();

                    ui.label("段落间距");
                    ui.add_enabled(!pdf, egui::Slider::new(&mut s.para_spacing, 0.0..=2.0).step_by(0.1));
                    ui.end_row();

                    ui.label("版面宽度");
                    ui.add_enabled(!pdf, egui::Slider::new(&mut s.max_width, 480.0..=1600.0).step_by(20.0).suffix(" px"));
                    ui.end_row();

                    ui.label("段首缩进");
                    ui.add_enabled(!pdf, egui::Checkbox::new(&mut s.indent, "每段开头空两格"));
                    ui.end_row();

                    ui.label("背景");
                    ui.horizontal(|ui| {
                        for t in Theme::ALL {
                            let selected = s.theme == t;
                            let mut b = Button::new(RichText::new(t.label()).color(t.text()))
                                .fill(t.background())
                                .min_size([64.0, 32.0].into());
                            if selected {
                                b = b.stroke(egui::Stroke::new(2.0, Color32::from_rgb(0x3A, 0x7B, 0xD5)));
                            }
                            if ui.add(b).clicked() {
                                s.theme = t;
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("字体");
                    ui.add_enabled_ui(!pdf, |ui| ui.vertical(|ui| {
                        let current = match s.font.as_deref() {
                            None => "跟随系统".to_string(),
                            Some(k) if k.starts_with("file:") => {
                                self.custom_font.as_ref().map_or("自定义字体".into(), |f| f.family.clone())
                            }
                            Some(k) => self
                                .font_options
                                .iter()
                                .find(|f| f.key == k)
                                .map_or(k.to_string(), |f| format!("{}（{}）", f.key, f.family)),
                        };
                        egui::ComboBox::from_id_salt("font")
                            .selected_text(current)
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut s.font, None, "跟随系统");
                                for f in &self.font_options {
                                    ui.selectable_value(
                                        &mut s.font,
                                        Some(f.key.clone()),
                                        format!("{}（{}）", f.key, f.family),
                                    );
                                }
                                if let Some(f) = &self.custom_font {
                                    ui.selectable_value(&mut s.font, Some(f.key.clone()), &f.family);
                                }
                            });
                        if self.fonts_rx.is_some() {
                            ui.label(RichText::new("正在查找系统里的中文字体…").weak());
                        }
                        if ui.button("使用字体文件…").on_hover_text("支持 .ttf / .otf / .ttc").clicked() {
                            pick_font = true;
                        }
                    }));
                    ui.end_row();

                    if let Some(book) = self.book.as_ref().filter(|b| !b.pdf && !is_epub(&b.path)) {
                        ui.label("文字编码");
                        ui.vertical(|ui| {
                            let mut chosen = book.encoding;
                            egui::ComboBox::from_id_salt("encoding")
                                .selected_text(book.encoding.label())
                                .width(220.0)
                                .show_ui(ui, |ui| {
                                    for e in Encoding::CHOICES {
                                        ui.selectable_value(&mut chosen, e, e.label());
                                    }
                                });
                            if chosen != book.encoding {
                                reopen = Some(chosen);
                            }
                            ui.label(RichText::new("如果正文是乱码，换一个编码试试").weak());
                        });
                        ui.end_row();
                    }

                    ui.label("净化正文");
                    ui.add_enabled_ui(!pdf, |ui| ui.vertical(|ui| {
                        ui.checkbox(&mut s.purify, "隐藏网站广告、求票，去掉重复贴了两遍的段落");
                        if s.purify {
                            ui.collapsing("自定义屏蔽词", |ui| {
                                ui.label(RichText::new("每行一个；包含它的整段都会隐藏").weak());
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.rules_edit)
                                        .desired_rows(3)
                                        .desired_width(220.0)
                                        .hint_text("例如：某某小说网"),
                                );
                                let rules: Vec<String> = self
                                    .rules_edit
                                    .lines()
                                    .map(|l| l.trim().to_string())
                                    .filter(|l| !l.is_empty())
                                    .collect();
                                if ui.add_enabled(rules != s.custom_rules, Button::new("应用")).clicked() {
                                    s.custom_rules = rules;
                                }
                            });
                        }
                    }));
                    ui.end_row();

                    ui.label("合并断行");
                    ui.add_enabled(!pdf, egui::Checkbox::new(&mut s.reflow, "修复按固定字数硬换行的文件（自动检测）"));
                    ui.end_row();

                    ui.label("繁简转换");
                    ui.add_enabled_ui(!pdf, |ui| {
                        egui::ComboBox::from_id_salt("zhconvert")
                            .selected_text(s.convert.label())
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for c in ZhConvert::ALL {
                                    ui.selectable_value(&mut s.convert, c, c.label());
                                }
                            });
                    });
                    ui.end_row();
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("🔊 朗读声音…").on_hover_text("选择朗读用的声音、语速").clicked() {
                        open_tts = true;
                    }
                    if ui.button("🌐 翻译设置…").on_hover_text("双语对照用系统翻译还是 AI").clicked() {
                        open_translate = true;
                    }
                });
                ui.collapsing("键盘快捷键", |ui| {
                    for (k, v) in [
                        ("空格 / PageDown", "向下翻一屏（到章末自动进入下一章）"),
                        ("Shift+空格 / PageUp", "向上翻一屏"),
                        ("← / →", "上一章 / 下一章（PDF：上一页 / 下一页）"),
                        ("↑ / ↓", "小幅滚动"),
                        ("拖动鼠标", "选中文字（可划线、写笔记、复制、从这里朗读）"),
                        ("空格（朗读时）", "暂停 / 继续朗读"),
                        ("Ctrl/⌘ + C", "复制选中的文字"),
                        ("Ctrl/⌘ + F", "全书搜索"),
                        ("Ctrl/⌘ + O", "打开文件"),
                        ("Ctrl/⌘ + 加号 / 减号", "放大 / 缩小字号（PDF：缩放页面）"),
                        ("F11", "全屏"),
                        ("Esc", "关闭面板 / 退出全屏"),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(k).strong());
                            ui.label(v);
                        });
                    }
                });
                ui.add_space(4.0);
                if ui.button("恢复默认设置").clicked() {
                    self.saved.settings = Settings::default();
                    self.rules_edit.clear();
                }
            });
        self.show_settings = open;
        if open_tts {
            self.show_tts_settings = true;
        }
        if open_translate {
            self.bi.show_window = true;
        }

        if pick_font
            && let Some(path) = rfd::FileDialog::new()
                .set_title("选择字体文件")
                .add_filter("字体", &["ttf", "otf", "ttc", "TTF", "OTF", "TTC"])
                .pick_file()
        {
            match fonts::load_file(&path) {
                Ok(f) => {
                    self.saved.settings.font = Some(f.key.clone());
                    self.custom_font = Some(f);
                    self.applied_font = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
        if let (Some(enc), Some(book)) = (reopen, &self.book) {
            let path = book.path.clone();
            self.sync_progress();
            self.open(ctx, path, Some(enc));
        }
    }

    fn tts_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_tts_settings;
        egui::Window::new("朗读声音")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -96.0])
            .show(ctx, |ui| self.tts_settings(ui, ctx));
        self.show_tts_settings = open;
    }

    fn tts_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut fetch = false;
        let mut trial: Option<&str> = None;
        let mut model_act = None;
        let src_before = self.tts_cfg.source;
        let mode = &mut self.saved.settings.aloud_mode;
        let cfg = &mut self.tts_cfg;
        egui::Grid::new("tts-grid").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
            ui.label("声音来源");
            egui::ComboBox::from_id_salt("tts-source")
                .selected_text(cfg.source.label())
                .width(240.0)
                .show_ui(ui, |ui| {
                    for s in Source::ALL {
                        ui.selectable_value(&mut cfg.source, s, s.label());
                    }
                });
            ui.end_row();

            let src = cfg.source;
            let d = src.defaults();
            let field = |ui: &mut egui::Ui, label: &str, v: &mut String, hint: &str, secret: bool| {
                ui.label(label);
                ui.add(egui::TextEdit::singleline(v).hint_text(hint).password(secret).desired_width(240.0));
                ui.end_row();
            };
            let c = cfg.get_mut(src);
            match src {
                Source::OpenAi => {
                    field(ui, "接口地址", &mut c.base, &d.base, false);
                    field(ui, "API Key", &mut c.key, "sk-…", true);
                    field(ui, "模型", &mut c.model, &d.model, false);
                }
                Source::Azure => {
                    field(ui, "地区", &mut c.region, &d.region, false);
                    field(ui, "Key", &mut c.key, "Azure 语音资源的密钥", true);
                }
                Source::MiniMax => {
                    field(ui, "接口地址", &mut c.base, "https://api.minimax.cn（海外用 api.minimax.io）", false);
                    field(ui, "API Key", &mut c.key, "", true);
                    field(ui, "模型", &mut c.model, &d.model, false);
                }
                Source::Volc => {
                    field(ui, "API Key", &mut c.key, "火山引擎控制台里的 API Key", true);
                    ui.label("资源 ID");
                    let cur = c.filled(src).resource;
                    egui::ComboBox::from_id_salt("tts-resource").selected_text(cur.clone()).width(240.0).show_ui(ui, |ui| {
                        for (id, label) in [("seed-tts-2.0", "seed-tts-2.0（豆包语音 2.0）"), ("seed-tts-1.0", "seed-tts-1.0（豆包语音 1.0）")] {
                            if ui.selectable_label(cur == id, label).clicked() {
                                c.resource = id.into();
                            }
                        }
                    });
                    ui.end_row();
                }
                Source::Local => {
                    ui.label("模型");
                    ui.vertical(|ui| {
                        let mb = |b: u64| b as f64 / 1_048_576.0;
                        if let Some(dl) = &self.model_dl {
                            let frac = if dl.total > 0 { dl.done as f32 / dl.total as f32 } else { 0.0 };
                            ui.add(egui::ProgressBar::new(frac).desired_width(240.0).text(format!("{:.0} / {:.0} MB", mb(dl.done), mb(dl.total))));
                            if ui.button("取消").clicked() {
                                model_act = Some(ModelAct::Cancel);
                            }
                        } else if tts::local::installed() {
                            ui.horizontal(|ui| {
                                ui.label("已下载");
                                if ui.button("删除").on_hover_text("删掉下载的模型，腾出空间；以后要用再下载").clicked() {
                                    model_act = Some(ModelAct::Remove);
                                }
                            });
                        } else if ui.button(format!("下载模型（{:.0} MB）", mb(tts::local::MODEL_BYTES))).clicked() {
                            model_act = Some(ModelAct::Download);
                        }
                        if let Some(m) = &self.model_msg {
                            ui.label(RichText::new(m).color(ui.visuals().warn_fg_color));
                        }
                    });
                    ui.end_row();
                }
                Source::System | Source::Edge => {}
            }

            ui.label("音色");
            ui.vertical(|ui| {
                let list = match &self.voice_list {
                    Some((s, l)) if *s == src => l.iter().filter(|v| !v.en).cloned().collect(),
                    _ => tts::providers::builtin_voices(src, c),
                };
                let current = c.filled(src).voice;
                let shown = list.iter().find(|v| v.id == current).map_or_else(
                    || if current.is_empty() { "系统默认".to_string() } else { current.clone() },
                    |v| v.name.clone(),
                );
                egui::ComboBox::from_id_salt("tts-voice").selected_text(shown).width(240.0).height(360.0).show_ui(ui, |ui| {
                    if src == Source::System && ui.selectable_label(c.voice.is_empty(), "系统默认").clicked() {
                        c.voice.clear();
                    }
                    for v in &list {
                        if ui.selectable_label(current == v.id, &v.name).on_hover_text(&v.id).clicked() {
                            c.voice = v.id.clone();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut c.voice).hint_text("或者直接填音色 ID").desired_width(170.0));
                    if matches!(src, Source::System | Source::Azure | Source::MiniMax) {
                        if self.voices_rx.is_some() {
                            ui.spinner();
                        } else if ui.button("获取列表").on_hover_text("从服务商拉取全部可用音色").clicked() {
                            fetch = true;
                        }
                    }
                });
                if let Some(m) = &self.voices_msg {
                    ui.label(RichText::new(m).color(ui.visuals().warn_fg_color));
                }
            });
            ui.end_row();

            // 英文句子用的音色：有英文音色列表的列英文的，没有的（AI 音色大多中英都能读）列同一批
            ui.label("英文音色");
            ui.vertical(|ui| {
                let fetched: Vec<tts::providers::Voice> = match &self.voice_list {
                    Some((s, l)) if *s == src => l.iter().filter(|v| v.en).cloned().collect(),
                    _ => Vec::new(),
                };
                let mut list = tts::providers::builtin_voices_en(src);
                for v in fetched {
                    if !list.iter().any(|x| x.id == v.id) {
                        list.push(v);
                    }
                }
                let same_list = list.is_empty() && src != Source::System;
                if same_list {
                    list = tts::providers::builtin_voices(src, c);
                }
                let current = c.filled(src).voice_en;
                let shown = list.iter().find(|v| v.id == current).map_or_else(
                    || if current.is_empty() { "系统默认".to_string() } else { current.clone() },
                    |v| v.name.clone(),
                );
                egui::ComboBox::from_id_salt("tts-voice-en").selected_text(shown).width(240.0).height(360.0).show_ui(ui, |ui| {
                    if same_list && ui.selectable_label(c.voice_en.is_empty(), "和上面的音色一样").clicked() {
                        c.voice_en.clear();
                    }
                    for v in &list {
                        if ui.selectable_label(current == v.id, &v.name).on_hover_text(&v.id).clicked() {
                            c.voice_en = v.id.clone();
                        }
                    }
                });
                ui.add(egui::TextEdit::singleline(&mut c.voice_en).hint_text("或者直接填音色 ID").desired_width(170.0));
                ui.label(RichText::new("读英文句子时用（英文书、只读英文、中英文都读）").weak());
            });
            ui.end_row();

            ui.label("语速");
            let mut sp = cfg.speed();
            if ui.add(egui::Slider::new(&mut sp, 0.5..=2.0).step_by(0.05).suffix("×")).changed() {
                cfg.speed = sp;
            }
            ui.end_row();

            if src != Source::System {
                ui.label("出错时");
                ui.checkbox(&mut cfg.fallback, "改用系统声音接着读");
                ui.end_row();
            }

            ui.label("朗读内容");
            ui.vertical(|ui| {
                for m in AloudMode::ALL {
                    ui.radio_value(mode, m, m.label());
                }
                ui.label(RichText::new(format!("{}（译文用双语对照的翻译）", mode.hint())).weak());
            });
            ui.end_row();

            ui.label("");
            ui.horizontal(|ui| {
                if ui.button("▶ 试听").clicked() {
                    trial = Some(TRIAL_TEXT);
                }
                if ui.button("▶ 试听英文").clicked() {
                    trial = Some(TRIAL_TEXT_EN);
                }
                if let Some(m) = &self.trial_msg {
                    ui.label(RichText::new(m).weak());
                }
            });
            ui.end_row();
        });
        let note = match self.tts_cfg.source {
            Source::System => "用电脑自带的朗读声音，不用联网。",
            Source::Local if !tts::local::installed() => "在这台电脑上用 AI 模型合成，免费，不用联网。要先下载模型（只要一次）；没下载时会改用系统声音朗读。",
            Source::Local => "在这台电脑上用 AI 模型（Pokka Mini）合成，免费，不用联网。中文只有一个女声。",
            s if s != Source::Edge && self.tts_cfg.get(s).key.trim().is_empty() => "还没填 Key：AI 声音要先到服务商那里开通并拿到 Key。没填时会改用系统声音朗读。",
            Source::Edge => "微软 Edge 浏览器的在线朗读，免费，需要联网；不是官方公开接口，偶尔可能用不了。",
            _ => "AI 声音按字数向服务商付费。Key 只保存在这台电脑上，只发给对应的服务商。",
        };
        ui.label(RichText::new(note).weak());

        let src = self.tts_cfg.source;
        if src != src_before {
            self.voices_msg = None;
            self.trial_msg = None;
        }
        // 系统声音的列表在本机，打开时自动读一次
        let have = self.voice_list.as_ref().is_some_and(|(s, _)| *s == src);
        if (fetch || (src == Source::System && !have && self.voices_msg.is_none())) && self.voices_rx.is_none() {
            self.fetch_voices(ctx, src);
        }
        if let Some(act) = model_act {
            self.model_action(ctx, act);
        }
        if let Some(text) = trial {
            self.flush_tts_cfg();
            self.trial(ctx, text);
        }
    }

    /// 选区工具条 / 划线菜单。
    fn popups(&mut self, ctx: &egui::Context) {
        let Some(menu) = self.menu else { return };
        let (pos, hid) = match menu {
            Menu::Selection(p) => (p, None),
            Menu::Highlight(id, p) => (p, Some(id)),
        };
        let current = hid.and_then(|id| self.notes.highlights.iter().find(|h| h.id == id));
        if hid.is_some() && current.is_none() {
            self.menu = None;
            return;
        }
        let (cur_color, has_note) = current.map_or((None, false), |h| (Some(h.color), !h.note.trim().is_empty()));
        let mut act = None;
        let shown = egui::Area::new(Id::unique("hl-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos + Vec2::new(0.0, 6.0))
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for c in HlColor::ALL {
                            let mut b = Button::new("").fill(c.solid()).min_size([22.0, 22.0].into()).corner_radius(11.0);
                            if cur_color == Some(c) {
                                b = b.stroke(Stroke::new(2.0, ui.visuals().strong_text_color()));
                            }
                            let tip = if hid.is_some() { format!("改成{}色", c.label()) } else { format!("{}色划线", c.label()) };
                            if ui.add(b).on_hover_text(tip).clicked() {
                                act = Some(MenuAct::Color(c));
                            }
                        }
                        ui.separator();
                        if ui.button(if has_note { "改笔记" } else { "写笔记" }).clicked() {
                            act = Some(MenuAct::Note);
                        }
                        if hid.is_none() {
                            if ui.button("复制").clicked() {
                                act = Some(MenuAct::Copy);
                            }
                        } else if ui.button("删除划线").clicked() {
                            act = Some(MenuAct::Delete);
                        }
                        if ui.button("🔊 从这里朗读").clicked() {
                            act = Some(MenuAct::Read);
                        }
                        if hid.is_none() && dict::available() && ui.button("📖 查词典").clicked() {
                            act = Some(MenuAct::Lookup);
                        }
                    });
                });
            });
        // 点菜单外面就关掉（点正文的情况由正文自己处理）
        let outside = ctx.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !shown.response.rect.contains(p))
        });
        let Some(act) = act else {
            if outside {
                self.menu = None;
            }
            return;
        };
        self.menu = None;
        match (act, hid) {
            (MenuAct::Color(c), None) => {
                self.add_highlight(c);
            }
            (MenuAct::Color(c), Some(id)) => {
                if let Some(h) = self.highlight_mut(id) {
                    h.color = c;
                    h.updated = state::now();
                }
                self.last_color = c;
                self.save_notes();
            }
            (MenuAct::Note, None) => {
                if let Some(quote) = self.selected_text() {
                    self.note_edit = Some(NoteEdit { id: None, quote, text: String::new(), focus: true });
                }
            }
            (MenuAct::Note, Some(id)) => {
                if let Some(h) = self.notes.highlights.iter().find(|h| h.id == id) {
                    self.note_edit = Some(NoteEdit { id: Some(id), quote: h.anchor.quote.clone(), text: h.note.clone(), focus: true });
                }
            }
            (MenuAct::Copy, _) => {
                if let Some(t) = self.copy_text() {
                    ctx.copy_text(t);
                }
                self.sel = None;
            }
            (MenuAct::Delete, Some(id)) => {
                self.notes.highlights.retain(|h| h.id != id);
                self.save_notes();
            }
            (MenuAct::Delete, None) => {}
            (MenuAct::Read, _) => {
                let (chapter, from) = match hid {
                    Some(id) => match self.notes.highlights.iter().find(|h| h.id == id) {
                        Some(h) => (h.anchor.chapter, Some(h.anchor.start)),
                        None => (self.chapter, None),
                    },
                    None => (self.sel_chapter, self.sel_range().map(|(a, _)| a)),
                };
                self.sel = None;
                self.start_aloud(ctx, chapter, from);
            }
            (MenuAct::Lookup, _) => {
                if let Some(t) = self.copy_text() {
                    let term: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                    self.dict = Some(DictPopup { pos, entry: dict::lookup(&term), term });
                }
            }
        }
    }

    /// 查词典的小窗。
    fn dict_popup(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.dict else { return };
        let mut close = false;
        let shown = egui::Area::new(Id::unique("dict-popup"))
            .order(egui::Order::Foreground)
            .fixed_pos(d.pos + Vec2::new(0.0, 14.0))
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).inner_margin(12.0).show(ui, |ui| {
                    ui.set_max_width(440.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&d.term).size(18.0).strong());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("×").on_hover_text("关闭（Esc）").clicked() {
                                close = true;
                            }
                        });
                    });
                    match &d.entry {
                        None => {
                            ui.label(RichText::new("词典里没有查到这个词。").weak());
                        }
                        Some(e) => {
                            egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
                                for (i, line) in e.lines.iter().enumerate() {
                                    if i == 0 {
                                        ui.label(RichText::new(line).strong());
                                    } else if line.starts_with('▸') {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.add_space(14.0);
                                            ui.label(RichText::new(line).weak());
                                        });
                                    } else {
                                        ui.label(line);
                                    }
                                }
                            });
                        }
                    }
                    ui.add_space(4.0);
                    if ui.small_button("在“词典”App 里打开").on_hover_text("看完整词条、换别的词典").clicked() {
                        let url: String = d
                            .term
                            .bytes()
                            .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") })
                            .collect();
                        let _ = std::process::Command::new("open").arg(format!("dict://{url}")).spawn();
                    }
                });
            });
        // 点小窗外面就关掉（点正文另一个词会直接换成新的词）
        let outside = ctx.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !shown.response.rect.contains(p))
        });
        if close || outside {
            self.dict = None;
        }
    }

    fn note_editor(&mut self, ctx: &egui::Context) {
        let Some(edit) = &mut self.note_edit else { return };
        let mut done: Option<bool> = None; // Some(true) 保存，Some(false) 取消
        let resp = egui::Modal::new(Id::unique("note-edit")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.heading(if edit.id.is_some() { "笔记" } else { "划线并写笔记" });
            ui.add_space(6.0);
            let mut quote: String = edit.quote.chars().take(120).collect();
            if edit.quote.chars().count() > 120 {
                quote.push('…');
            }
            ui.label(RichText::new(pdf::tidy(&quote.replace('\n', " "))).weak());
            ui.add_space(8.0);
            let r = ui.add(
                egui::TextEdit::multiline(&mut edit.text)
                    .desired_rows(6)
                    .desired_width(f32::INFINITY)
                    .hint_text("写下你的想法…"),
            );
            if edit.focus {
                r.request_focus();
                edit.focus = false;
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("保存").clicked() {
                    done = Some(true);
                }
                if ui.button("取消").clicked() {
                    done = Some(false);
                }
            });
        });
        if resp.should_close() && done.is_none() {
            done = Some(false);
        }
        let Some(save) = done else { return };
        let Some(edit) = self.note_edit.take() else { return };
        if !save {
            return;
        }
        let id = match edit.id {
            Some(id) => Some(id),
            None => self.add_highlight(self.last_color),
        };
        if let Some(h) = id.and_then(|id| self.highlight_mut(id)) {
            h.note = edit.text.trim().to_string();
            h.updated = state::now();
        }
        self.save_notes();
    }

    fn overlays(&mut self, ctx: &egui::Context) {
        self.import_dialog(ctx);
        if let Some(msg) = &self.error {
            let mut close = false;
            let resp = egui::Modal::new(Id::unique("error-modal")).show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.heading("出错了");
                ui.add_space(6.0);
                ui.label(msg);
                ui.add_space(10.0);
                if ui.button("知道了").clicked() {
                    close = true;
                }
            });
            if close || resp.should_close() {
                self.error = None;
            }
        }

        if let Some(path) = self.confirm_remove.clone() {
            let n = self
                .saved
                .record(&path)
                .map(|r| r.id.clone())
                .map_or(0, |id| notes::load(&id).highlights.len());
            let mut choice: Option<Option<bool>> = None; // Some(None) 取消
            let resp = egui::Modal::new(Id::unique("confirm-remove")).show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.heading("移出书架");
                ui.add_space(6.0);
                ui.label(format!("这本书有 {n} 条划线和笔记。移出书架后要保留它们吗？"));
                ui.label(RichText::new("保留的话，以后重新打开这本书，划线和笔记还在。").weak());
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("移出，保留笔记").clicked() {
                        choice = Some(Some(false));
                    }
                    if ui.button("移出，并删除笔记").clicked() {
                        choice = Some(Some(true));
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(None);
                    }
                });
            });
            if resp.should_close() && choice.is_none() {
                choice = Some(None);
            }
            if let Some(c) = choice {
                self.confirm_remove = None;
                if let Some(del) = c {
                    self.remove_book(&path, del);
                }
            }
        }

        if let Some(ask) = &mut self.ask_password {
            let mut done: Option<bool> = None; // Some(true) 打开，Some(false) 取消
            let resp = egui::Modal::new(Id::unique("pdf-password")).show(ctx, |ui| {
                ui.set_width(360.0);
                ui.heading("这个 PDF 有密码");
                ui.add_space(6.0);
                ui.label(file_name(&ask.path));
                if ask.wrong {
                    ui.colored_label(ui.visuals().error_fg_color, "密码不对，再试一次。");
                }
                ui.add_space(6.0);
                let r = ui.add(
                    egui::TextEdit::singleline(&mut ask.text)
                        .password(true)
                        .hint_text("输入打开密码")
                        .desired_width(f32::INFINITY),
                );
                if !r.has_focus() && !r.lost_focus() {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    done = Some(true);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("打开").clicked() {
                        done = Some(true);
                    }
                    if ui.button("取消").clicked() {
                        done = Some(false);
                    }
                });
                ui.label(RichText::new("密码不会被保存，每次打开都要输入。").weak().small());
            });
            if resp.should_close() && done.is_none() {
                done = Some(false);
            }
            if let Some(go) = done
                && let Some(ask) = self.ask_password.take()
                && go
            {
                self.open_with(ctx, ask.path, None, Some(ask.text));
            }
        }

        if let Some(loading) = &self.loading {
            egui::Modal::new(Id::unique("loading-modal")).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("正在打开 “{}” …", file_name(&loading.path)));
                });
            });
        }

        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("drop-overlay")));
            let rect = ctx.content_rect();
            painter.rect_filled(rect, 0.0, Color32::from_black_alpha(160));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "松开鼠标，打开这本书",
                FontId::proportional(28.0),
                Color32::WHITE,
            );
        }
    }
}

impl eframe::App for ReaderApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        self.bilingual_poll(&ctx);
        self.handle_keys(&ctx);

        self.toolbar(ui);
        if self.view == View::Read && self.book.is_some() {
            if self.pdf.is_some() {
                self.pdf_status_bar(ui);
            } else {
                self.status_bar(ui);
            }
            if self.aloud.is_some() {
                self.aloud_bar(ui);
            }
            if self.show_toc {
                self.toc_panel(ui);
            }
            if self.show_search {
                self.search_panel(ui);
            } else if self.show_notes {
                self.notes_panel(ui);
            }
            self.bilingual_banner(ui);
            self.reading(ui);
            self.popups(&ctx);
            self.dict_popup(&ctx);
        } else {
            self.shelf(ui);
        }
        self.settings_window(&ctx);
        self.tts_window(&ctx);
        self.translate_window(&ctx);
        self.note_editor(&ctx);
        self.overlays(&ctx);
        self.sync_progress();
        self.persist(false);
        if self.saved != self.written {
            // 只滚动了一点、然后不动了：稍后再刷一帧把进度写下去
            ctx.request_repaint_after(std::time::Duration::from_secs(2));
        }
    }

    fn on_exit(&mut self) {
        self.bi.flush();
        self.sync_progress();
        self.persist(true);
        self.flush_tts_cfg();
    }
}

/// 排一段。`reading` 是正在朗读的字节区间，加下划线和淡底色。
fn paragraph_job(
    text: &str,
    s: &Settings,
    width: f32,
    segs: &[(Range<usize>, Option<Color32>)],
    reading: Option<Range<usize>>,
) -> LayoutJob {
    let fmt = TextFormat {
        font_id: FontId::new(s.font_size, FontFamily::Name(READER_FAMILY.into())),
        color: s.theme.text(),
        line_height: Some(s.font_size * s.line_spacing),
        valign: Align::Center,
        ..Default::default()
    };
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    if s.indent {
        job.append("\u{3000}\u{3000}", 0.0, fmt.clone());
    }
    let accent = Color32::from_rgb(0xE0, 0x7A, 0x2E);
    let tint = if s.theme.dark() {
        Color32::from_rgba_unmultiplied(0xE0, 0x7A, 0x2E, 0x38)
    } else {
        Color32::from_rgba_unmultiplied(0xE0, 0x7A, 0x2E, 0x26)
    };
    for (r, bg) in segs {
        // 按朗读区间再切开
        let mut cuts = vec![r.start, r.end];
        if let Some(u) = &reading {
            for c in [u.start, u.end] {
                if r.start < c && c < r.end {
                    cuts.push(c);
                }
            }
        }
        cuts.sort_unstable();
        for w in cuts.windows(2) {
            let mut f = fmt.clone();
            if let Some(c) = bg {
                f.background = *c;
            }
            if reading.as_ref().is_some_and(|u| u.start <= w[0] && w[1] <= u.end) {
                f.underline = Stroke::new(2.0, accent);
                if bg.is_none() {
                    f.background = tint;
                }
            }
            job.append(&text[w[0]..w[1]], 0.0, f);
        }
    }
    job
}

/// 屏幕坐标 → 段内位置。指针在段与段之间时取上面那段。
fn hit(laid: &Laid, lens: &[usize], indent: usize, pos: Pos2) -> Option<TextPos> {
    let (first, _) = laid.first()?;
    if pos.y < first.top() {
        return Some(TextPos::default());
    }
    let i = laid.iter().rposition(|(r, _)| r.top() <= pos.y)?;
    let (r, g) = &laid[i];
    let c = g.cursor_from_pos(pos - r.min).index.0;
    Some(TextPos { para: i, ch: c.saturating_sub(indent).min(lens[i]) })
}

/// 段内位置 → 该处光标的屏幕矩形。
fn caret_rect(laid: &Laid, indent: usize, p: TextPos) -> Option<Rect> {
    let (r, g) = laid.get(p.para)?;
    Some(g.pos_from_cursor(egui::text::CCursor::new(p.ch + indent)).translate(r.min.to_vec2()))
}

fn pick_txt() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("选择 TXT 小说、EPUB 或 PDF")
        .add_filter("TXT / EPUB / PDF", &["txt", "TXT", "epub", "EPUB", "pdf", "PDF"])
        .pick_file()
}

fn is_pdf(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

//! 界面。

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui::{
    self, Align, Button, Color32, FontFamily, FontId, Id, Key, Layout, Modifiers, RichText, TextFormat,
    ViewportCommand, text::LayoutJob,
};

use crate::book::{Book, Encoding, Hit, LoadOptions, MAX_HITS};
use crate::clean::ZhConvert;
use crate::fonts::{self, FontOption, READER_FAMILY};
use crate::state::{self, Saved, Settings, Theme};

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
    Offset(f32),
    Para(usize),
}

struct Loading {
    path: PathBuf,
    opts: LoadOptions,
    rx: Receiver<Result<Book, String>>,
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

    // 当前章
    chapter: usize,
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

        let mut app = Self {
            saved,
            view: View::Shelf,
            book: None,
            loading: None,
            error: None,
            chapter: 0,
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
        let opts = self.load_options(&path, encoding);
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let (p, o) = (path.clone(), opts.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Book::open(&p, &o));
            ctx.request_repaint();
        });
        self.loading = Some(Loading { path, opts, rx });
    }

    fn pick_and_open(&mut self, ctx: &egui::Context) {
        if let Some(path) = pick_txt() {
            self.open(ctx, path, None);
        }
    }

    fn install_book(&mut self, book: Book, opts: LoadOptions) {
        let rec = self.saved.touch(&book.path, &book.title);
        rec.encoding = opts.encoding;
        self.loaded_opts = Some(opts);
        let last = book.chapters.len().saturating_sub(1);
        let (chapter, scroll) = if rec.chapter <= last {
            (rec.chapter, rec.scroll)
        } else {
            (0, 0.0)
        };
        self.book = Some(book);
        self.view = View::Read;
        self.hits.clear();
        self.search_query.clear();
        self.toc_filter.clear();
        self.go_to(chapter, Target::Offset(scroll));
    }

    fn go_to(&mut self, chapter: usize, target: Target) {
        let Some(book) = &self.book else { return };
        let chapter = chapter.min(book.chapters.len().saturating_sub(1));
        if chapter != self.chapter || self.paras.is_empty() {
            self.paras = book.paragraphs(chapter);
            self.content_h = 0.0;
        }
        self.chapter = chapter;
        self.jump_to_para = None;
        self.pending_scroll = match target {
            Target::Top => Some(0.0),
            Target::Bottom => Some(f32::MAX / 4.0), // ScrollArea 会自动截到最底
            Target::Offset(y) => Some(y),
            Target::Para(i) => {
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
        self.go_to(chapter, Target::Top);
        if let Some(i) = self.paras.iter().position(|r| r.contains(&pos)) {
            self.go_to(chapter, Target::Para(i));
        }
    }

    /// 把当前进度写进书架记录。
    fn sync_progress(&mut self) {
        let Some(book) = &self.book else { return };
        let within = if self.content_h > 0.0 {
            (self.scroll_y + self.viewport_h * 0.5) / self.content_h
        } else {
            0.0
        };
        let progress = book.progress(self.chapter, within);
        let title = book.chapters.get(self.chapter).map(|c| c.title.clone());
        if let Some(rec) = self.saved.record_mut(&book.path) {
            rec.chapter = self.chapter;
            rec.scroll = self.scroll_y;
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
                Ok(Ok(book)) => {
                    let opts = loading.opts.clone();
                    self.loading = None;
                    self.install_book(book, opts);
                }
                Ok(Err(e)) => {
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
            && let Some(path) = self.book.as_ref().map(|b| b.path.clone())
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
            self.focus_search = true;
        }
        if open {
            self.pick_and_open(ctx);
        }
        if bigger {
            self.saved.settings.font_size = (self.saved.settings.font_size + 1.0).min(48.0);
        }
        if smaller {
            self.saved.settings.font_size = (self.saved.settings.font_size - 1.0).max(12.0);
        }
        if full {
            self.set_fullscreen(ctx, !self.fullscreen);
        }
        if esc {
            if self.fullscreen {
                self.set_fullscreen(ctx, false);
            } else if self.show_settings {
                self.show_settings = false;
            } else if self.show_search {
                self.show_search = false;
            } else {
                self.show_toc = false;
            }
        }
        if typing || self.view != View::Read || self.book.is_none() {
            return;
        }
        let (right, left, pgdn, pgup, down, up, home, end) = ctx.input_mut(|i| {
            (
                i.consume_key(none, Key::ArrowRight),
                i.consume_key(none, Key::ArrowLeft),
                i.consume_key(none, Key::PageDown) || i.consume_key(none, Key::Space),
                i.consume_key(none, Key::PageUp) || i.consume_key(Modifiers::SHIFT, Key::Space),
                i.consume_key(none, Key::ArrowDown),
                i.consume_key(none, Key::ArrowUp),
                i.consume_key(none, Key::Home),
                i.consume_key(none, Key::End),
            )
        });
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
                if ui.button("📂 打开…").on_hover_text("打开一本 TXT 小说（Ctrl/⌘+O）").clicked() {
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

    fn toc_panel(&mut self, ui: &mut egui::Ui) {
        let Some(book) = &self.book else { return };
        let mut jump = None;
        egui::Panel::left("toc")
            .resizable(true)
            .default_size(280.0)
            .min_size(180.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.heading("目录");
                    ui.label(RichText::new(format!("共 {} 章", book.chapters.len())).weak());
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.toc_filter)
                        .hint_text("输入章节号或标题筛选")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(4.0);

                let filter = self.toc_filter.trim();
                let items: Vec<usize> = if filter.is_empty() {
                    (0..book.chapters.len()).collect()
                } else {
                    (0..book.chapters.len())
                        .filter(|&i| book.chapters[i].title.contains(filter))
                        .collect()
                };
                let row_h = ui.spacing().interact_size.y;
                let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if self.toc_scroll_pending && filter.is_empty() {
                    let step = row_h + ui.spacing().item_spacing.y;
                    area = area.vertical_scroll_offset((self.chapter as f32 * step - 200.0).max(0.0));
                    self.toc_scroll_pending = false;
                }
                area.show_rows(ui, row_h, items.len(), |ui, range| {
                    for &i in &items[range] {
                        let r = ui.add_sized(
                            [ui.available_width(), row_h],
                            Button::selectable(i == self.chapter, &book.chapters[i].title)
                                .truncate()
                                .right_text(""),
                        );
                        if r.clicked() {
                            jump = Some(i);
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

    fn reading(&mut self, ui: &mut egui::Ui) {
        let Some(book) = &self.book else { return };
        let settings = &self.saved.settings;
        let theme = settings.theme;
        let highlight = (self.show_search && !self.search_query.is_empty()).then_some(self.search_query.as_str());
        let jump = self.jump_to_para.take();
        let mut jump_y: Option<f32> = None;
        let pending = self.pending_scroll.take();
        let mut nav: Option<i32> = None;
        let mut toc = false;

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

                            for (i, r) in self.paras.iter().enumerate() {
                                let job = paragraph_job(&book.text[r.clone()], settings, col, highlight);
                                let galley = ui.painter().layout_job(job);
                                let resp = ui.add(egui::Label::new(galley));
                                if jump == Some(i) {
                                    jump_y = Some(resp.rect.top() - content_top);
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
        if let Some(y) = jump_y {
            // 把搜索命中的段落放在屏幕上方约 1/3 处
            self.pending_scroll = Some((y - self.viewport_h * 0.33).max(0.0));
            ui.ctx().request_repaint();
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
                        let open = Button::new(RichText::new("📂  打开 TXT 小说…").size(18.0))
                            .min_size([240.0, 46.0].into());
                        if ui.add(open).clicked() {
                            self.pick_and_open(&ctx);
                        }
                        ui.label(RichText::new("也可以直接把 .txt 文件拖进这个窗口").weak());
                        ui.add_space(20.0);

                        if self.saved.books.is_empty() {
                            ui.label("书架还是空的。打开一本小说后，这里会记住你读到哪里，下次接着读。");
                        }
                        for rec in &self.saved.books {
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
                                ui.label(RichText::new(format!("上次阅读：{}", state::ago(rec.last_read))).weak());
                                if !exists {
                                    ui.colored_label(
                                        Color32::from_rgb(0xC0, 0x39, 0x2B),
                                        format!("找不到文件了（可能被移动或删除）：{}", rec.path.display()),
                                    );
                                }
                                ui.horizontal(|ui| {
                                    if exists {
                                        if ui.button("继续阅读").clicked() {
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
                self.saved.books.retain(|b| b.path != path);
                if self.book.as_ref().is_some_and(|b| b.path == path) {
                    self.book = None;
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

    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        let mut reopen: Option<Encoding> = None;
        let mut pick_font = false;
        egui::Window::new("阅读设置")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::RIGHT_TOP, [-12.0, 48.0])
            .show(ctx, |ui| {
                let s = &mut self.saved.settings;
                egui::Grid::new("settings").num_columns(2).spacing([16.0, 12.0]).show(ui, |ui| {
                    ui.label("字号");
                    ui.horizontal(|ui| {
                        if ui.button("A-").clicked() {
                            s.font_size = (s.font_size - 1.0).max(12.0);
                        }
                        ui.add(egui::Slider::new(&mut s.font_size, 12.0..=48.0).step_by(1.0));
                        if ui.button("A+").clicked() {
                            s.font_size = (s.font_size + 1.0).min(48.0);
                        }
                    });
                    ui.end_row();

                    ui.label("行距");
                    ui.add(egui::Slider::new(&mut s.line_spacing, 1.2..=3.0).step_by(0.1));
                    ui.end_row();

                    ui.label("段落间距");
                    ui.add(egui::Slider::new(&mut s.para_spacing, 0.0..=2.0).step_by(0.1));
                    ui.end_row();

                    ui.label("版面宽度");
                    ui.add(egui::Slider::new(&mut s.max_width, 480.0..=1600.0).step_by(20.0).suffix(" px"));
                    ui.end_row();

                    ui.label("段首缩进");
                    ui.checkbox(&mut s.indent, "每段开头空两格");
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
                    ui.vertical(|ui| {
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
                    });
                    ui.end_row();

                    if let Some(book) = &self.book {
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
                    ui.vertical(|ui| {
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
                    });
                    ui.end_row();

                    ui.label("合并断行");
                    ui.checkbox(&mut s.reflow, "修复按固定字数硬换行的文件（自动检测）");
                    ui.end_row();

                    ui.label("繁简转换");
                    egui::ComboBox::from_id_salt("zhconvert")
                        .selected_text(s.convert.label())
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for c in ZhConvert::ALL {
                                ui.selectable_value(&mut s.convert, c, c.label());
                            }
                        });
                    ui.end_row();
                });

                ui.add_space(8.0);
                ui.collapsing("键盘快捷键", |ui| {
                    for (k, v) in [
                        ("空格 / PageDown", "向下翻一屏（到章末自动进入下一章）"),
                        ("Shift+空格 / PageUp", "向上翻一屏"),
                        ("← / →", "上一章 / 下一章"),
                        ("↑ / ↓", "小幅滚动"),
                        ("Ctrl/⌘ + F", "全书搜索"),
                        ("Ctrl/⌘ + O", "打开文件"),
                        ("Ctrl/⌘ + 加号 / 减号", "放大 / 缩小字号"),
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

    fn overlays(&mut self, ctx: &egui::Context) {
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
                "松开鼠标，打开这本小说",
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
        self.handle_keys(&ctx);

        self.toolbar(ui);
        if self.view == View::Read && self.book.is_some() {
            self.status_bar(ui);
            if self.show_toc {
                self.toc_panel(ui);
            }
            if self.show_search {
                self.search_panel(ui);
            }
            self.reading(ui);
        } else {
            self.shelf(ui);
        }
        self.settings_window(&ctx);
        self.overlays(&ctx);
        self.sync_progress();
        self.persist(false);
        if self.saved != self.written {
            // 只滚动了一点、然后不动了：稍后再刷一帧把进度写下去
            ctx.request_repaint_after(std::time::Duration::from_secs(2));
        }
    }

    fn on_exit(&mut self) {
        self.sync_progress();
        self.persist(true);
    }
}

fn paragraph_job(text: &str, s: &Settings, width: f32, highlight: Option<&str>) -> LayoutJob {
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
    match highlight {
        Some(q) if !q.is_empty() && text.contains(q) => {
            let mut hl = fmt.clone();
            hl.background = s.theme.highlight();
            let mut last = 0;
            for (i, m) in text.match_indices(q) {
                job.append(&text[last..i], 0.0, fmt.clone());
                job.append(m, 0.0, hl.clone());
                last = i + m.len();
            }
            job.append(&text[last..], 0.0, fmt);
        }
        _ => job.append(text, 0.0, fmt),
    }
    job
}

fn pick_txt() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("选择 TXT 小说")
        .add_filter("TXT 小说", &["txt", "TXT"])
        .pick_file()
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

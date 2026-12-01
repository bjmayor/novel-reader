//! PDF 的显示与交互：页面图片连续纵向排列；划线、选区、搜索、朗读都画成字符框上的半透明色块。
//!
//! 页 = 章、整页文字 = 第 0 段，所以选区和划线仍是 `TextPos { para: 0, ch: 字符序号 }`。

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use eframe::egui::{
    self, Align, Button, Color32, Id, Layout, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions,
    Vec2,
};
use pdfium_render::prelude::PdfDocument;

use super::{Menu, ReaderApp, Target};
use crate::notes::{self, TextPos};
use crate::pdf::{self, CharBox, Renderer, Reply, Req};

/// 页与页之间的空隙
const GAP: f32 = 16.0;
/// “适合宽度”时页面最宽多少（太宽的屏幕上整页铺满反而难读）
const FIT_MAX: f32 = 900.0;
/// 纹理最宽多少像素
const MAX_TEX: u32 = 4096;

pub(super) enum Jump {
    /// 页内比例（0 = 页顶）
    Frac(f32),
    /// 页底对齐屏幕底
    Bottom,
    /// 某个字放到屏幕上方约 1/3 处
    Char(usize),
}

struct Tex {
    width: u32,
    invert: bool,
    handle: TextureHandle,
}

pub(super) struct PdfView {
    pub info: pdf::Info,
    renderer: Renderer,
    textures: HashMap<usize, Tex>,
    /// 已经请求、还没回来的渲染：页 → (宽, 反色)
    requested: HashMap<usize, (u32, bool)>,
    boxes: HashMap<usize, Arc<Vec<Option<CharBox>>>>,
    boxes_requested: HashSet<usize>,
    failed: HashMap<usize, String>,
    pub jump: Option<(usize, Jump)>,
    /// 屏幕上能看到的页
    pub visible: Range<usize>,
    sent_visible: Range<usize>,
    /// 屏幕顶部在哪一页、页内比例（存进度用）
    pub top: (usize, f32),
    last_scale: f32,
}

impl PdfView {
    pub fn new(ctx: &egui::Context, info: pdf::Info, doc: PdfDocument<'static>) -> Self {
        let c = ctx.clone();
        Self {
            info,
            renderer: Renderer::spawn(doc, move || c.request_repaint()),
            textures: HashMap::new(),
            requested: HashMap::new(),
            boxes: HashMap::new(),
            boxes_requested: HashSet::new(),
            failed: HashMap::new(),
            jump: None,
            visible: 0..1,
            sent_visible: 0..0,
            top: (0, 0.0),
            last_scale: 0.0,
        }
    }

    /// 排过一次版了（屏幕顶部位置可信）
    pub fn last_scale_known(&self) -> bool {
        self.last_scale > 0.0
    }

    pub fn boxes(&self, page: usize) -> Option<&Arc<Vec<Option<CharBox>>>> {
        self.boxes.get(&page)
    }

    pub fn want_boxes(&mut self, page: usize) {
        if !self.boxes.contains_key(&page) && self.boxes_requested.insert(page) {
            self.renderer.send(Req::Boxes { page });
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        for r in self.renderer.rx.try_iter() {
            match r {
                Reply::Image { page, width, invert, image } => {
                    if self.requested.get(&page) == Some(&(width, invert)) {
                        self.requested.remove(&page);
                    }
                    let handle = ctx.load_texture(format!("pdf-page-{page}"), image, TextureOptions::LINEAR);
                    self.textures.insert(page, Tex { width, invert, handle });
                    self.failed.remove(&page);
                }
                Reply::Boxes { page, boxes } => {
                    self.boxes.insert(page, Arc::new(boxes));
                }
                Reply::Failed { page, msg } => {
                    self.requested.remove(&page);
                    self.failed.insert(page, msg);
                }
            }
        }
    }

    /// 屏幕顶部开始朗读的位置：(页, 页内从哪个字起)。
    pub fn reading_start(&self, book: &crate::book::Book) -> (usize, Option<TextPos>) {
        let (page, frac) = self.top;
        if frac < 0.03 {
            return (page, None);
        }
        let Some(boxes) = self.boxes(page) else { return (page, None) };
        match boxes.iter().position(|b| b.is_some_and(|b| b.top() >= frac - 0.005)) {
            Some(i) => (page, Some(TextPos { para: 0, ch: i })),
            // 这页能看到的部分已经没有字了：从下一页读
            None if page + 1 < book.chapters.len() => (page + 1, None),
            None => (page, None),
        }
    }
}

/// 页面排版：每页在内容里的位置。
struct Pages {
    scale: f32,
    tops: Vec<f32>,
    sizes: Vec<Vec2>,
    width: f32,
    height: f32,
}

impl Pages {
    fn new(info: &pdf::Info, avail: f32, zoom: f32) -> Self {
        let widest = info.sizes.iter().map(|s| s[0]).fold(1.0, f32::max);
        let margin = 24.0_f32.min(avail * 0.04);
        let fit = (avail - margin * 2.0).clamp(120.0, FIT_MAX);
        let scale = fit * zoom / widest;
        let mut tops = Vec::with_capacity(info.sizes.len());
        let mut sizes = Vec::with_capacity(info.sizes.len());
        let mut y = GAP;
        for s in &info.sizes {
            tops.push(y);
            let size = Vec2::new(s[0], s[1]) * scale;
            sizes.push(size);
            y += size.y + GAP;
        }
        Self { scale, tops, sizes, width: avail.max(widest * scale + margin * 2.0), height: y + GAP * 2.0 }
    }

    /// 内容坐标 y 落在哪一页（页间空隙算上一页）。
    fn page_at(&self, y: f32) -> usize {
        self.tops.partition_point(|&t| t <= y).saturating_sub(1)
    }

    fn rect(&self, page: usize, origin: Pos2) -> Rect {
        let s = self.sizes[page];
        Rect::from_min_size(origin + Vec2::new(((self.width - s.x) / 2.0).max(0.0), self.tops[page]), s)
    }
}

fn tint(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// 归一化的字框 → 屏幕矩形。
fn on_page(page: Rect, r: Rect) -> Rect {
    Rect::from_min_max(
        page.min + Vec2::new(r.min.x * page.width(), r.min.y * page.height()),
        page.min + Vec2::new(r.max.x * page.width(), r.max.y * page.height()),
    )
}

impl ReaderApp {
    pub(super) fn pdf_reading(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let sel = self.sel_range().map(|r| (self.sel_chapter, r));
        let (Some(book), Some(view)) = (&self.book, &mut self.pdf) else { return };
        view.poll(&ctx);
        let settings = &self.saved.settings;
        let theme = settings.theme;
        let dark = theme.dark();
        let invert = dark && settings.pdf_invert;
        let page_bg = if invert { Color32::from_rgb(0x1C, 0x1C, 0x1C) } else { Color32::WHITE };
        let desk = if dark { Color32::from_rgb(0x12, 0x12, 0x14) } else { theme.background().gamma_multiply(0.92) };
        let n = view.info.sizes.len();
        let query = (self.show_search && !self.search_query.is_empty()).then(|| self.search_query.clone());
        let aloud = self
            .aloud
            .as_ref()
            .and_then(|a| a.sentences.get(a.cur).map(|s| (a.chapter, s.start..s.end)));
        let mut follow = self.aloud_follow && aloud.is_some() && !self.selecting && self.menu.is_none();
        let old_scroll = self.scroll_y;
        let viewport_h = self.viewport_h;

        let mut sel_update: Option<Option<(TextPos, TextPos)>> = None;
        let mut sel_page: Option<usize> = None;
        let mut selecting_update: Option<bool> = None;
        let mut menu_update: Option<Option<Menu>> = None;
        let mut autoscroll: Option<f32> = None;
        let mut follow_y: Option<f32> = None;
        let mut current: Option<usize> = None;

        let out = egui::CentralPanel::default().frame(egui::Frame::NONE.fill(desk)).show(ui, |ui| {
            let pages = Pages::new(&view.info, ui.available_width(), settings.pdf_zoom);
            // 缩放或窗口宽度变了：保持屏幕顶上还是原来那个位置
            if view.last_scale > 0.0 && (pages.scale - view.last_scale).abs() > 1e-4 && view.jump.is_none() {
                view.jump = Some((view.top.0, Jump::Frac(view.top.1)));
            }
            view.last_scale = pages.scale;

            let mut offset = self.pending_scroll.take();
            if let Some((p, j)) = view.jump.take() {
                let p = p.min(n - 1);
                let (top, h) = (pages.tops[p], pages.sizes[p].y);
                offset = Some(match j {
                    Jump::Frac(f) => top + f * h,
                    Jump::Bottom => top + h - viewport_h + GAP,
                    Jump::Char(c) => match view.boxes(p) {
                        Some(b) => match b.get(c..).and_then(|s| s.iter().flatten().next()) {
                            Some(r) => top + r.top() * h - viewport_h * 0.33,
                            None => top - GAP / 2.0,
                        },
                        None => {
                            // 字框还没取到：先到页顶，等框到了再精确定位
                            view.want_boxes(p);
                            view.jump = Some((p, Jump::Char(c)));
                            top - GAP / 2.0
                        }
                    },
                });
            }

            let mut area = egui::ScrollArea::both().id_salt("pdf").auto_shrink([false, false]);
            if let Some(y) = offset {
                area = area.vertical_scroll_offset(y.max(0.0));
            }
            area.show_viewport(ui, |ui, vp| {
                ui.set_min_size(Vec2::new(pages.width, pages.height));
                let origin = ui.max_rect().min;
                let painter = ui.painter().clone();
                let first = pages.page_at(vp.top());
                let last = pages.page_at(vp.bottom()).max(first);
                view.visible = first..last + 1;
                current = Some(pages.page_at(vp.top() + vp.height() * 0.3));
                let top_page = pages.page_at(vp.top());
                view.top = (top_page, ((vp.top() - pages.tops[top_page]) / pages.sizes[top_page].y).clamp(0.0, 1.0));

                // 屏幕前后各预备一页
                let keep = first.saturating_sub(1)..(last + 2).min(n);
                if keep != view.sent_visible {
                    view.renderer.send(Req::Visible(keep.clone()));
                    view.sent_visible = keep.clone();
                    view.requested.retain(|p, _| keep.contains(p));
                }
                let ppp = ui.ctx().pixels_per_point();
                for p in keep.clone() {
                    let want = ((pages.sizes[p].x * ppp).round() as u32).clamp(16, MAX_TEX);
                    let fresh = view.textures.get(&p).is_some_and(|t| t.invert == invert && t.width.abs_diff(want) <= want / 50);
                    if !fresh && !view.failed.contains_key(&p) && view.requested.get(&p) != Some(&(want, invert)) {
                        view.renderer.send(Req::Render { page: p, width: want, invert });
                        view.requested.insert(p, (want, invert));
                    }
                }
                view.textures.retain(|p, _| *p + 3 >= first && *p <= last + 3);

                let has_text = |p: usize| !book.chapters[p].body.is_empty();
                for p in view.visible.clone() {
                    if has_text(p) {
                        view.want_boxes(p);
                    }
                }
                if let Some((p, _)) = &aloud
                    && has_text(*p)
                {
                    view.want_boxes(*p);
                }

                // 页面
                for p in view.visible.clone() {
                    let rect = pages.rect(p, origin);
                    painter.rect_filled(rect.translate(Vec2::new(0.0, 2.0)), 2.0, Color32::from_black_alpha(40));
                    painter.rect_filled(rect, 0.0, page_bg);
                    if let Some(t) = view.textures.get(&p) {
                        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                        painter.image(t.handle.id(), rect, uv, Color32::WHITE);
                    } else {
                        let msg = match view.failed.get(&p) {
                            Some(e) => format!("第 {} 页显示不出来：{e}", p + 1),
                            None => format!("第 {} 页加载中…", p + 1),
                        };
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            msg,
                            egui::FontId::proportional(15.0),
                            Color32::GRAY,
                        );
                    }

                    let Some(boxes) = view.boxes(p).cloned() else { continue };
                    let text = &book.text[book.chapters[p].body.clone()];
                    let len = boxes.len();
                    let fill = |r: Range<usize>, c: Color32| {
                        for l in pdf::line_rects(&boxes, r) {
                            painter.rect_filled(on_page(rect, l), 1.0, c);
                        }
                    };
                    if let Some(q) = &query {
                        for b in pdf::find_loose(text, q) {
                            let s = text[..b.start].chars().count();
                            let e = s + text[b.clone()].chars().count();
                            fill(s..e, tint(Color32::from_rgb(0xFF, 0xB0, 0x20), 110));
                        }
                    }
                    for (r, c, _) in notes::para_spans(&self.notes.highlights, p, 0, len) {
                        fill(r, tint(c.solid(), if invert { 120 } else { 90 }));
                    }
                    if let Some((sp, (a, b))) = sel
                        && sp == p
                    {
                        fill(a.ch..b.ch, tint(Color32::from_rgb(0x3A, 0x8E, 0xE6), 90));
                    }
                    if let Some((ap, r)) = &aloud
                        && *ap == p
                    {
                        for l in pdf::line_rects(&boxes, r.clone()) {
                            let l = on_page(rect, l);
                            painter.rect_filled(l, 1.0, tint(Color32::from_rgb(0xE0, 0x7A, 0x2E), 45));
                            painter.hline(l.x_range(), l.bottom() + 1.0, Stroke::new(2.0, Color32::from_rgb(0xE0, 0x7A, 0x2E)));
                        }
                    }
                    // 有笔记的划线：末尾画个小圆点
                    for h in self.notes.highlights.iter().filter(|h| !h.lost && h.anchor.chapter == p && !h.note.trim().is_empty()) {
                        if let Some(l) = pdf::line_rects(&boxes, h.anchor.start.ch..h.anchor.end.ch).last() {
                            let l = on_page(rect, *l);
                            painter.circle_filled(Pos2::new(l.right() + 3.0, l.top() + 2.0), 3.5, h.color.solid());
                        }
                    }
                }

                // 选字 / 点击划线
                let resp = ui
                    .interact(vp.translate(origin.to_vec2()), Id::unique("pdf-pages"), Sense::click_and_drag())
                    .on_hover_cursor(egui::CursorIcon::Text);
                let locate = |pos: Pos2| {
                    let p = pages.page_at(pos.y - origin.y).min(n - 1);
                    let rect = pages.rect(p, origin);
                    let norm = Pos2::new((pos.x - rect.left()) / rect.width(), (pos.y - rect.top()) / rect.height());
                    (p, norm, rect)
                };
                let char_at = |p: usize, norm: Pos2| view.boxes(p).and_then(|b| pdf::nearest_char(b, norm));
                let highlight_at = |pos: Pos2, with_note: bool| {
                    let (p, _, rect) = locate(pos);
                    let boxes = view.boxes(p)?;
                    self.notes
                        .highlights
                        .iter()
                        .rev()
                        .filter(|h| !h.lost && h.anchor.chapter == p && (!with_note || !h.note.trim().is_empty()))
                        .find(|h| {
                            pdf::line_rects(boxes, h.anchor.start.ch..h.anchor.end.ch)
                                .iter()
                                .any(|l| on_page(rect, *l).expand(2.0).contains(pos))
                        })
                        .map(|h| h.id)
                };
                if resp.drag_started() {
                    if let Some(pos) = ui.input(|i| i.pointer.press_origin()) {
                        let (p, norm, _) = locate(pos);
                        if let Some(c) = char_at(p, norm) {
                            let t = TextPos { para: 0, ch: c };
                            sel_update = Some(Some((t, t)));
                            sel_page = Some(p);
                            selecting_update = Some(true);
                            menu_update = Some(None);
                        }
                    }
                } else if resp.dragged()
                    && self.selecting
                    && let Some(pos) = resp.interact_pointer_pos()
                    && let Some((a, _)) = self.sel
                {
                    let (p, norm, _) = locate(pos);
                    let sp = self.sel_chapter;
                    let len = view.boxes(sp).map_or(0, |b| b.len());
                    // 选区只在一页里：拖到别的页就停在本页开头/末尾
                    let c = match p.cmp(&sp) {
                        std::cmp::Ordering::Greater => Some(len),
                        std::cmp::Ordering::Less => Some(0),
                        std::cmp::Ordering::Equal => char_at(p, norm),
                    };
                    if let Some(c) = c {
                        sel_update = Some(Some((a, TextPos { para: 0, ch: c })));
                    }
                    let clip = ui.clip_rect();
                    if pos.y > clip.bottom() - 30.0 {
                        autoscroll = Some(14.0);
                    } else if pos.y < clip.top() + 30.0 {
                        autoscroll = Some(-14.0);
                    }
                }
                if resp.drag_stopped() {
                    selecting_update = Some(false);
                    match sel_update.flatten().or(self.sel) {
                        Some((a, b)) if a != b => {
                            let sp = sel_page.unwrap_or(self.sel_chapter);
                            let rect = pages.rect(sp, origin);
                            let pos = view
                                .boxes(sp)
                                .and_then(|bx| pdf::line_rects(bx, a.ch.min(b.ch)..a.ch.max(b.ch)).last().copied())
                                .map_or(rect.center(), |l| on_page(rect, l).left_bottom());
                            menu_update = Some(Some(Menu::Selection(pos)));
                        }
                        _ => sel_update = Some(None),
                    }
                }
                if resp.clicked() {
                    sel_update = Some(None);
                    menu_update =
                        Some(resp.interact_pointer_pos().and_then(|pos| highlight_at(pos, false).map(|id| Menu::Highlight(id, pos))));
                }
                if !self.selecting
                    && let Some(pos) = resp.hover_pos()
                    && let Some(id) = highlight_at(pos, true)
                    && let Some(h) = self.notes.highlights.iter().find(|h| h.id == id)
                {
                    let note = h.note.trim().to_string();
                    resp.on_hover_ui_at_pointer(|ui| {
                        ui.set_max_width(320.0);
                        ui.label(note);
                    });
                }

                // 朗读：正在读的句子不在屏幕上就滚过去（只在用户还跟着朗读的那页看时）
                if follow
                    && let Some((ap, r)) = &aloud
                    && (view.visible.contains(ap) || (*ap > 0 && view.visible.contains(&(ap - 1))))
                {
                    if let Some(boxes) = view.boxes(*ap) {
                        let lines = pdf::line_rects(boxes, r.clone());
                        if let (Some(f), Some(l)) = (lines.first(), lines.last()) {
                            let (top, h) = (pages.tops[*ap], pages.sizes[*ap].y);
                            let (y0, y1) = (top + f.top() * h, top + l.bottom() * h);
                            if y0 < vp.top() + 4.0 || y1 > vp.bottom() - 40.0 {
                                follow_y = Some(y0 - vp.height() * 0.25);
                            }
                        }
                    } else if has_text(*ap) {
                        follow = false; // 字框还没到：下一帧再看
                    }
                }
            })
        });
        let area = out.inner;
        self.scroll_y = area.state.clamped_offset().y;
        self.viewport_h = area.inner_rect.height();
        self.content_h = area.content_size.y;

        if let Some(s) = sel_update {
            self.sel = s;
        }
        if let Some(p) = sel_page {
            self.sel_chapter = p;
        }
        if let Some(s) = selecting_update {
            self.selecting = s;
        }
        if let Some(m) = menu_update {
            self.menu = m;
        } else if (self.scroll_y - old_scroll).abs() > 1.0 {
            self.menu = None;
        }
        if let Some(d) = autoscroll {
            let max = (self.content_h - self.viewport_h).max(0.0);
            self.pending_scroll = Some((self.scroll_y + d).clamp(0.0, max));
            ctx.request_repaint();
        }
        if follow {
            self.aloud_follow = false;
            if let Some(y) = follow_y {
                self.pending_scroll = Some(y.max(0.0));
                ctx.request_repaint();
            }
        }
        if self.pdf.as_ref().is_some_and(|v| v.jump.is_some()) {
            ctx.request_repaint();
        }
        if let Some(p) = current
            && p != self.chapter
            && let Some(book) = &self.book
        {
            self.chapter = p;
            self.paras = book.paragraphs(p);
        }
    }

    /// PDF 的状态栏：翻页、页码、缩放。
    pub(super) fn pdf_status_bar(&mut self, ui: &mut egui::Ui) {
        let (Some(book), Some(view)) = (&self.book, &self.pdf) else { return };
        let total = book.chapters.len();
        let title = book.chapters.get(self.chapter).map(|c| c.title.clone()).unwrap_or_default();
        let pct = book.progress(view.top.0, view.top.1) * 100.0;
        let scanned = !view.info.has_text;
        let mut zoom = self.saved.settings.pdf_zoom;
        let mut go: Option<bool> = None;
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(self.chapter > 0, Button::new("← 上一页")).clicked() {
                    go = Some(false);
                }
                ui.separator();
                if ui.button("－").on_hover_text("缩小（Ctrl/⌘ + 减号）").clicked() {
                    zoom = zoom_step(zoom, -1);
                }
                ui.label(format!("{:.0}%", zoom * 100.0));
                if ui.button("＋").on_hover_text("放大（Ctrl/⌘ + 加号）").clicked() {
                    zoom = zoom_step(zoom, 1);
                }
                if ui.add_enabled((zoom - 1.0).abs() > 1e-3, Button::new("适合宽度")).clicked() {
                    zoom = 1.0;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(self.chapter + 1 < total, Button::new("下一页 →")).clicked() {
                        go = Some(true);
                    }
                    ui.label(RichText::new(format!("共 {total} 页 · 全书 {pct:.1}%")).weak());
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if scanned {
                            ui.label(RichText::new("扫描版：只有图片，不能选字、搜索、朗读").weak())
                                .on_hover_text("这个 PDF 里没有文字，只有页面图片");
                        }
                        ui.add(egui::Label::new(title).truncate());
                    });
                });
            });
            ui.add_space(1.0);
        });
        self.saved.settings.pdf_zoom = zoom;
        match go {
            Some(true) => self.next_chapter(),
            Some(false) => self.prev_chapter(Target::Top),
            None => {}
        }
    }
}

/// 缩放一档：10% 一档，50%–400%。
pub(super) fn zoom_step(z: f32, dir: i32) -> f32 {
    let steps = (z * 10.0).round() as i32 + dir;
    (steps as f32 / 10.0).clamp(0.5, 4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_layout_and_lookup() {
        let info = pdf::Info { sizes: vec![[600.0, 800.0], [600.0, 800.0], [300.0, 400.0]], ..Default::default() };
        let p = Pages::new(&info, 1000.0, 1.0);
        // 适合宽度：最宽 900，最宽的页 600 点 → 1.5 倍
        assert!((p.scale - 1.5).abs() < 1e-4);
        assert_eq!(p.tops[0], GAP);
        assert_eq!(p.tops[1], GAP * 2.0 + 1200.0);
        assert_eq!(p.page_at(0.0), 0);
        assert_eq!(p.page_at(GAP + 1199.0), 0);
        assert_eq!(p.page_at(GAP + 1205.0), 0, "空隙算上一页");
        assert_eq!(p.page_at(p.tops[2] + 1.0), 2);
        assert_eq!(p.page_at(1e9), 2);
        // 窄页居中
        let r = p.rect(2, Pos2::ZERO);
        assert!((r.center().x - 500.0).abs() < 1e-3);
        // 放大后比窗口宽：内容变宽（可左右滚动）
        let big = Pages::new(&info, 1000.0, 2.0);
        assert!(big.width > 1000.0);
    }

    #[test]
    fn zoom_steps_are_clamped() {
        assert!((zoom_step(1.0, 1) - 1.1).abs() < 1e-6);
        assert!((zoom_step(0.5, -1) - 0.5).abs() < 1e-6);
        assert!((zoom_step(4.0, 1) - 4.0).abs() < 1e-6);
    }
}

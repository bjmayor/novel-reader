//! 双语对照的界面部分：按屏幕位置分批请求翻译、出错提示、翻译设置窗口。
//! 段落下面画译文的代码在 `reading()` 里（见 `ReaderApp::translation_for`）。

use std::collections::HashSet;
use std::ops::Range;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Button, Color32, RichText};

use super::{AloudStatus, ReaderApp};
use crate::translate::{self, Cache, Engine, Job, TrError, TranslateConfig, Translator};
use crate::tts;

/// 一次最多翻几段 / 多少字节。
const BATCH_PARAS: usize = 16;
const BATCH_BYTES: usize = 4000;
/// 从屏幕顶上那段往下，提前翻多少段。
const LOOKAHEAD: usize = 30;
/// 用来“试一下”的句子。
const SAMPLE: &str = "It was the best of times, it was the worst of times.";

pub(super) struct Bilingual {
    pub cfg: TranslateConfig,
    cfg_written: TranslateConfig,
    translator: Option<Translator>,
    cache: Cache,
    /// 翻不出来的段落（本次运行不再重试）
    failed: HashSet<String>,
    /// 正在翻的任务：(编号, 各段的缓存键)
    in_flight: Option<(u64, Vec<String>)>,
    next_id: u64,
    pub error: Option<TrError>,
    pub show_window: bool,
    saved_at: Instant,
    /// “试一下”：(任务编号, 结果)
    trial: Option<(u64, Option<String>)>,
    /// 正在下载语言包（窗口关掉时收到结果）
    downloading: Option<mpsc::Receiver<bool>>,
}

impl Bilingual {
    pub fn new() -> Self {
        let cfg = translate::load();
        Self {
            cfg_written: cfg.clone(),
            cfg,
            translator: None,
            cache: Cache::default(),
            failed: HashSet::new(),
            in_flight: None,
            next_id: 1,
            error: None,
            show_window: false,
            saved_at: Instant::now(),
            trial: None,
            downloading: None,
        }
    }

    fn translator(&mut self, ctx: &egui::Context) -> &Translator {
        self.translator.get_or_insert_with(|| {
            let ctx = ctx.clone();
            Translator::spawn(move || ctx.request_repaint())
        })
    }

    fn pending(&self, key: &str) -> bool {
        self.in_flight.as_ref().is_some_and(|(_, keys)| keys.iter().any(|k| k == key))
    }

    /// 后台打开下载语言包的窗口。
    fn start_download(&mut self, ctx: &egui::Context) {
        if self.downloading.is_some() {
            return;
        }
        let extra = match &self.error {
            Some(TrError::NotInstalled(p)) => p.clone(),
            _ => None,
        };
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(translate::download_packs(extra.as_deref()));
            ctx.request_repaint();
        });
        self.downloading = Some(rx);
    }

    /// 设置改了：之前的错误和失败记录都作废。
    pub fn reset(&mut self) {
        self.error = None;
        self.failed.clear();
    }

    pub fn flush(&mut self) {
        self.cache.save();
        if self.cfg != self.cfg_written {
            if let Err(e) = translate::store(&self.cfg) {
                eprintln!("保存翻译设置失败：{e}");
            }
            self.cfg_written = self.cfg.clone();
        }
    }
}

/// 某段的译文状态。
pub(super) enum Shown<'a> {
    Text(&'a str),
    Pending,
    Nothing,
}

impl ReaderApp {
    pub(super) fn bilingual_on(&self) -> bool {
        self.saved.settings.bilingual && self.book.as_ref().is_some_and(|b| !b.pdf)
    }

    /// 只读英文：要翻成英文的段落在哪一章、从第几段起（正在读的或等着读的）。
    fn english_aloud_need(&self) -> Option<(usize, usize, bool)> {
        let a = self.aloud.as_ref().filter(|a| a.english)?;
        let waiting = matches!(a.status, AloudStatus::Translating(..));
        let para = match a.sentences.get(a.cur) {
            Some(s) if s.para != tts::TITLE => s.para,
            Some(_) => 0,
            None => a.from.map_or(0, |p| p.para),
        };
        Some((a.chapter, para, waiting))
    }

    /// 只读英文：某章要读的句子。还有没翻好的段落时返回 Err((已翻好, 一共要翻))，见 [`english_plan`]。
    pub(super) fn english_sentences(&self, chapter: usize, from_para: usize) -> Result<Vec<tts::Sentence>, (usize, usize)> {
        let Some(book) = &self.book else { return Ok(Vec::new()) };
        let Some(ch) = book.chapters.get(chapter) else { return Ok(Vec::new()) };
        let tag = self.bi.cfg.tag();
        let paras: Vec<&str> = book.paragraphs(chapter).into_iter().map(|r| &book.text[r]).collect();
        english_plan(&ch.title, &paras, from_para, |text| {
            let k = translate::key(&tag, "en", text);
            match self.bi.cache.get(&k) {
                Some(t) => Tr::Done(t),
                None if self.bi.failed.contains(&k) => Tr::Failed,
                None => Tr::Missing,
            }
        })
    }

    /// `tag` 是 `cfg.tag()`（循环外先算好）。
    pub(super) fn translation_for(&self, tag: &str, text: &str) -> Shown<'_> {
        let Some(target) = translate::target_for(text) else { return Shown::Nothing };
        let k = translate::key(tag, target, text);
        match self.bi.cache.get(&k) {
            Some(t) if t.trim() != text.trim() => Shown::Text(t),
            Some(_) => Shown::Nothing,
            None if self.bi.pending(&k) => Shown::Pending,
            None => Shown::Nothing,
        }
    }

    /// 每帧：收结果、发下一批、定期存缓存。
    pub(super) fn bilingual_poll(&mut self, ctx: &egui::Context) {
        // 收结果
        if let Some(t) = &self.bi.translator {
            while let Ok(done) = t.rx.try_recv() {
                if self.bi.trial.as_ref().is_some_and(|(id, _)| *id == done.id) {
                    let msg = match done.result {
                        Ok(v) => v.into_iter().next().flatten().map_or("（没有译文）".to_string(), |t| format!("✅ {t}")),
                        Err(e) => format!("❌ {}", e.message()),
                    };
                    self.bi.trial = Some((done.id, Some(msg)));
                    continue;
                }
                let Some((id, keys)) = self.bi.in_flight.take() else { continue };
                if id != done.id {
                    self.bi.in_flight = Some((id, keys));
                    continue;
                }
                match done.result {
                    Ok(texts) => {
                        for (k, t) in keys.into_iter().zip(texts) {
                            match t {
                                Some(t) => self.bi.cache.insert(k, t),
                                None => {
                                    self.bi.failed.insert(k);
                                }
                            }
                        }
                    }
                    Err(e) => self.bi.error = Some(e),
                }
            }
        }

        // 下载语言包的窗口关了：不管装没装好都重试一次，还缺的话会再提示
        if let Some(rx) = &self.bi.downloading
            && let Ok(ok) = rx.try_recv()
        {
            self.bi.downloading = None;
            self.bi.trial = None;
            self.retry_translation(ctx);
            if !ok {
                eprintln!("语言包没有全部装好");
            }
        }

        let english = self.english_aloud_need();
        let Some(book) = self.book.as_ref().filter(|_| self.bilingual_on() || english.is_some()) else {
            self.bi.flush();
            return;
        };
        if let Some(id) = self.saved.record(&book.path).map(|r| r.id.clone()) {
            self.bi.cache.switch(&id);
        }
        if self.bi.cache.is_dirty() && self.bi.saved_at.elapsed() > Duration::from_secs(10) {
            self.bi.cache.save();
            self.bi.saved_at = Instant::now();
        }
        if self.bi.in_flight.is_some() || self.bi.error.is_some() {
            return;
        }

        // 从屏幕顶上那段往下找没翻过的，凑一批（同一目标语言）。
        // 只读英文时先翻朗读要用的：等着开读的那章优先，边读边翻本章剩下的和下一章
        let tag = self.bi.cfg.tag();
        let mut cands: Vec<Range<usize>> = Vec::new();
        let visible = |cands: &mut Vec<Range<usize>>| {
            let start = self.first_visible.min(self.paras.len());
            let end = (start + LOOKAHEAD).min(self.paras.len());
            cands.extend(self.paras[start..end].iter().cloned());
        };
        match english {
            Some((chapter, para, waiting)) => {
                let paras = book.paragraphs(chapter);
                cands.extend(paras[para.min(paras.len())..].iter().cloned());
                if !waiting {
                    if self.bilingual_on() {
                        visible(&mut cands);
                    }
                    cands.extend(book.paragraphs(chapter + 1));
                }
            }
            None => visible(&mut cands),
        }
        let only_en = english.is_some_and(|(_, _, waiting)| waiting);
        let mut target: Option<&'static str> = None;
        let (mut texts, mut keys, mut bytes) = (Vec::new(), Vec::new(), 0);
        for r in &cands {
            let text = &book.text[r.clone()];
            let Some(t) = translate::target_for(text) else { continue };
            if (only_en || !self.bilingual_on()) && t != "en" {
                continue;
            }
            let k = translate::key(&tag, t, text);
            if self.bi.cache.get(&k).is_some() || self.bi.failed.contains(&k) || keys.contains(&k) {
                continue;
            }
            if target.is_some_and(|x| x != t) {
                continue;
            }
            if !texts.is_empty() && (texts.len() >= BATCH_PARAS || bytes + text.len() > BATCH_BYTES) {
                break;
            }
            target = Some(t);
            bytes += text.len();
            texts.push(text.to_string());
            keys.push(k);
        }
        let Some(target) = target else { return };
        let id = self.bi.next_id;
        self.bi.next_id += 1;
        self.bi.in_flight = Some((id, keys));
        let cfg = self.bi.cfg.clone();
        self.bi.translator(ctx).send(Job { id, target, texts, cfg });
    }

    /// 清掉出错记录重新翻；只读英文正卡在等翻译的话也接着开始。
    pub(super) fn retry_translation(&mut self, ctx: &egui::Context) {
        self.bi.reset();
        if let Some(a) = &self.aloud
            && a.sentences.is_empty()
            && matches!(a.status, AloudStatus::Failed(_))
        {
            let (chapter, from) = (a.chapter, a.from);
            self.start_aloud(ctx, chapter, from);
        }
    }

    /// 阅读区上方的出错提示。
    pub(super) fn bilingual_banner(&mut self, ui: &mut egui::Ui) {
        let Some(err) = self.bi.error.clone().filter(|_| self.bilingual_on()) else { return };
        let ctx = ui.ctx().clone();
        let not_installed = matches!(err, TrError::NotInstalled(_)) && cfg!(target_os = "macos");
        let downloading = self.bi.downloading.is_some();
        let mut retry = false;
        let mut settings = false;
        let mut download = false;
        egui::Panel::top("bilingual-error").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(Color32::from_rgb(0xC0, 0x39, 0x2B), "🌐 双语对照：");
                ui.label(err.message());
            });
            ui.horizontal(|ui| {
                if not_installed {
                    if downloading {
                        ui.spinner();
                        ui.label("在弹出的窗口里点“下载”，下载完会自动接着翻译…");
                    } else if ui.button(RichText::new("⬇ 下载语言包").strong()).clicked() {
                        download = true;
                    }
                }
                if !downloading {
                    if ui.button("重试").clicked() {
                        retry = true;
                    }
                    if ui.button("翻译设置…").clicked() {
                        settings = true;
                    }
                    if ui.button("关闭双语").clicked() {
                        self.saved.settings.bilingual = false;
                        retry = true;
                    }
                }
            });
            ui.add_space(4.0);
        });
        if download {
            self.bi.start_download(&ctx);
        }
        if retry {
            self.retry_translation(&ctx);
        }
        if settings {
            self.bi.show_window = true;
        }
    }

    pub(super) fn translate_window(&mut self, ctx: &egui::Context) {
        let mut open = self.bi.show_window;
        let before = self.bi.cfg.clone();
        let mut trial = false;
        let mut download = false;
        egui::Window::new("翻译设置")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .show(ctx, |ui| {
                ui.label("双语对照：外文段落下面显示中文，中文段落下面显示英文。只翻你正在看的这几屏，译文会存下来，同一段只翻一次。");
                ui.add_space(8.0);
                let cfg = &mut self.bi.cfg;
                ui.radio_value(&mut cfg.engine, Engine::System, "系统翻译（免费、不联网；需要 macOS 26 或更新）");
                ui.radio_value(&mut cfg.engine, Engine::Ai, "AI 翻译（更地道；自己填 Key，按字数付费）");
                ui.add_space(6.0);
                match cfg.engine {
                    Engine::System => {
                        ui.label(RichText::new("第一次用要下载语言包（英语和中文，只要下载一次）。点下面的按钮，在弹出的窗口里点“下载”；已经下好的会直接显示“已装好”。").weak());
                        if cfg!(target_os = "macos") {
                            ui.horizontal(|ui| {
                                if self.bi.downloading.is_some() {
                                    ui.spinner();
                                    ui.label("等你在弹出的窗口里点“下载”…");
                                } else if ui.button("⬇ 下载语言包").clicked() {
                                    download = true;
                                }
                                if ui.link("或者到系统设置里管理").clicked() {
                                    open_language_settings();
                                }
                            });
                        }
                    }
                    Engine::Ai => {
                        egui::Grid::new("ai-translate").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                            ui.label("接口地址");
                            ui.add(egui::TextEdit::singleline(&mut cfg.base_url).desired_width(300.0));
                            ui.end_row();
                            ui.label("Key");
                            ui.add(egui::TextEdit::singleline(&mut cfg.api_key).password(true).desired_width(300.0));
                            ui.end_row();
                            ui.label("模型");
                            ui.add(egui::TextEdit::singleline(&mut cfg.model).desired_width(300.0));
                            ui.end_row();
                        });
                        ui.label(
                            RichText::new(
                                "OpenAI 兼容接口都可以。例：硅基流动 https://api.siliconflow.cn/v1，模型 deepseek-ai/DeepSeek-V3；\
                                 DeepSeek 官方 https://api.deepseek.com/v1，模型 deepseek-chat。Key 只存在本机。",
                            )
                            .weak(),
                        );
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let busy = self.bi.trial.as_ref().is_some_and(|(_, r)| r.is_none());
                    if ui.add_enabled(!busy, Button::new("试一下")).clicked() {
                        trial = true;
                    }
                    if busy {
                        ui.spinner();
                    }
                });
                if let Some((_, Some(msg))) = &self.bi.trial {
                    ui.label(RichText::new(SAMPLE).weak());
                    ui.label(msg);
                }
            });
        self.bi.show_window = open;
        if download {
            self.bi.start_download(ctx);
        }
        if self.bi.cfg != before {
            self.bi.reset();
            self.bi.trial = None;
        }
        if trial {
            let id = self.bi.next_id;
            self.bi.next_id += 1;
            self.bi.trial = Some((id, None));
            let cfg = self.bi.cfg.clone();
            self.bi.translator(ctx).send(Job { id, target: "zh-Hans", texts: vec![SAMPLE.into()], cfg });
        }
        if !open {
            self.bi.flush();
        }
    }
}

/// 某段中文的英文译文。
pub(super) enum Tr<'a> {
    Done(&'a str),
    Failed,
    Missing,
}

/// 只读英文：英文段落读原文，中文段落读英文译文（翻译失败的跳过），标题是英文才读。
/// 从 `from_para` 往后还有没翻好的段落时返回 Err((已翻好, 一共要翻))。
pub(super) fn english_plan<'a>(
    title: &str,
    paras: &[&'a str],
    from_para: usize,
    tr: impl Fn(&str) -> Tr<'a>,
) -> Result<Vec<tts::Sentence>, (usize, usize)> {
    let mut out = Vec::new();
    if tts::is_english(title) {
        out.extend(tts::split(title, &[]));
    }
    let (mut done, mut total) = (0, 0);
    for (p, &text) in paras.iter().enumerate() {
        let (read, trans) = match translate::target_for(text) {
            Some("en") => {
                let t = match tr(text) {
                    Tr::Done(t) if t.trim() != text.trim() => Some(t),
                    Tr::Failed | Tr::Done(_) => None,
                    Tr::Missing => {
                        if p >= from_para {
                            total += 1;
                        }
                        continue;
                    }
                };
                if p >= from_para {
                    total += 1;
                    done += 1;
                }
                let Some(t) = t else { continue };
                (t, true)
            }
            Some(_) => (text, false),
            None => continue,
        };
        out.extend(tts::split("", &[read]).into_iter().map(|s| tts::Sentence { para: p, trans, ..s }));
    }
    if done < total { Err((done, total)) } else { Ok(out) }
}

fn open_language_settings() {
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.Localization-Settings.extension")
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_plan_reads_originals_and_translations() {
        let paras = ["Hello there. How are you?", "他笑了。", "天下雨了。", "……"];
        let tr = |t: &str| match t {
            "他笑了。" => Tr::Done("He smiled."),
            "天下雨了。" => Tr::Missing,
            _ => Tr::Failed,
        };
        // 第 2 段还没翻：从第 0 段开始读要等，2 段里翻好 1 段
        assert_eq!(english_plan("第一章", &paras, 0, tr).err(), Some((1, 2)));
        // 从第 3 段往后读：不用等，前面已有的照样排上（上一句能退回去）
        let s = english_plan("Chapter 1", &paras, 3, tr).unwrap();
        let got: Vec<(usize, &str, bool)> = s.iter().map(|x| (x.para, x.text.as_str(), x.trans)).collect();
        assert_eq!(
            got,
            [(tts::TITLE, "Chapter 1", false), (0, "Hello there.", false), (0, "How are you?", false), (1, "He smiled.", true)]
        );
        assert_eq!((s[3].start, s[3].end), (0, 10));
        // 翻译失败的段落跳过，不用等
        let all_failed = |t: &str| if t == "他笑了。" { Tr::Done("He smiled.") } else { Tr::Failed };
        assert_eq!(english_plan("", &paras, 0, all_failed).unwrap().len(), 3);
    }
}

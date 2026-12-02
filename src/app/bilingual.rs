//! 双语对照的界面部分：按屏幕位置分批请求翻译、出错提示、翻译设置窗口。
//! 段落下面画译文的代码在 `reading()` 里（见 `ReaderApp::translation_for`）。

use std::collections::HashSet;
use std::time::{Duration, Instant};

use eframe::egui::{self, Button, Color32, RichText};

use super::ReaderApp;
use crate::translate::{self, Cache, Engine, Job, TrError, TranslateConfig, Translator};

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

    /// 设置改了：之前的错误和失败记录都作废。
    fn reset(&mut self) {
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

        let Some(book) = self.book.as_ref().filter(|_| self.bilingual_on()) else {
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

        // 从屏幕顶上那段往下找没翻过的，凑一批（同一目标语言）
        let tag = self.bi.cfg.tag();
        let start = self.first_visible.min(self.paras.len());
        let end = (start + LOOKAHEAD).min(self.paras.len());
        let mut target: Option<&'static str> = None;
        let (mut texts, mut keys, mut bytes) = (Vec::new(), Vec::new(), 0);
        for r in &self.paras[start..end] {
            let text = &book.text[r.clone()];
            let Some(t) = translate::target_for(text) else { continue };
            let k = translate::key(&tag, t, text);
            if self.bi.cache.get(&k).is_some() || self.bi.failed.contains(&k) {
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

    /// 阅读区上方的出错提示。
    pub(super) fn bilingual_banner(&mut self, ui: &mut egui::Ui) {
        let Some(err) = self.bi.error.clone().filter(|_| self.bilingual_on()) else { return };
        let mut retry = false;
        let mut settings = false;
        egui::Panel::top("bilingual-error").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(Color32::from_rgb(0xC0, 0x39, 0x2B), "🌐 双语对照：");
                ui.label(err.message());
            });
            ui.horizontal(|ui| {
                if err == TrError::NotInstalled && cfg!(target_os = "macos") && ui.button("打开系统设置").clicked() {
                    open_language_settings();
                }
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
            });
            ui.add_space(4.0);
        });
        if retry {
            self.bi.reset();
        }
        if settings {
            self.bi.show_window = true;
        }
    }

    pub(super) fn translate_window(&mut self, ctx: &egui::Context) {
        let mut open = self.bi.show_window;
        let before = self.bi.cfg.clone();
        let mut trial = false;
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
                        ui.label(RichText::new("第一次用要下载语言包：系统设置 → 通用 → 语言与地区 → 翻译语言，下载“英语”和“中文（简体）”（看繁体书再加“中文（繁体）”）。").weak());
                        if cfg!(target_os = "macos") && ui.button("打开系统设置").clicked() {
                            open_language_settings();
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

fn open_language_settings() {
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.Localization-Settings.extension")
        .spawn();
}

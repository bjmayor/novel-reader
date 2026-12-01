//! 朗读引擎：后台线程按顺序播放一串句子，同时让合成线程预合成后面几句。
//!
//! 界面只发 [`Cmd`]、收 [`Event`]。每次 `Load` 带一个 id，事件里原样带回，
//! 界面据此丢掉旧的事件。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use super::providers::Synth;
use super::{Source, TtsConfig, TtsError};

pub enum Cmd {
    Load { id: u64, texts: Vec<String>, start: usize, cfg: TtsConfig },
    Pause,
    Resume,
    Seek(usize),
    Config(TtsConfig),
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Playing { id: u64, idx: usize },
    /// 这一句还没合成好
    Waiting { id: u64, idx: usize },
    /// 全部读完
    Finished { id: u64 },
    /// 提示一下，不影响播放
    Notice { id: u64, msg: String },
    /// 读不下去了，已暂停；`Resume` 会重试
    Failed { id: u64, idx: usize, msg: String },
}

/// 预合成：当前句之后再合成几句
const AHEAD: usize = 2;
/// 一句合成超过这么久，换一个合成线程
const TIMEOUT: Duration = Duration::from_secs(45);

pub trait Synthesizer: Send {
    fn synth(&mut self, cfg: &TtsConfig, src: Source, text: &str) -> Result<Vec<u8>, TtsError>;
}

impl Synthesizer for Synth {
    fn synth(&mut self, cfg: &TtsConfig, src: Source, text: &str) -> Result<Vec<u8>, TtsError> {
        self.synthesize(cfg, src, text)
    }
}

/// 声音输出（真实实现是 rodio；测试里用假的）。
pub trait Output {
    fn append(&mut self, audio: Vec<u8>) -> Result<(), String>;
    fn is_empty(&self) -> bool;
    fn pause(&mut self);
    fn play(&mut self);
    fn clear(&mut self);
    /// 设备出错（比如蓝牙耳机断开），需要重新打开
    fn broken(&self) -> bool {
        false
    }
}

pub struct Speaker {
    _sink: rodio::MixerDeviceSink,
    player: rodio::Player,
    broken: Arc<AtomicBool>,
}

impl Speaker {
    pub fn open() -> Result<Self, String> {
        let broken = Arc::new(AtomicBool::new(false));
        let flag = broken.clone();
        let on_error = move |_e: rodio::CpalError| flag.store(true, Ordering::SeqCst);
        let mut sink = open_sink(on_error).map_err(|e| format!("打不开声音输出设备（{e}）"))?;
        sink.log_on_drop(false);
        let player = rodio::Player::connect_new(sink.mixer());
        // 自动化测试时静音
        if std::env::var_os("NOVEL_READER_MUTE").is_some() {
            player.set_volume(0.0);
        }
        Ok(Self { _sink: sink, player, broken })
    }
}

/// 打开默认声音输出。rodio 默认要 2048 帧的缓冲区，而蓝牙耳机等设备上限可能只有 1024，
/// 会直接打不开；所以先按设备支持的范围选缓冲区，不行再交给 rodio 自己挑。
fn open_sink(on_error: impl FnMut(rodio::CpalError) + Send + Clone + 'static) -> Result<rodio::MixerDeviceSink, rodio::DeviceSinkError> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    use rodio::cpal::{BufferSize, SupportedBufferSize};
    let fit = rodio::cpal::default_host()
        .default_output_device()
        .and_then(|d| d.default_output_config().ok())
        .map_or(BufferSize::Default, |c| match *c.buffer_size() {
            SupportedBufferSize::Range { min, max } => BufferSize::Fixed(2048.clamp(min, max)),
            SupportedBufferSize::Unknown => BufferSize::Default,
        });
    let open = |size: BufferSize| {
        rodio::DeviceSinkBuilder::from_default_device()
            .and_then(|b| b.with_buffer_size(size).with_error_callback(on_error.clone()).open_stream())
    };
    let first = match open(fit) {
        Ok(s) => return Ok(s),
        Err(e) => e,
    };
    if let Ok(s) = open(BufferSize::Default) {
        return Ok(s);
    }
    rodio::DeviceSinkBuilder::open_default_sink().map_err(|_| first)
}

impl Output for Speaker {
    fn append(&mut self, audio: Vec<u8>) -> Result<(), String> {
        let d = rodio::Decoder::try_from(std::io::Cursor::new(audio)).map_err(|e| e.to_string())?;
        self.player.append(d);
        Ok(())
    }
    fn is_empty(&self) -> bool {
        self.player.empty()
    }
    fn pause(&mut self) {
        self.player.pause();
    }
    fn play(&mut self) {
        self.player.play();
    }
    fn clear(&mut self) {
        self.player.clear();
    }
    fn broken(&self) -> bool {
        self.broken.load(Ordering::SeqCst)
    }
}

/// 界面持有的句柄。
pub struct Narrator {
    tx: Sender<Cmd>,
    pub rx: Receiver<Event>,
}

impl Narrator {
    /// 开后台线程。`wake` 在有事件时调用（用来让界面刷新）。
    pub fn spawn(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, crx) = mpsc::channel();
        let (etx, rx) = mpsc::channel();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        std::thread::Builder::new()
            .name("朗读".into())
            .spawn(move || {
                let w = wake.clone();
                let mut engine = Engine::new(Speaker::open, || Box::new(Synth::new()), etx, move || w());
                engine.run(crx);
            })
            .expect("无法启动朗读线程");
        Self { tx, rx }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

struct Job {
    epoch: u64,
    idx: usize,
    text: String,
    cfg: TtsConfig,
    src: Source,
}

struct Done {
    epoch: u64,
    idx: usize,
    src: Source,
    result: Result<Vec<u8>, TtsError>,
}

type MakeSynth = Arc<dyn Fn() -> Box<dyn Synthesizer> + Send + Sync>;

pub struct Engine<O: Output> {
    make_out: Box<dyn FnMut() -> Result<O, String> + Send>,
    out: Option<O>,
    make_synth: MakeSynth,
    worker: Option<Sender<Job>>,
    epoch: Arc<AtomicU64>,
    /// 当前句序号，合成线程据此跳过已经用不上的句子
    window: Arc<AtomicUsize>,
    done_tx: Sender<Done>,
    done_rx: Receiver<Done>,
    events: Sender<Event>,
    wake: Box<dyn Fn() + Send>,

    id: u64,
    texts: Vec<String>,
    cfg: TtsConfig,
    /// 实际在用的来源（出错回退后可能是系统声音）
    src: Source,
    cur: usize,
    playing: Option<usize>,
    /// 正在放的这句的音频（设备出错重开后重放）
    playing_audio: Vec<u8>,
    paused: bool,
    halted: bool,
    waiting_sent: Option<usize>,
    cache: HashMap<usize, Vec<u8>>,
    /// 已发给合成线程：发出时间、第几次尝试
    pending: HashMap<usize, (Instant, u8)>,
    failed: HashMap<usize, TtsError>,
    noticed: HashSet<String>,
}

impl<O: Output> Engine<O> {
    pub fn new(
        make_out: impl FnMut() -> Result<O, String> + Send + 'static,
        make_synth: impl Fn() -> Box<dyn Synthesizer> + Send + Sync + 'static,
        events: Sender<Event>,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let (done_tx, done_rx) = mpsc::channel();
        Self {
            make_out: Box::new(make_out),
            out: None,
            make_synth: Arc::new(make_synth),
            worker: None,
            epoch: Arc::new(AtomicU64::new(0)),
            window: Arc::new(AtomicUsize::new(0)),
            done_tx,
            done_rx,
            events,
            wake: Box::new(wake),
            id: 0,
            texts: Vec::new(),
            cfg: TtsConfig::default(),
            src: Source::System,
            cur: 0,
            playing: None,
            playing_audio: Vec::new(),
            paused: false,
            halted: false,
            waiting_sent: None,
            cache: HashMap::new(),
            pending: HashMap::new(),
            failed: HashMap::new(),
            noticed: HashSet::new(),
        }
    }

    pub fn run(&mut self, cmds: Receiver<Cmd>) {
        loop {
            match cmds.recv_timeout(Duration::from_millis(30)) {
                Ok(c) => self.handle(c),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.step();
        }
    }

    /// 收合成结果并推进播放。
    pub fn step(&mut self) {
        while let Ok(d) = self.done_rx.try_recv() {
            self.on_done(d);
        }
        self.tick();
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
        (self.wake)();
    }

    fn bump(&mut self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.cache.clear();
        self.pending.clear();
        self.failed.clear();
    }

    fn out(&mut self) -> Option<&mut O> {
        if self.out.is_none() {
            match (self.make_out)() {
                Ok(o) => self.out = Some(o),
                Err(msg) => {
                    self.halted = true;
                    self.emit(Event::Failed { id: self.id, idx: self.cur, msg });
                    return None;
                }
            }
        }
        self.out.as_mut()
    }

    pub fn handle(&mut self, c: Cmd) {
        match c {
            Cmd::Load { id, texts, start, cfg } => {
                self.bump();
                self.id = id;
                self.texts = texts;
                self.src = cfg.source;
                self.cfg = cfg;
                self.cur = start;
                self.window.store(start, Ordering::SeqCst);
                self.playing = None;
                self.paused = false;
                self.halted = false;
                self.waiting_sent = None;
                self.noticed.clear();
                // 每次重新开始都重开输出设备：期间可能换了耳机 / 扬声器
                if let Some(mut o) = self.out.take() {
                    o.clear();
                }
                if let Some(o) = self.out() {
                    o.play();
                }
            }
            Cmd::Pause => {
                self.paused = true;
                if let Some(o) = self.out.as_mut() {
                    o.pause();
                }
            }
            Cmd::Resume => {
                self.paused = false;
                if self.halted {
                    self.halted = false;
                    self.failed.clear();
                    self.waiting_sent = None;
                }
                if let Some(o) = self.out.as_mut() {
                    o.play();
                }
            }
            Cmd::Seek(i) => {
                if i >= self.texts.len() {
                    return;
                }
                if let Some(o) = self.out.as_mut() {
                    o.clear();
                    if !self.paused {
                        o.play();
                    }
                }
                self.cur = i;
                self.window.store(i, Ordering::SeqCst);
                self.playing = None;
                self.halted = false;
                self.failed.clear();
                self.waiting_sent = None;
                self.cache.retain(|k, _| *k >= i && *k <= i + AHEAD + 4);
                // 窗口外的已发任务合成线程会跳过，这里也忘掉，需要时再发
                self.pending.retain(|k, _| *k >= i && *k <= i + AHEAD);
            }
            Cmd::Config(cfg) => {
                if cfg != self.cfg {
                    self.bump();
                    self.src = cfg.source;
                    self.cfg = cfg;
                    self.halted = false;
                    self.waiting_sent = None;
                }
            }
            Cmd::Stop => {
                self.bump();
                self.texts.clear();
                self.playing = None;
                if let Some(o) = self.out.as_mut() {
                    o.clear();
                }
            }
        }
    }

    fn request(&mut self, idx: usize, attempt: u8, src: Source) {
        if self.worker.is_none() {
            self.worker = Some(self.spawn_worker());
        }
        let job = Job { epoch: self.epoch.load(Ordering::SeqCst), idx, text: self.texts[idx].clone(), cfg: self.cfg.clone(), src };
        if let Some(w) = &self.worker
            && w.send(job).is_ok()
        {
            self.pending.insert(idx, (Instant::now(), attempt));
        }
    }

    fn spawn_worker(&self) -> Sender<Job> {
        let (tx, rx) = mpsc::channel::<Job>();
        let done = self.done_tx.clone();
        let epoch = self.epoch.clone();
        let window = self.window.clone();
        let make = self.make_synth.clone();
        std::thread::spawn(move || {
            let mut s = make();
            while let Ok(job) = rx.recv() {
                let w = window.load(Ordering::SeqCst);
                if job.epoch != epoch.load(Ordering::SeqCst) || job.idx < w || job.idx > w + AHEAD {
                    continue; // 已过期（换了章、换了声音、跳走了）
                }
                let result = s.synth(&job.cfg, job.src, &job.text);
                if done.send(Done { epoch: job.epoch, idx: job.idx, src: job.src, result }).is_err() {
                    break;
                }
            }
        });
        tx
    }

    fn on_done(&mut self, d: Done) {
        if d.epoch != self.epoch.load(Ordering::SeqCst) {
            return;
        }
        let attempt = self.pending.remove(&d.idx).map_or(1, |(_, a)| a);
        match d.result {
            Ok(a) => {
                self.cache.insert(d.idx, a);
            }
            Err(e) if e.retryable() && attempt < 2 => self.request(d.idx, attempt + 1, d.src),
            Err(e) if self.cfg.fallback && d.src != Source::System => {
                if self.src != Source::System {
                    self.src = Source::System;
                    let msg = format!("{}出错：{e}。已改用系统声音继续读", self.cfg.source.short());
                    self.emit(Event::Notice { id: self.id, msg });
                }
                self.request(d.idx, 1, Source::System);
            }
            Err(e) => {
                self.failed.insert(d.idx, e);
            }
        }
    }

    fn tick(&mut self) {
        if self.texts.is_empty() {
            return;
        }
        // 输出设备出错：扔掉重开，当前句从头再放
        if self.out.as_ref().is_some_and(|o| o.broken()) {
            self.out = None;
            if let Some(p) = self.playing.take() {
                self.cache.insert(p, std::mem::take(&mut self.playing_audio));
                self.cur = p;
            }
            if self.out().is_none() {
                return;
            }
            if self.paused && let Some(o) = self.out.as_mut() {
                o.pause();
            }
        }
        // 当前句放完了
        if let Some(p) = self.playing
            && self.out.as_ref().is_some_and(|o| o.is_empty())
        {
            self.playing = None;
            self.cur = p + 1;
            if self.cur >= self.texts.len() {
                self.texts.clear();
                self.bump();
                self.emit(Event::Finished { id: self.id });
                return;
            }
        }
        if self.playing.is_none() && !self.paused && !self.halted {
            let cur = self.cur;
            if let Some(a) = self.cache.remove(&cur) {
                self.playing_audio = a.clone();
                match self.out().map(|o| o.append(a)) {
                    Some(Ok(())) => {
                        self.playing = Some(cur);
                        self.waiting_sent = None;
                        self.emit(Event::Playing { id: self.id, idx: cur });
                    }
                    Some(Err(e)) => {
                        // 这句音频坏了：跳过
                        if self.noticed.insert(e.clone()) {
                            self.emit(Event::Notice { id: self.id, msg: format!("有一句音频无法播放，已跳过（{e}）") });
                        }
                        self.cur += 1;
                        if self.cur >= self.texts.len() {
                            self.texts.clear();
                            self.emit(Event::Finished { id: self.id });
                            return;
                        }
                    }
                    None => return,
                }
            } else if let Some(e) = self.failed.get(&cur) {
                self.halted = true;
                let msg = e.to_string();
                self.emit(Event::Failed { id: self.id, idx: cur, msg });
            } else if self.waiting_sent != Some(cur) {
                self.waiting_sent = Some(cur);
                self.emit(Event::Waiting { id: self.id, idx: cur });
            }
        }
        if self.halted {
            return;
        }
        // 预合成。先更新窗口再发任务，合成线程才不会误跳过新任务
        self.window.store(self.cur, Ordering::SeqCst);
        let cur = self.cur;
        self.pending.retain(|k, _| *k >= cur && *k <= cur + AHEAD);
        let end = (self.cur + AHEAD + 1).min(self.texts.len());
        for i in self.cur..end {
            if !self.cache.contains_key(&i) && !self.pending.contains_key(&i) && !self.failed.contains_key(&i) && self.playing != Some(i) {
                self.request(i, 1, self.src);
            }
        }
        // 合成卡住：换一个合成线程，重发
        if self.pending.values().any(|(t, _)| t.elapsed() > TIMEOUT) {
            self.worker = None;
            let stuck: Vec<(usize, u8)> = self.pending.drain().map(|(i, (_, a))| (i, a)).collect();
            for (i, a) in stuck {
                if a >= 2 {
                    self.failed.insert(i, TtsError::Network("等了太久没有回应".into()));
                } else {
                    self.request(i, a + 1, self.src);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 假输出：记录放了哪些音频；`done` 置真表示放完。
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<FakeState>>);
    #[derive(Default)]
    struct FakeState {
        queue: Vec<Vec<u8>>,
        played: Vec<Vec<u8>>,
        paused: bool,
        broken: bool,
        opened: usize,
    }
    impl Fake {
        fn finish_current(&self) {
            let mut s = self.0.lock().unwrap();
            if !s.queue.is_empty() {
                let a = s.queue.remove(0);
                s.played.push(a);
            }
        }
        /// 模拟重新打开设备：之前排队的声音没了
        fn reopen(&self) -> Self {
            let mut s = self.0.lock().unwrap();
            s.queue.clear();
            s.broken = false;
            s.opened += 1;
            self.clone()
        }
        fn played(&self) -> Vec<String> {
            self.0.lock().unwrap().played.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect()
        }
    }
    impl Output for Fake {
        fn append(&mut self, audio: Vec<u8>) -> Result<(), String> {
            if audio == b"bad" {
                return Err("坏音频".into());
            }
            self.0.lock().unwrap().queue.push(audio);
            Ok(())
        }
        fn is_empty(&self) -> bool {
            self.0.lock().unwrap().queue.is_empty()
        }
        fn pause(&mut self) {
            self.0.lock().unwrap().paused = true;
        }
        fn play(&mut self) {
            self.0.lock().unwrap().paused = false;
        }
        fn clear(&mut self) {
            let mut s = self.0.lock().unwrap();
            s.queue.clear();
            s.paused = true;
        }
        fn broken(&self) -> bool {
            self.0.lock().unwrap().broken
        }
    }

    /// 假合成：音频 = "来源:文字"；文字含 "net" 时网络出错，含 "auth" 时 Key 错。
    struct FakeSynth;
    impl Synthesizer for FakeSynth {
        fn synth(&mut self, _cfg: &TtsConfig, src: Source, text: &str) -> Result<Vec<u8>, TtsError> {
            if src != Source::System && text.contains("net") {
                return Err(TtsError::Network("断网".into()));
            }
            if src != Source::System && text.contains("auth") {
                return Err(TtsError::Auth);
            }
            Ok(format!("{}:{text}", src.short()).into_bytes())
        }
    }

    fn engine() -> (Engine<Fake>, Fake, Receiver<Event>) {
        let fake = Fake::default();
        let f = fake.clone();
        let (tx, rx) = mpsc::channel();
        let e = Engine::new(move || Ok(f.reopen()), || Box::new(FakeSynth), tx, || {});
        (e, fake, rx)
    }

    fn load(e: &mut Engine<Fake>, texts: &[&str], start: usize, cfg: TtsConfig) {
        e.handle(Cmd::Load { id: 7, texts: texts.iter().map(|s| s.to_string()).collect(), start, cfg });
    }

    /// 反复推进直到条件成立（合成在别的线程里）。
    fn until(e: &mut Engine<Fake>, mut f: impl FnMut(&Engine<Fake>) -> bool) {
        for _ in 0..500 {
            e.step();
            if f(e) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("等不到");
    }

    fn edge() -> TtsConfig {
        TtsConfig { source: Source::Edge, ..Default::default() }
    }

    #[test]
    fn plays_in_order_and_finishes() {
        let (mut e, fake, rx) = engine();
        load(&mut e, &["一", "二", "三"], 1, edge());
        for _ in 0..2 {
            until(&mut e, |e| e.playing.is_some());
            fake.finish_current();
            e.step();
        }
        until(&mut e, |e| e.texts.is_empty());
        assert_eq!(fake.played(), ["Edge:二", "Edge:三"]);
        let ev: Vec<Event> = rx.try_iter().filter(|x| !matches!(x, Event::Waiting { .. })).collect();
        assert_eq!(ev, [Event::Playing { id: 7, idx: 1 }, Event::Playing { id: 7, idx: 2 }, Event::Finished { id: 7 }]);
    }

    #[test]
    fn prefetches_ahead_and_seeks() {
        let (mut e, fake, _rx) = engine();
        load(&mut e, &["a", "b", "c", "d", "e", "f"], 0, edge());
        until(&mut e, |e| e.playing == Some(0) && e.cache.len() == AHEAD);
        assert!(e.cache.contains_key(&1) && e.cache.contains_key(&2) && !e.cache.contains_key(&3));
        e.handle(Cmd::Seek(4));
        until(&mut e, |e| e.playing == Some(4));
        fake.finish_current();
        until(&mut e, |e| e.playing == Some(5));
        fake.finish_current();
        until(&mut e, |e| e.texts.is_empty());
        assert_eq!(fake.played(), ["Edge:e", "Edge:f"]);
    }

    #[test]
    fn falls_back_to_system_voice() {
        let (mut e, fake, rx) = engine();
        load(&mut e, &["net 一", "二", "三", "四"], 0, edge());
        for i in 0..4 {
            until(&mut e, |e| e.playing == Some(i));
            fake.finish_current();
        }
        until(&mut e, |e| e.texts.is_empty());
        // 重试一次仍失败 → 改用系统声音；已预合成好的照常放，之后新合成的都用系统声音
        assert_eq!(fake.played(), ["系统声音:net 一", "Edge:二", "Edge:三", "系统声音:四"]);
        assert!(rx.try_iter().any(|x| matches!(x, Event::Notice { ref msg, .. } if msg.contains("已改用系统声音"))));
    }

    #[test]
    fn halts_without_fallback_and_resumes() {
        let (mut e, fake, rx) = engine();
        let cfg = TtsConfig { fallback: false, ..edge() };
        load(&mut e, &["auth 一", "二"], 0, cfg.clone());
        until(&mut e, |e| e.halted);
        let failed: Vec<Event> = rx.try_iter().filter(|x| matches!(x, Event::Failed { .. })).collect();
        assert_eq!(failed, [Event::Failed { id: 7, idx: 0, msg: "Key 不对或没有权限".into() }]);
        // 换成系统声音后继续
        e.handle(Cmd::Config(TtsConfig { source: Source::System, ..cfg }));
        e.handle(Cmd::Resume);
        until(&mut e, |e| e.playing == Some(0));
        fake.finish_current();
        until(&mut e, |e| e.playing == Some(1));
        assert_eq!(fake.played(), ["系统声音:auth 一"]);
    }

    #[test]
    fn stale_results_are_dropped_and_pause_holds() {
        let (mut e, fake, _rx) = engine();
        load(&mut e, &["a", "b"], 0, edge());
        e.handle(Cmd::Pause);
        until(&mut e, |e| e.cache.len() == 2);
        assert!(e.playing.is_none());
        // 换章：旧的缓存作废
        load(&mut e, &["x", "y"], 0, edge());
        assert!(e.cache.is_empty());
        until(&mut e, |e| e.playing == Some(0));
        fake.finish_current();
        until(&mut e, |e| e.playing == Some(1));
        assert_eq!(fake.played(), ["Edge:x"]);
    }

    /// 真设备、真合成、音量 0：cargo test live_engine -- --ignored
    #[test]
    #[ignore]
    fn live_engine_silent() {
        for src in [Source::Edge, Source::System] {
            let (tx, rx) = mpsc::channel();
            let open = || {
                let s = Speaker::open()?;
                s.player.set_volume(0.0);
                Ok(s)
            };
            let mut e = Engine::new(open, || Box::new(Synth::new()), tx, || {});
            let cfg = TtsConfig { source: src, speed: 2.0, ..Default::default() };
            e.handle(Cmd::Load { id: 1, texts: vec!["第一回。".into(), "灵根育孕源流出。".into()], start: 0, cfg });
            let t = Instant::now();
            while !e.texts.is_empty() {
                assert!(t.elapsed() < Duration::from_secs(30), "超时");
                e.step();
                std::thread::sleep(Duration::from_millis(20));
            }
            let ev: Vec<Event> = rx.try_iter().filter(|x| !matches!(x, Event::Waiting { .. })).collect();
            println!("{src:?} {:?} {ev:?}", t.elapsed());
            assert_eq!(ev, [Event::Playing { id: 1, idx: 0 }, Event::Playing { id: 1, idx: 1 }, Event::Finished { id: 1 }]);
        }
    }

    #[test]
    fn reopens_broken_device_and_replays() {
        let (mut e, fake, _rx) = engine();
        load(&mut e, &["一", "二"], 0, edge());
        until(&mut e, |e| e.playing == Some(0));
        fake.0.lock().unwrap().broken = true; // 耳机断了，这句没放完
        e.step();
        assert_eq!(fake.0.lock().unwrap().opened, 2);
        until(&mut e, |e| e.playing == Some(0));
        fake.finish_current();
        until(&mut e, |e| e.playing == Some(1));
        assert_eq!(fake.played(), ["Edge:一"]);
    }

    #[test]
    fn rapid_seeks_skip_stale_jobs() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        struct Slow;
        impl Synthesizer for Slow {
            fn synth(&mut self, _: &TtsConfig, _: Source, text: &str) -> Result<Vec<u8>, TtsError> {
                CALLS.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                Ok(text.as_bytes().to_vec())
            }
        }
        let fake = Fake::default();
        let f = fake.clone();
        let (tx, _rx) = mpsc::channel();
        let mut e = Engine::new(move || Ok(f.reopen()), || Box::new(Slow), tx, || {});
        let texts: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        load(&mut e, &refs, 0, edge());
        e.step();
        for i in 1..=20 {
            e.handle(Cmd::Seek(i));
            e.step();
        }
        until(&mut e, |e| e.playing == Some(20));
        // 跳过的句子不该一句句都合成一遍（20 次跳转 × 3 句 = 60）
        assert!(CALLS.load(Ordering::SeqCst) < 12, "合成了 {} 次", CALLS.load(Ordering::SeqCst));
    }

    #[test]
    fn bad_audio_is_skipped() {
        struct Bad;
        impl Synthesizer for Bad {
            fn synth(&mut self, _: &TtsConfig, _: Source, text: &str) -> Result<Vec<u8>, TtsError> {
                Ok(if text == "坏" { b"bad".to_vec() } else { text.as_bytes().to_vec() })
            }
        }
        let fake = Fake::default();
        let f = fake.clone();
        let (tx, rx) = mpsc::channel();
        let mut e = Engine::new(move || Ok(f.reopen()), || Box::new(Bad), tx, || {});
        load(&mut e, &["坏", "好"], 0, edge());
        until(&mut e, |e| e.playing == Some(1));
        assert!(rx.try_iter().any(|x| matches!(x, Event::Notice { .. })));
    }
}

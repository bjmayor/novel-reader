//! 语音朗读：配置、断句、错误类型。合成见 `providers`，播放见 `engine`。

pub mod engine;
pub mod local;
pub mod providers;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// 断句

/// 章节标题这一句的段号（不在正文段落里）。
pub const TITLE: usize = usize::MAX;

/// 一句话：所在段号 + 段内字符区间（不是字节）。
/// `trans` 为真时读的是这段的译文（双语对照里段落下面那行），区间是译文里的字符区间。
#[derive(Debug, Clone, PartialEq)]
pub struct Sentence {
    pub para: usize,
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub trans: bool,
}

const ENDS: &[char] = &['。', '！', '？', '!', '?', '…'];
const CLOSERS: &[char] = &['”', '’', '」', '』', '）', ')', '"', '\'', '》', '】'];
const COMMAS: &[char] = &['，', ',', '、', '；', ';', '：', ':'];
/// 超过这么多字的句子在逗号处再切
const LONG: usize = 150;
/// 一直没有标点时硬切
const HARD: usize = 300;

fn has_word(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

/// 中日韩文字（汉字、假名、谚文）。
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xAC00..=0xD7AF | 0x20000..=0x2FFFF)
}

/// 英文句子：有英文字母、没有中日韩文字。用来挑英文音色。
pub fn is_english(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_alphabetic()) && !text.chars().any(is_cjk)
}

/// 英文句号后面不断句的缩写。
const ABBR: &[&str] = &["mr", "mrs", "ms", "dr", "st", "jr", "sr", "vs", "etc", "prof", "mt", "no", "vol", "ch", "e.g", "i.e", "a.m", "p.m"];

/// `chars[i]` 是英文句号，并且是一句话的结尾（后面是空白或结尾，前面不是缩写或姓名首字母）。
fn period_ends(chars: &[char], i: usize) -> bool {
    if chars[i] != '.' {
        return false;
    }
    let mut j = i + 1;
    while j < chars.len() && (chars[j] == '.' || CLOSERS.contains(&chars[j])) {
        j += 1;
    }
    if j < chars.len() && !chars[j].is_whitespace() {
        return false; // 3.14、a.m、网址
    }
    let mut k = i;
    while k > 0 && (chars[k - 1].is_alphanumeric() || chars[k - 1] == '.') {
        k -= 1;
    }
    let word: String = chars[k..i].iter().collect::<String>().to_lowercase();
    let initial = word.chars().count() == 1 && chars[k].is_uppercase();
    !(initial || ABBR.contains(&word.as_str()))
}

/// 把标题和正文段落切成一句一句。纯标点的片段（如“……”）并入前一句。
pub fn split(title: &str, paras: &[&str]) -> Vec<Sentence> {
    let mut out: Vec<Sentence> = Vec::new();
    if has_word(title) {
        out.push(Sentence { para: TITLE, start: 0, end: title.chars().count(), text: title.trim().to_string(), trans: false });
    }
    for (p, text) in paras.iter().enumerate() {
        let chars: Vec<char> = text.chars().collect();
        let push = |s: usize, e: usize, out: &mut Vec<Sentence>| {
            let (mut s, mut e) = (s, e);
            while s < e && chars[s].is_whitespace() {
                s += 1;
            }
            while e > s && chars[e - 1].is_whitespace() {
                e -= 1;
            }
            if s == e {
                return;
            }
            let t: String = chars[s..e].iter().collect();
            if has_word(&t) {
                out.push(Sentence { para: p, start: s, end: e, text: t, trans: false });
            } else if let Some(prev) = out.last_mut().filter(|x| x.para == p) {
                prev.text.extend(&chars[prev.end..e]);
                prev.end = e;
            }
        };
        let (mut start, mut i) = (0, 0);
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            let cut = if ENDS.contains(&c) || period_ends(&chars, i - 1) {
                while i < chars.len() && (ENDS.contains(&chars[i]) || chars[i] == '.') {
                    i += 1;
                }
                while i < chars.len() && CLOSERS.contains(&chars[i]) {
                    i += 1;
                }
                true
            } else {
                (i - start >= LONG && COMMAS.contains(&c)) || i - start >= HARD
            };
            if cut {
                push(start, i, &mut out);
                start = i;
            }
        }
        if start < chars.len() {
            push(start, chars.len(), &mut out);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 配置

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Source {
    System,
    /// 本地 AI 声音（Pokka Mini），见 `local`
    Local,
    #[default]
    Edge,
    OpenAi,
    Azure,
    MiniMax,
    Volc,
}

impl Source {
    pub const ALL: [Source; 7] = [Source::System, Source::Local, Source::Edge, Source::OpenAi, Source::Azure, Source::MiniMax, Source::Volc];

    pub fn label(self) -> &'static str {
        match self {
            Source::System => "系统声音（免费，不用联网）",
            Source::Local => "本地 AI 声音（免费，不用联网）",
            Source::Edge => "Edge 在线声音（免费）",
            Source::OpenAi => "OpenAI 兼容接口（硅基流动等）",
            Source::Azure => "Azure 语音",
            Source::MiniMax => "MiniMax 语音",
            Source::Volc => "豆包语音（火山引擎）",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Source::System => "系统声音",
            Source::Local => "本地 AI 声音",
            Source::Edge => "Edge",
            Source::OpenAi => "OpenAI 兼容",
            Source::Azure => "Azure",
            Source::MiniMax => "MiniMax",
            Source::Volc => "豆包",
        }
    }

    /// 没填时使用的默认值。
    pub fn defaults(self) -> SourceCfg {
        let s = |x: &str| x.to_string();
        match self {
            Source::System => SourceCfg {
                voice: s(if cfg!(target_os = "linux") { "cmn" } else { "" }),
                // Windows 的英文声音各版本不一样，用系统默认
                voice_en: s(if cfg!(target_os = "macos") {
                    "Samantha"
                } else if cfg!(target_os = "linux") {
                    "en-us"
                } else {
                    ""
                }),
                ..Default::default()
            },
            Source::Local => SourceCfg { voice: s("zh"), voice_en: s("en-us-f"), ..Default::default() },
            Source::Edge => SourceCfg { voice: s("zh-CN-XiaoxiaoNeural"), voice_en: s("en-US-AvaNeural"), ..Default::default() },
            Source::OpenAi => SourceCfg {
                base: s("https://api.siliconflow.cn/v1"),
                model: s("FunAudioLLM/CosyVoice2-0.5B"),
                voice: s("FunAudioLLM/CosyVoice2-0.5B:anna"),
                ..Default::default()
            },
            Source::Azure => SourceCfg {
                region: s("eastasia"),
                voice: s("zh-CN-XiaoxiaoNeural"),
                voice_en: s("en-US-AvaNeural"),
                ..Default::default()
            },
            Source::MiniMax => SourceCfg {
                base: s("https://api.minimax.cn"),
                model: s("speech-2.8-turbo"),
                voice: s("male-qn-qingse"),
                ..Default::default()
            },
            Source::Volc => SourceCfg {
                resource: s("seed-tts-2.0"),
                voice: s("zh_female_wenroushunv_uranus_bigtts"),
                ..Default::default()
            },
        }
    }
}

/// 某个声音来源的设置。空字段表示用默认值。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceCfg {
    pub key: String,
    pub base: String,
    pub region: String,
    pub model: String,
    pub resource: String,
    pub voice: String,
    /// 读英文句子用的音色；空着用默认（系统和 Edge 有英文默认音色，其他家和中文音色一样）
    pub voice_en: String,
}

impl SourceCfg {
    /// 空字段用默认值补上。
    pub fn filled(&self, src: Source) -> SourceCfg {
        let d = src.defaults();
        let pick = |a: &str, b: String| if a.trim().is_empty() { b } else { a.trim().to_string() };
        SourceCfg {
            key: self.key.trim().to_string(),
            base: pick(&self.base, d.base).trim_end_matches('/').to_string(),
            region: pick(&self.region, d.region),
            model: pick(&self.model, d.model),
            resource: pick(&self.resource, d.resource),
            voice_en: pick(&self.voice_en, pick(&d.voice_en, pick(&self.voice, d.voice.clone()))),
            voice: pick(&self.voice, d.voice),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    pub source: Source,
    /// 0.5 ～ 2.0
    pub speed: f32,
    /// 在线声音出错时改用系统声音
    pub fallback: bool,
    pub system: SourceCfg,
    pub local: SourceCfg,
    pub edge: SourceCfg,
    pub openai: SourceCfg,
    pub azure: SourceCfg,
    pub minimax: SourceCfg,
    pub volc: SourceCfg,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            source: Source::default(),
            speed: 1.0,
            fallback: true,
            system: SourceCfg::default(),
            local: SourceCfg::default(),
            edge: SourceCfg::default(),
            openai: SourceCfg::default(),
            azure: SourceCfg::default(),
            minimax: SourceCfg::default(),
            volc: SourceCfg::default(),
        }
    }
}

impl TtsConfig {
    pub fn get(&self, s: Source) -> &SourceCfg {
        match s {
            Source::System => &self.system,
            Source::Local => &self.local,
            Source::Edge => &self.edge,
            Source::OpenAi => &self.openai,
            Source::Azure => &self.azure,
            Source::MiniMax => &self.minimax,
            Source::Volc => &self.volc,
        }
    }

    pub fn get_mut(&mut self, s: Source) -> &mut SourceCfg {
        match s {
            Source::System => &mut self.system,
            Source::Local => &mut self.local,
            Source::Edge => &mut self.edge,
            Source::OpenAi => &mut self.openai,
            Source::Azure => &mut self.azure,
            Source::MiniMax => &mut self.minimax,
            Source::Volc => &mut self.volc,
        }
    }

    pub fn speed(&self) -> f32 {
        if self.speed.is_finite() { self.speed.clamp(0.5, 2.0) } else { 1.0 }
    }
}

fn config_path() -> Option<PathBuf> {
    crate::state::data_dir().map(|d| d.join("tts.json"))
}

pub fn load() -> TtsConfig {
    config_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// 保存朗读设置。里面有 Key，Unix 上只允许自己读写。
pub fn store(cfg: &TtsConfig) -> std::io::Result<()> {
    let Some(path) = config_path() else { return Ok(()) };
    let bytes = serde_json::to_vec_pretty(cfg).map_err(std::io::Error::other)?;
    crate::state::write_private(&path, &bytes)
}

// ---------------------------------------------------------------------------
// 错误

#[derive(Debug, Clone, PartialEq)]
pub enum TtsError {
    /// 网络不通、超时
    Network(String),
    /// 服务端 5xx、限流
    Server(String),
    Auth,
    Quota,
    Voice(String),
    Missing(&'static str),
    /// 本地 AI 声音的模型还没下载
    NoModel,
    Bad(String),
    Other(String),
}

impl TtsError {
    /// 值得再试一次的错误。
    pub fn retryable(&self) -> bool {
        matches!(self, TtsError::Network(_) | TtsError::Server(_))
    }
}

impl std::fmt::Display for TtsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TtsError::Network(e) => write!(f, "连不上语音服务（{e}）"),
            TtsError::Server(e) => write!(f, "语音服务暂时出错（{e}）"),
            TtsError::Auth => write!(f, "Key 不对或没有权限"),
            TtsError::Quota => write!(f, "余额不足或超出额度"),
            TtsError::Voice(e) => write!(f, "这个音色用不了（{e}）"),
            TtsError::Missing(what) => write!(f, "还没有填写 {what}"),
            TtsError::NoModel => write!(f, "还没有下载模型（在「声音…」里点“下载模型”）"),
            TtsError::Bad(e) => write!(f, "请求被拒绝（{e}）"),
            TtsError::Other(e) => write!(f, "{e}"),
        }
    }
}

/// 语速 → 百分比增减（Edge / Azure / 豆包）。
pub fn speed_percent(speed: f32) -> i32 {
    ((speed - 1.0) * 100.0).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(v: &[Sentence]) -> Vec<&str> {
        v.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn split_on_ends_and_quotes() {
        let s = split("第一回 灵根育孕", &["悟空道：“师父！我去也。”说罢便走。", "……", "他想了想……又回来了？！"]);
        assert_eq!(
            texts(&s),
            ["第一回 灵根育孕", "悟空道：“师父！", "我去也。”", "说罢便走。", "他想了想……", "又回来了？！"]
        );
        // “……”单独成段、没有字：不跨段并入，直接丢掉
        assert_eq!(s[0].para, TITLE);
        assert_eq!((s[1].para, s[1].start, s[1].end), (0, 0, 8));
        assert_eq!((s[2].para, s[2].start, s[2].end), (0, 8, 13));
        assert_eq!((s[4].para, s[4].start), (2, 0));
    }

    #[test]
    fn pure_punctuation_merges_into_previous() {
        let s = split("", &["走吧。……“”"]);
        assert_eq!(texts(&s), ["走吧。……“”"]);
        assert_eq!((s[0].start, s[0].end), (0, 7));
    }

    #[test]
    fn trims_and_ranges_are_chars() {
        let s = split("", &["  你好。 再见。  "]);
        assert_eq!(texts(&s), ["你好。", "再见。"]);
        assert_eq!((s[0].start, s[0].end, s[1].start, s[1].end), (2, 5, 6, 9));
    }

    #[test]
    fn long_sentence_cut_at_comma() {
        let long = format!("{}，{}，结束。", "甲".repeat(160), "乙".repeat(20));
        let s = split("", &[&long]);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].text.chars().count(), 161);
        let none = "丙".repeat(650);
        let s = split("", &[&none]);
        assert_eq!(s.iter().map(|x| x.end - x.start).collect::<Vec<_>>(), [300, 300, 50]);
    }

    #[test]
    fn config_defaults_and_roundtrip() {
        let mut c = TtsConfig::default();
        assert_eq!(c.source, Source::Edge);
        assert!(c.fallback);
        c.minimax.key = " k ".into();
        let f = c.get(Source::MiniMax).filled(Source::MiniMax);
        assert_eq!((f.key.as_str(), f.base.as_str(), f.model.as_str()), ("k", "https://api.minimax.cn", "speech-2.8-turbo"));
        let back: TtsConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        let partial: TtsConfig = serde_json::from_str(r#"{"source":"Volc","speed":9}"#).unwrap();
        assert_eq!(partial.source, Source::Volc);
        assert_eq!(partial.speed(), 2.0);
        assert!(partial.fallback);
    }

    #[test]
    fn english_sentences_and_voices() {
        let s = split("", &["Mr. Holmes sat down. It was 3.14 a.m. in St. Mary's... \"Really?\" he said. J. R. R. Tolkien wrote it."]);
        assert_eq!(texts(&s), ["Mr. Holmes sat down.", "It was 3.14 a.m. in St. Mary's...", "\"Really?\"", "he said.", "J. R. R. Tolkien wrote it."]);
        assert!(is_english("He said: \"Go!\""));
        assert!(!is_english("他说 OK。"));
        assert!(!is_english("……"));
        let f = SourceCfg::default().filled(Source::Edge);
        assert_eq!((f.voice.as_str(), f.voice_en.as_str()), ("zh-CN-XiaoxiaoNeural", "en-US-AvaNeural"));
        // 没有英文默认音色的：跟中文音色走
        let c = SourceCfg { voice: "alloy".into(), ..Default::default() };
        assert_eq!(c.filled(Source::OpenAi).voice_en, "alloy");
        assert_eq!(SourceCfg::default().filled(Source::OpenAi).voice_en, "FunAudioLLM/CosyVoice2-0.5B:anna");
    }

    #[test]
    fn speed_mapping() {
        assert_eq!(speed_percent(1.0), 0);
        assert_eq!(speed_percent(0.5), -50);
        assert_eq!(speed_percent(2.0), 100);
        assert_eq!(speed_percent(1.25), 25);
    }
}

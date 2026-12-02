//! 双语对照：把段落翻译成另一种语言（外文 → 简体中文，中文 → 英文）。
//!
//! 两种翻译：
//! - 系统翻译（macOS）：启动随 app 打包的小助手 `nr-translate`（helpers/translate.swift），
//!   用苹果自带的翻译，离线、免费；第一次要在系统设置里下载语言包。
//! - AI：OpenAI 兼容的对话接口（硅基流动、DeepSeek 等），自己填 Key，按字数付费。
//!
//! 后台线程一次翻一批段落；译文按“翻译方式 + 目标语言 + 原文”的哈希存到
//! `data_dir/translations/<书的编号>.json`，同一段只翻一次，改净化/繁简设置也不会丢。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// 设置

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Engine {
    System,
    Ai,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranslateConfig {
    pub engine: Engine,
    /// OpenAI 兼容接口地址（到 /v1 为止）
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self {
            engine: if cfg!(target_os = "macos") { Engine::System } else { Engine::Ai },
            base_url: "https://api.siliconflow.cn/v1".into(),
            api_key: String::new(),
            model: "deepseek-ai/DeepSeek-V3".into(),
        }
    }
}

impl TranslateConfig {
    /// 译文缓存里区分不同翻译方式（换了模型就重新翻）。
    pub fn tag(&self) -> String {
        match self.engine {
            Engine::System => "system".into(),
            Engine::Ai => format!("ai:{}", self.model.trim()),
        }
    }
}

fn config_path() -> Option<PathBuf> {
    crate::state::data_dir().map(|d| d.join("translate.json"))
}

pub fn load() -> TranslateConfig {
    config_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// 里面有 Key，只允许自己读写。
pub fn store(cfg: &TranslateConfig) -> std::io::Result<()> {
    let Some(path) = config_path() else { return Ok(()) };
    let bytes = serde_json::to_vec_pretty(cfg).map_err(std::io::Error::other)?;
    crate::state::write_private(&path, &bytes)
}

// ---------------------------------------------------------------------------
// 翻什么、翻成什么

/// 这一段要翻成什么语言；没有文字（插图、分隔线）就不翻。
pub fn target_for(text: &str) -> Option<&'static str> {
    if text.starts_with("［插图") && text.ends_with('］') {
        return None;
    }
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    if letters < 2 {
        return None;
    }
    let cjk = text.chars().filter(|&c| ('\u{3400}'..='\u{9FFF}').contains(&c) || ('\u{F900}'..='\u{FAFF}').contains(&c)).count();
    Some(if cjk * 3 > letters { "en" } else { "zh-Hans" })
}

/// 缓存用的键（FNV-1a，跨版本稳定）。
pub fn key(tag: &str, target: &str, text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in tag.bytes().chain([0]).chain(target.bytes()).chain([0]).chain(text.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

// ---------------------------------------------------------------------------
// 译文缓存

#[derive(Default)]
pub struct Cache {
    pub book: Option<String>,
    map: HashMap<String, String>,
    dirty: bool,
}

impl Cache {
    fn path(book: &str) -> Option<PathBuf> {
        if cfg!(test) {
            return None;
        }
        crate::state::data_dir().map(|d| d.join("translations").join(format!("{book}.json")))
    }

    /// 换书时调用：先存旧书，再读新书。
    pub fn switch(&mut self, book: &str) {
        if self.book.as_deref() == Some(book) {
            return;
        }
        self.save();
        self.map = Self::path(book)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        self.book = Some(book.to_string());
        self.dirty = false;
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(String::as_str)
    }

    pub fn insert(&mut self, key: String, text: String) {
        self.map.insert(key, text);
        self.dirty = true;
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        if let Some(path) = self.book.as_deref().and_then(Self::path) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let tmp = path.with_extension("json.tmp");
            if let Ok(bytes) = serde_json::to_vec(&self.map)
                && std::fs::write(&tmp, bytes).is_ok()
            {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        self.dirty = false;
    }
}

// ---------------------------------------------------------------------------
// 错误

#[derive(Clone, Debug, PartialEq)]
pub enum TrError {
    /// 系统翻译的语言包还没下载（缺的语言对，如 "zh-Hant:en"）
    NotInstalled(Option<String>),
    /// 系统不支持（太旧、不是 macOS、缺少小助手）
    Unsupported(String),
    /// AI 没填 Key / 地址 / 模型
    Missing(&'static str),
    Auth,
    Network(String),
    Other(String),
}

impl TrError {
    pub fn message(&self) -> String {
        match self {
            TrError::NotInstalled(_) => "系统翻译第一次用要下载语言包（只要下载一次，之后不联网也能翻）。点“下载语言包”，在弹出的窗口里点“下载”。".into(),
            TrError::Unsupported(m) => format!("用不了系统翻译：{m}。可以在“翻译设置”里改用 AI 翻译。"),
            TrError::Missing(what) => format!("AI 翻译还没填{what}，请到“翻译设置”里填好。"),
            TrError::Auth => "AI 翻译的 Key 不对或已失效，请到“翻译设置”里检查。".into(),
            TrError::Network(m) => format!("连不上翻译服务（{m}），检查网络后点“重试”。"),
            TrError::Other(m) => format!("翻译出错了：{m}"),
        }
    }
}

// ---------------------------------------------------------------------------
// 后台翻译线程

pub struct Job {
    pub id: u64,
    pub target: &'static str,
    pub texts: Vec<String>,
    pub cfg: TranslateConfig,
}

pub struct Done {
    pub id: u64,
    /// 和 `Job.texts` 一一对应；None = 这段没翻出来
    pub result: Result<Vec<Option<String>>, TrError>,
}

pub struct Translator {
    tx: Sender<Job>,
    pub rx: Receiver<Done>,
}

impl Translator {
    pub fn spawn(wake: impl Fn() + Send + 'static) -> Translator {
        let (tx, jobs) = mpsc::channel::<Job>();
        let (done_tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut helper: Option<Helper> = None;
            while let Ok(job) = jobs.recv() {
                let result = match job.cfg.engine {
                    Engine::System => system(&mut helper, job.target, &job.texts),
                    Engine::Ai => ai(&job.cfg, job.target, &job.texts),
                };
                if done_tx.send(Done { id: job.id, result }).is_err() {
                    break;
                }
                wake();
            }
        });
        Translator { tx, rx }
    }

    pub fn send(&self, job: Job) {
        let _ = self.tx.send(job);
    }
}

// ---------------------------------------------------------------------------
// 系统翻译（macOS 小助手）

struct Helper {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 找小助手：环境变量 → 可执行文件旁边（.app 的 Contents/MacOS）→（调试构建）仓库 target/。
fn helper_path() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("NOVEL_READER_TRANSLATE") {
        dirs.push(PathBuf::from(d));
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) {
        dirs.push(d);
    }
    if cfg!(debug_assertions) {
        dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    }
    dirs.into_iter().map(|d| d.join("nr-translate")).find(|p| p.is_file())
}

/// 打开下载语言包的小窗口（系统自己的下载对话框），等它关掉。默认英语↔简体中文，`extra` 是另外缺的语言对。
/// 返回 true 表示都装好了。
pub fn download_packs(extra: Option<&str>) -> bool {
    let Some(path) = helper_path() else { return false };
    let mut cmd = Command::new(path);
    cmd.arg("--download").args(extra).stdin(Stdio::null()).stderr(Stdio::null());
    cmd.output().is_ok_and(|o| o.status.success())
}

fn system(helper: &mut Option<Helper>, target: &str, texts: &[String]) -> Result<Vec<Option<String>>, TrError> {
    if !cfg!(target_os = "macos") {
        return Err(TrError::Unsupported("系统翻译只在 macOS 上有".into()));
    }
    // 小助手意外退出时重启一次
    for attempt in 0..2 {
        if helper.is_none() {
            let path = helper_path().ok_or_else(|| TrError::Unsupported("找不到系统翻译组件，请重新下载完整的安装包".into()))?;
            let mut child = Command::new(path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| TrError::Unsupported(format!("系统翻译组件启动失败（{e}），可能需要 macOS 26 或更新版本")))?;
            let stdin = child.stdin.take().unwrap();
            let stdout = BufReader::new(child.stdout.take().unwrap());
            *helper = Some(Helper { child, stdin, stdout });
        }
        let h = helper.as_mut().unwrap();
        let line = json!({ "id": 1, "to": target, "texts": texts }).to_string();
        let mut reply = String::new();
        let ok = writeln!(h.stdin, "{line}").and_then(|_| h.stdin.flush()).is_ok()
            && h.stdout.read_line(&mut reply).is_ok_and(|n| n > 0);
        if !ok {
            *helper = None;
            if attempt == 0 {
                continue;
            }
            return Err(TrError::Unsupported("系统翻译组件意外退出，可能需要 macOS 26 或更新版本".into()));
        }
        return parse_helper_reply(&reply, texts.len());
    }
    unreachable!()
}

fn parse_helper_reply(line: &str, n: usize) -> Result<Vec<Option<String>>, TrError> {
    let v: Value = serde_json::from_str(line).map_err(|e| TrError::Other(format!("系统翻译返回了看不懂的内容：{e}")))?;
    if let Some(err) = v["error"].as_str() {
        let detail = v["detail"].as_str().unwrap_or(err).to_string();
        return Err(match err {
            "notInstalled" => TrError::NotInstalled(v["pair"].as_str().map(str::to_string)),
            "unsupported" => TrError::Unsupported(detail),
            "unknownLanguage" => return Ok(vec![None; n]),
            _ => TrError::Other(detail),
        });
    }
    let texts = v["texts"].as_array().ok_or_else(|| TrError::Other("系统翻译没有返回译文".into()))?;
    Ok((0..n).map(|i| texts.get(i).and_then(|t| t.as_str()).map(str::to_string)).collect())
}

// ---------------------------------------------------------------------------
// AI 翻译（OpenAI 兼容的对话接口）

fn language_name(target: &str) -> &'static str {
    if target == "en" { "English" } else { "Simplified Chinese" }
}

pub fn ai_request(cfg: &TranslateConfig, target: &str, texts: &[String]) -> Result<(String, Value), TrError> {
    let base = cfg.base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(TrError::Missing("接口地址"));
    }
    if cfg.api_key.trim().is_empty() {
        return Err(TrError::Missing(" Key"));
    }
    if cfg.model.trim().is_empty() {
        return Err(TrError::Missing("模型"));
    }
    let lang = language_name(target);
    let system = format!(
        "You are a professional literary translator. Translate every paragraph the user sends into {lang}. \
         Each input paragraph starts with a marker like [3]. Output the translation of each paragraph starting with \
         the same marker, in the same order, one marker per paragraph. Keep the tone and style. Output only the translations."
    );
    let user: Vec<String> = texts.iter().enumerate().map(|(i, t)| format!("[{}] {t}", i + 1)).collect();
    let body = json!({
        "model": cfg.model.trim(),
        "temperature": 0.3,
        "stream": false,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user.join("\n\n") },
        ],
    });
    Ok((format!("{base}/chat/completions"), body))
}

/// 按 “[n]” 标记把回复切回各段。
pub fn parse_numbered(content: &str, n: usize) -> Vec<Option<String>> {
    static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*\[(\d+)\]\s?").unwrap());
    let marks: Vec<(usize, usize, usize)> = MARK
        .captures_iter(content)
        .filter_map(|c| {
            let m = c.get(0)?;
            Some((c[1].parse::<usize>().ok()?, m.start(), m.end()))
        })
        .collect();
    let mut out = vec![None; n];
    for (k, &(num, _, end)) in marks.iter().enumerate() {
        let stop = marks.get(k + 1).map_or(content.len(), |m| m.1);
        let text = content[end..stop].trim();
        if (1..=n).contains(&num) && !text.is_empty() && out[num - 1].is_none() {
            out[num - 1] = Some(text.to_string());
        }
    }
    out
}

fn ai(cfg: &TranslateConfig, target: &str, texts: &[String]) -> Result<Vec<Option<String>>, TrError> {
    let (url, body) = ai_request(cfg, target, texts)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();
    let mut resp = agent
        .post(&url)
        .header("Authorization", &format!("Bearer {}", cfg.api_key.trim()))
        .send_json(&body)
        .map_err(|e| TrError::Network(e.to_string()))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().with_config().limit(16 << 20).read_to_string().map_err(|e| TrError::Network(e.to_string()))?;
    match status {
        200..=299 => {}
        401 | 403 => return Err(TrError::Auth),
        402 => return Err(TrError::Other("余额不足".into())),
        429 => return Err(TrError::Other("请求太频繁或额度用完了，过一会儿再试".into())),
        _ => {
            let msg: String = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().or(v["message"].as_str()).map(str::to_string))
                .unwrap_or(text)
                .chars()
                .take(200)
                .collect();
            return Err(TrError::Other(format!("HTTP {status}：{msg}")));
        }
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| TrError::Other(format!("返回内容看不懂：{e}")))?;
    let content = v["choices"][0]["message"]["content"].as_str().ok_or_else(|| TrError::Other("没有返回译文".into()))?;
    Ok(parse_numbered(content, texts.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        assert_eq!(target_for("Alice was beginning to get very tired."), Some("zh-Hans"));
        assert_eq!(target_for("花果山上有一塊仙石。"), Some("en"));
        assert_eq!(target_for("在 Git 里用 master 分支"), Some("en"));
        assert_eq!(target_for("［插图：石猴］"), None);
        assert_eq!(target_for("——————"), None);
        assert_eq!(target_for("1."), None);
    }

    #[test]
    fn keys_are_stable() {
        assert_eq!(key("system", "en", "你好"), key("system", "en", "你好"));
        assert_ne!(key("system", "en", "你好"), key("ai:x", "en", "你好"));
        // 改了算法就会让已存的译文全部失效：这个值不能变
        assert_eq!(key("", "", ""), "08328807b4eb6fed");
    }

    #[test]
    fn numbered_reply() {
        let r = parse_numbered("[1] 爱丽丝累了。\n\n[2] 她在想\n第二行\n[3]   \n[9] 多余", 3);
        assert_eq!(r, vec![Some("爱丽丝累了。".into()), Some("她在想\n第二行".into()), None]);
        assert_eq!(parse_numbered("没有标记", 2), vec![None, None]);
    }

    #[test]
    fn ai_request_shape() {
        let mut cfg = TranslateConfig { api_key: "k".into(), base_url: "https://api.example.com/v1/".into(), ..Default::default() };
        let (url, body) = ai_request(&cfg, "zh-Hans", &["Hello".into(), "World".into()]).unwrap();
        assert_eq!(url, "https://api.example.com/v1/chat/completions");
        assert_eq!(body["messages"][1]["content"], "[1] Hello\n\n[2] World");
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("Simplified Chinese"));
        cfg.api_key.clear();
        assert_eq!(ai_request(&cfg, "en", &[]).unwrap_err(), TrError::Missing(" Key"));
    }

    #[test]
    fn helper_replies() {
        assert_eq!(parse_helper_reply(r#"{"id":1,"texts":["甲","乙"]}"#, 2).unwrap(), vec![Some("甲".into()), Some("乙".into())]);
        assert_eq!(parse_helper_reply(r#"{"id":1,"error":"notInstalled"}"#, 1).unwrap_err(), TrError::NotInstalled(None));
        assert_eq!(
            parse_helper_reply(r#"{"id":1,"error":"notInstalled","pair":"zh-Hant:en"}"#, 1).unwrap_err(),
            TrError::NotInstalled(Some("zh-Hant:en".into()))
        );
        assert_eq!(parse_helper_reply(r#"{"id":1,"error":"unknownLanguage"}"#, 2).unwrap(), vec![None, None]);
        assert!(matches!(parse_helper_reply(r#"{"id":1,"error":"unsupported","detail":"旧"}"#, 1), Err(TrError::Unsupported(d)) if d == "旧"));
    }

    /// 需要先编译小助手：./scripts/build-translate-helper.sh，并下载好语言包
    #[test]
    #[ignore]
    fn live_system() {
        let mut h = None;
        let r = system(&mut h, "zh-Hans", &["Alice was beginning to get very tired.".into()]);
        println!("{r:?}");
    }
}

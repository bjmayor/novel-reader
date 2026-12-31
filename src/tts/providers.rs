//! 各家声音：一句文字 → 可播放的音频字节（mp3 / wav）。
//!
//! 请求拼装和响应解析写成纯函数，便于不联网测试。

use std::io::Write;
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};

use super::{Source, SourceCfg, TtsConfig, TtsError, speed_percent};

/// 音色：id 用于请求，name 给人看；`en` 表示英文音色。
#[derive(Debug, Clone, PartialEq)]
pub struct Voice {
    pub id: String,
    pub name: String,
    pub en: bool,
}

fn v(id: &str, name: &str) -> Voice {
    Voice { id: id.into(), name: name.into(), en: id.starts_with("en-") }
}

/// 不联网也能列出的英文音色（系统声音要读本机列表）。
pub fn builtin_voices_en(src: Source) -> Vec<Voice> {
    match src {
        Source::Edge | Source::Azure => vec![
            v("en-US-AvaNeural", "Ava（女，美国）"),
            v("en-US-AndrewNeural", "Andrew（男，美国）"),
            v("en-US-EmmaNeural", "Emma（女，美国）"),
            v("en-US-BrianNeural", "Brian（男，美国）"),
            v("en-US-JennyNeural", "Jenny（女，美国）"),
            v("en-US-GuyNeural", "Guy（男，美国）"),
            v("en-GB-SoniaNeural", "Sonia（女，英国）"),
            v("en-GB-RyanNeural", "Ryan（男，英国）"),
            v("en-AU-NatashaNeural", "Natasha（女，澳大利亚）"),
        ],
        Source::Local => vec![
            v("en-us-f", "美国女声"),
            v("en-us-f2", "美国女声 2"),
            v("en-us-m", "美国男声"),
            v("en-us-m2", "美国男声 2"),
            v("en-gb-f", "英国女声"),
            v("en-gb-m", "英国男声"),
            v("en-gb-m2", "英国男声 2"),
            v("en-gb-m3", "英国男声 3"),
            v("en-au-m", "澳大利亚男声"),
            v("en-intl-f", "国际口音女声"),
            v("en-intl-m", "国际口音男声"),
        ],
        _ => Vec::new(),
    }
}

/// 不联网也能列出的推荐音色。
pub fn builtin_voices(src: Source, c: &SourceCfg) -> Vec<Voice> {
    match src {
        Source::System => Vec::new(),
        // 模型里中文只有这一个
        Source::Local => vec![v("zh", "中文女声")],
        Source::Edge | Source::Azure => vec![
            v("zh-CN-XiaoxiaoNeural", "晓晓（女，温暖）"),
            v("zh-CN-XiaoyiNeural", "晓伊（女，活泼）"),
            v("zh-CN-YunjianNeural", "云健（男，激昂）"),
            v("zh-CN-YunxiNeural", "云希（男，阳光）"),
            v("zh-CN-YunxiaNeural", "云夏（男，少年）"),
            v("zh-CN-YunyangNeural", "云扬（男，新闻）"),
            v("zh-CN-liaoning-XiaobeiNeural", "晓北（女，东北话）"),
            v("zh-CN-shaanxi-XiaoniNeural", "晓妮（女，陕西话）"),
            v("zh-TW-HsiaoChenNeural", "曉臻（女，台湾）"),
            v("zh-TW-YunJheNeural", "雲哲（男，台湾）"),
            v("zh-HK-HiuMaanNeural", "曉曼（女，粤语）"),
            v("zh-HK-WanLungNeural", "雲龍（男，粤语）"),
        ],
        Source::OpenAi => {
            let m = c.filled(src).model;
            if m.starts_with("FunAudioLLM/CosyVoice2") {
                [
                    ("anna", "沉稳女声"),
                    ("bella", "激情女声"),
                    ("claire", "温柔女声"),
                    ("diana", "欢快女声"),
                    ("alex", "沉稳男声"),
                    ("benjamin", "低沉男声"),
                    ("charles", "磁性男声"),
                    ("david", "欢快男声"),
                ]
                .iter()
                .map(|(id, n)| v(&format!("{m}:{id}"), &format!("{id}（{n}）")))
                .collect()
            } else {
                ["alloy", "ash", "coral", "echo", "fable", "nova", "onyx", "sage", "shimmer"]
                    .iter()
                    .map(|id| v(id, id))
                    .collect()
            }
        }
        Source::MiniMax => vec![
            v("male-qn-qingse", "青涩青年"),
            v("male-qn-jingying", "精英青年"),
            v("male-qn-badao", "霸道青年"),
            v("female-shaonv", "少女"),
            v("female-yujie", "御姐"),
            v("female-chengshu", "成熟女性"),
            v("presenter_male", "男性主持人"),
            v("presenter_female", "女性主持人"),
            v("audiobook_male_1", "男性有声书 1"),
            v("audiobook_male_2", "男性有声书 2"),
            v("audiobook_female_1", "女性有声书 1"),
            v("audiobook_female_2", "女性有声书 2"),
        ],
        Source::Volc => {
            if c.filled(src).resource.starts_with("seed-tts-1") {
                vec![
                    v("zh_female_shuangkuaisisi_moon_bigtts", "爽快思思"),
                    v("zh_male_wennuanahu_moon_bigtts", "温暖阿虎"),
                    v("zh_female_wanwanxiaohe_moon_bigtts", "湾湾小何"),
                ]
            } else {
                vec![
                    v("zh_female_wenroushunv_uranus_bigtts", "温柔淑女"),
                    v("zh_male_xuanyijieshuo_uranus_bigtts", "悬疑解说"),
                    v("zh_male_cixingjieshuonan_uranus_bigtts", "磁性解说男声"),
                ]
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 合成器：每个合成线程一个，Edge 连接在里面复用

pub struct Synth {
    agent: ureq::Agent,
    edge: Option<msedge_tts::tts::client::MSEdgeTTSClient<TcpStream>>,
    /// 本地 AI 声音的模型，第一次用到时加载
    local: Option<super::local::Local>,
}

impl Default for Synth {
    fn default() -> Self {
        Self::new()
    }
}

impl Synth {
    pub fn new() -> Self {
        // 依赖里同时有两套 TLS 加密实现，rustls 要求先指定用哪套
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self { agent: agent(), edge: None, local: None }
    }

    pub fn synthesize(&mut self, cfg: &TtsConfig, src: Source, text: &str) -> Result<Vec<u8>, TtsError> {
        let mut c = cfg.get(src).filled(src);
        // 英文句子用英文音色（中文音色读英文有口音）
        if super::is_english(text) {
            c.voice = std::mem::take(&mut c.voice_en);
        }
        let speed = cfg.speed();
        match src {
            Source::System => system::synthesize(&c.voice, text, speed),
            Source::Local => self.local(&c.voice, text, speed),
            Source::Edge => self.edge(&c.voice, text, speed),
            Source::OpenAi => {
                need(&c.key, "API Key")?;
                let (url, body) = openai_request(&c, text, speed);
                let r = post(&self.agent, &url, &[("Authorization", format!("Bearer {}", c.key))], "application/json", body.to_string().into_bytes())?;
                audio_or_error(r)
            }
            Source::Azure => {
                need(&c.key, "Key")?;
                let url = format!("https://{}.tts.speech.microsoft.com/cognitiveservices/v1", c.region);
                let headers = [
                    ("Ocp-Apim-Subscription-Key", c.key.clone()),
                    ("X-Microsoft-OutputFormat", "audio-24khz-48kbitrate-mono-mp3".into()),
                    ("User-Agent", "novel-reader".into()),
                ];
                let r = post(&self.agent, &url, &headers, "application/ssml+xml", azure_ssml(&c.voice, text, speed).into_bytes())?;
                audio_or_error(r)
            }
            Source::MiniMax => {
                need(&c.key, "API Key")?;
                let url = format!("{}/v1/t2a_v2", c.base);
                let r = post(&self.agent, &url, &[("Authorization", format!("Bearer {}", c.key))], "application/json", minimax_body(&c, text, speed).to_string().into_bytes())?;
                check_status(&r)?;
                minimax_parse(&r.body)
            }
            Source::Volc => {
                need(&c.key, "API Key")?;
                let headers = [
                    ("X-Api-Key", c.key.clone()),
                    ("X-Api-Resource-Id", c.resource.clone()),
                    ("X-Api-Request-Id", crate::state::new_id(std::path::Path::new(text))),
                ];
                let r = post(&self.agent, VOLC_URL, &headers, "application/json", volc_body(&c, text, speed).to_string().into_bytes())?;
                // 出错时回复里通常也有 code/message，能认出来就用它，否则按 HTTP 状态码说
                match volc_parse(&r.body) {
                    Err(TtsError::Other(_)) if r.status != 200 => Err(status_error(&r)),
                    x => x,
                }
            }
        }
    }

    fn local(&mut self, voice: &str, text: &str, speed: f32) -> Result<Vec<u8>, TtsError> {
        let dir = super::local::model_dir().ok_or(TtsError::NoModel)?;
        // 模型删了、换了目录：丢掉旧的重新加载
        if self.local.as_ref().is_some_and(|l| l.dir() != dir || !super::local::installed()) {
            self.local = None;
        }
        let model = match &mut self.local {
            Some(m) => m,
            slot => slot.insert(super::local::Local::load(&dir)?),
        };
        model.synthesize(voice, text, speed)
    }

    fn edge(&mut self, voice: &str, text: &str, speed: f32) -> Result<Vec<u8>, TtsError> {
        let cfg = msedge_tts::tts::SpeechConfig {
            voice_name: edge_voice_name(voice),
            audio_format: "audio-24khz-48kbitrate-mono-mp3".into(),
            pitch: 0,
            rate: speed_percent(speed),
            volume: 0,
        };
        let text = xml_escape(text);
        let mut last = String::new();
        // 连接可能已被服务器关掉：失败就重连再试一次
        for _ in 0..2 {
            let mut client = match self.edge.take() {
                Some(c) => c,
                None => msedge_tts::tts::client::connect().map_err(|e| TtsError::Network(e.to_string()))?,
            };
            match client.synthesize(&text, &cfg) {
                Ok(a) if !a.audio_bytes.is_empty() => {
                    self.edge = Some(client);
                    return Ok(a.audio_bytes);
                }
                Ok(_) => {
                    self.edge = Some(client);
                    return Err(TtsError::Voice(voice.to_string()));
                }
                Err(e) => last = e.to_string(),
            }
        }
        Err(TtsError::Network(last))
    }
}

fn need(v: &str, what: &'static str) -> Result<(), TtsError> {
    if v.is_empty() { Err(TtsError::Missing(what)) } else { Ok(()) }
}

/// 在线音色列表（系统 / Azure / MiniMax 支持）；其它来源返回内置推荐。
pub fn voices(cfg: &TtsConfig, src: Source) -> Result<Vec<Voice>, TtsError> {
    let c = cfg.get(src).filled(src);
    match src {
        Source::System => system::voices(),
        Source::Azure => {
            need(&c.key, "Key")?;
            let url = format!("https://{}.tts.speech.microsoft.com/cognitiveservices/voices/list", c.region);
            let r = get(&agent(), &url, &[("Ocp-Apim-Subscription-Key", c.key.clone())])?;
            check_status(&r)?;
            azure_voices(&r.body)
        }
        Source::MiniMax => {
            need(&c.key, "API Key")?;
            let url = format!("{}/v1/get_voice", c.base);
            let r = post(&agent(), &url, &[("Authorization", format!("Bearer {}", c.key))], "application/json", br#"{"voice_type":"system"}"#.to_vec())?;
            check_status(&r)?;
            minimax_voices(&r.body)
        }
        _ => Ok(builtin_voices(src, &c)),
    }
}

// ---------------------------------------------------------------------------
// HTTP

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(40)))
        .build()
        .into()
}

pub struct Reply {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

fn net_error(e: ureq::Error) -> TtsError {
    match e {
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Tls(_) => TtsError::Network(e.to_string()),
        _ => TtsError::Other(e.to_string()),
    }
}

fn finish(mut r: ureq::http::Response<ureq::Body>) -> Result<Reply, TtsError> {
    let status = r.status().as_u16();
    let content_type = r
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let body = r.body_mut().with_config().limit(50 << 20).read_to_vec().map_err(net_error)?;
    Ok(Reply { status, content_type, body })
}

fn post(agent: &ureq::Agent, url: &str, headers: &[(&str, String)], ctype: &str, body: Vec<u8>) -> Result<Reply, TtsError> {
    let mut req = agent.post(url).header("Content-Type", ctype);
    for (k, v) in headers {
        req = req.header(*k, v.as_str());
    }
    finish(req.send(&body[..]).map_err(net_error)?)
}

fn get(agent: &ureq::Agent, url: &str, headers: &[(&str, String)]) -> Result<Reply, TtsError> {
    let mut req = agent.get(url);
    for (k, v) in headers {
        req = req.header(*k, v.as_str());
    }
    finish(req.call().map_err(net_error)?)
}

/// 从错误响应里挑一句能看懂的话。
fn error_text(body: &[u8]) -> String {
    let s = String::from_utf8_lossy(body);
    if let Ok(v) = serde_json::from_str::<Value>(&s) {
        for p in ["/error/message", "/message", "/base_resp/status_msg", "/msg", "/error", "/detail"] {
            if let Some(m) = v.pointer(p).and_then(Value::as_str) {
                return m.to_string();
            }
        }
    }
    s.chars().take(200).collect::<String>().trim().to_string()
}

fn mentions_quota(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    ["balance", "insufficient", "quota", "余额", "欠费", "额度"].iter().any(|k| s.contains(k))
}

pub fn status_error(r: &Reply) -> TtsError {
    let msg = error_text(&r.body);
    match r.status {
        401 | 403 if mentions_quota(&msg) => TtsError::Quota,
        401 | 403 => TtsError::Auth,
        402 => TtsError::Quota,
        429 if mentions_quota(&msg) => TtsError::Quota,
        429 => TtsError::Server(format!("请求太频繁：{msg}")),
        500.. => TtsError::Server(format!("{} {msg}", r.status)),
        _ if mentions_quota(&msg) => TtsError::Quota,
        s => TtsError::Bad(format!("{s} {msg}")),
    }
}

fn check_status(r: &Reply) -> Result<(), TtsError> {
    if (200..300).contains(&r.status) { Ok(()) } else { Err(status_error(r)) }
}

/// 成功就是音频本身；出错时服务商返回 JSON / 文字。
pub fn audio_or_error(r: Reply) -> Result<Vec<u8>, TtsError> {
    check_status(&r)?;
    if r.content_type.contains("json") || r.content_type.starts_with("text/") || r.body.is_empty() {
        let msg = error_text(&r.body);
        return Err(if mentions_quota(&msg) { TtsError::Quota } else { TtsError::Bad(msg) });
    }
    Ok(r.body)
}

// ---------------------------------------------------------------------------
// 各家请求与解析

pub fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            _ => o.push(c),
        }
    }
    o
}

/// `zh-CN-XiaoxiaoNeural` → Edge 要的全名。已是全名的原样返回。
pub fn edge_voice_name(short: &str) -> String {
    if short.contains('(') {
        return short.to_string();
    }
    match short.rsplit_once('-') {
        Some((locale, name)) => format!("Microsoft Server Speech Text to Speech Voice ({locale}, {name})"),
        None => short.to_string(),
    }
}

pub fn openai_request(c: &SourceCfg, text: &str, speed: f32) -> (String, Value) {
    (
        format!("{}/audio/speech", c.base),
        json!({
            "model": c.model,
            "input": text,
            "voice": c.voice,
            "speed": speed.clamp(0.25, 4.0),
            "response_format": "mp3",
        }),
    )
}

pub fn azure_ssml(voice: &str, text: &str, speed: f32) -> String {
    let lang = voice.get(..5).filter(|l| l.contains('-')).unwrap_or("zh-CN");
    format!(
        "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='{}'><voice name='{}'><prosody rate='{:+}%'>{}</prosody></voice></speak>",
        xml_escape(lang),
        xml_escape(voice),
        speed_percent(speed),
        xml_escape(text)
    )
}

pub fn azure_voices(body: &[u8]) -> Result<Vec<Voice>, TtsError> {
    let list: Vec<Value> = serde_json::from_slice(body).map_err(|e| TtsError::Other(format!("音色列表看不懂：{e}")))?;
    Ok(list
        .iter()
        .filter(|x| x["Locale"].as_str().is_some_and(|l| ["zh", "yue", "wuu", "en-"].iter().any(|p| l.starts_with(p))))
        .filter_map(|x| {
            let id = x["ShortName"].as_str()?;
            let name = x["LocalName"].as_str().unwrap_or(id);
            let gender = match x["Gender"].as_str() {
                Some("Female") => "女",
                Some("Male") => "男",
                _ => "",
            };
            let locale = x["Locale"].as_str().unwrap_or_default();
            Some(v(id, &format!("{name}（{gender}，{locale}）")))
        })
        .collect())
}

pub fn minimax_body(c: &SourceCfg, text: &str, speed: f32) -> Value {
    json!({
        "model": c.model,
        "text": text,
        "stream": false,
        "voice_setting": { "voice_id": c.voice, "speed": speed.clamp(0.5, 2.0), "vol": 1, "pitch": 0 },
        "audio_setting": { "sample_rate": 32000, "bitrate": 128000, "format": "mp3", "channel": 1 },
        "output_format": "hex",
    })
}

fn minimax_error(code: i64, msg: &str) -> TtsError {
    match code {
        1004 | 2049 => TtsError::Auth,
        1008 => TtsError::Quota,
        1002 | 1039 => TtsError::Server(format!("请求太频繁：{msg}")),
        1000 | 1001 | 1024 | 1033 => TtsError::Server(format!("{code} {msg}")),
        _ if msg.contains("voice") => TtsError::Voice(format!("{code} {msg}")),
        _ if mentions_quota(msg) => TtsError::Quota,
        _ => TtsError::Bad(format!("{code} {msg}")),
    }
}

fn base_resp(v: &Value) -> Result<(), TtsError> {
    let code = v.pointer("/base_resp/status_code").and_then(Value::as_i64).unwrap_or(0);
    if code == 0 {
        return Ok(());
    }
    let msg = v.pointer("/base_resp/status_msg").and_then(Value::as_str).unwrap_or_default();
    Err(minimax_error(code, msg))
}

pub fn minimax_parse(body: &[u8]) -> Result<Vec<u8>, TtsError> {
    let v: Value = serde_json::from_slice(body).map_err(|_| TtsError::Other(format!("看不懂服务器的回复：{}", error_text(body))))?;
    base_resp(&v)?;
    let hex = v.pointer("/data/audio").and_then(Value::as_str).unwrap_or_default();
    let audio = hex_decode(hex).ok_or_else(|| TtsError::Other("音频数据损坏".into()))?;
    if audio.is_empty() {
        return Err(TtsError::Other("没有收到音频".into()));
    }
    Ok(audio)
}

pub fn minimax_voices(body: &[u8]) -> Result<Vec<Voice>, TtsError> {
    let v: Value = serde_json::from_slice(body).map_err(|e| TtsError::Other(format!("音色列表看不懂：{e}")))?;
    base_resp(&v)?;
    Ok(v["system_voice"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| {
            let id = x["voice_id"].as_str()?;
            Some(v_named(id, x["voice_name"].as_str()))
        })
        .collect())
}

fn v_named(id: &str, name: Option<&str>) -> Voice {
    match name.filter(|n| !n.is_empty() && *n != id) {
        Some(n) => v(id, n),
        None => v(id, id),
    }
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().as_bytes();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let val = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    s.chunks(2).map(|p| Some(val(p[0])? << 4 | val(p[1])?)).collect()
}

const VOLC_URL: &str = "https://openspeech.bytedance.com/api/v3/tts/unidirectional";

pub fn volc_body(c: &SourceCfg, text: &str, speed: f32) -> Value {
    json!({
        "user": { "uid": "novel-reader" },
        "req_params": {
            "text": text,
            "speaker": c.voice,
            "audio_params": { "format": "mp3", "sample_rate": 24000, "speech_rate": speed_percent(speed).clamp(-50, 100) },
        },
    })
}

/// 豆包 V3：一串连续的 JSON 对象，`data` 是 base64 音频分片，`code=20000000` 结束。
pub fn volc_parse(body: &[u8]) -> Result<Vec<u8>, TtsError> {
    let mut audio = Vec::new();
    let mut done = false;
    for item in serde_json::Deserializer::from_slice(body).into_iter::<Value>() {
        let Ok(item) = item else { break };
        let code = item["code"].as_i64().unwrap_or(0);
        let msg = item["message"].as_str().unwrap_or_default();
        match code {
            0 => {
                if let Some(d) = item["data"].as_str() {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(d)
                        .map_err(|_| TtsError::Other("音频数据损坏".into()))?;
                    audio.extend(bytes);
                }
            }
            20000000 => {
                done = true;
                break;
            }
            45000000 => return Err(TtsError::Voice(format!("音色和资源 ID 不匹配，或没有开通：{msg}"))),
            40402003 => return Err(TtsError::Bad("这句话太长".into())),
            55000000 => return Err(TtsError::Server(msg.to_string())),
            _ if msg.contains("concurrency") => return Err(TtsError::Server(format!("同时请求太多：{msg}"))),
            _ if mentions_quota(msg) => return Err(TtsError::Quota),
            _ if msg.to_ascii_lowercase().contains("key") || msg.contains("auth") => return Err(TtsError::Auth),
            _ => return Err(TtsError::Bad(format!("{code} {msg}"))),
        }
    }
    if audio.is_empty() {
        return Err(TtsError::Other(if done { "没有收到音频".into() } else { format!("看不懂服务器的回复：{}", error_text(body)) }));
    }
    Ok(audio)
}

// ---------------------------------------------------------------------------
// 系统声音：调用系统自带的朗读命令输出 WAV

pub mod system {
    use super::*;

    fn temp_wav() -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!("novel-reader-{}-{}.wav", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
    }

    /// 跑命令（文字从 stdin 进），读出生成的 WAV。
    fn run(mut cmd: Command, stdin: Option<&str>, wav: &std::path::Path) -> Result<Vec<u8>, TtsError> {
        cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // 不弹黑窗
        let mut child = cmd.spawn().map_err(|e| TtsError::Other(format!("找不到系统朗读程序（{e}）")))?;
        if let (Some(t), Some(mut w)) = (stdin, child.stdin.take()) {
            let _ = w.write_all(t.as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| TtsError::Other(e.to_string()))?;
        let audio = std::fs::read(wav);
        let _ = std::fs::remove_file(wav);
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().chars().take(200).collect::<String>();
            return Err(TtsError::Other(format!("系统朗读出错：{err}")));
        }
        audio.map_err(|e| TtsError::Other(format!("系统朗读没有生成音频（{e}）")))
    }

    #[cfg(target_os = "macos")]
    pub fn synthesize(voice: &str, text: &str, speed: f32) -> Result<Vec<u8>, TtsError> {
        let wav = temp_wav();
        let mut cmd = Command::new("/usr/bin/say");
        if !voice.is_empty() {
            cmd.args(["-v", voice]);
        }
        cmd.args(["-r", &format!("{}", (180.0 * speed).round() as i32), "--data-format=LEI16@22050", "-o"]).arg(&wav);
        run(cmd, Some(text), &wav)
    }

    #[cfg(target_os = "macos")]
    pub fn voices() -> Result<Vec<Voice>, TtsError> {
        let out = Command::new("/usr/bin/say").args(["-v", "?"]).output().map_err(|e| TtsError::Other(e.to_string()))?;
        Ok(parse_say_voices(&String::from_utf8_lossy(&out.stdout)))
    }

    #[cfg(windows)]
    fn ps_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    #[cfg(windows)]
    pub fn synthesize(voice: &str, text: &str, speed: f32) -> Result<Vec<u8>, TtsError> {
        let wav = temp_wav();
        let txt = wav.with_extension("txt");
        std::fs::write(&txt, text).map_err(|e| TtsError::Other(e.to_string()))?;
        // SAPI 语速 -10..10，大约 ±10 对应 3 倍 / 三分之一
        let rate = ((speed.ln() / 3f32.ln()) * 10.0).round().clamp(-10.0, 10.0) as i32;
        let select = if voice.is_empty() { String::new() } else { format!("$s.SelectVoice({});", ps_quote(voice)) };
        let script = format!(
            "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; {select} $s.Rate = {rate}; $s.SetOutputToWaveFile({}); $s.Speak([IO.File]::ReadAllText({}, [Text.Encoding]::UTF8)); $s.Dispose()",
            ps_quote(&wav.to_string_lossy()),
            ps_quote(&txt.to_string_lossy()),
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        let r = run(cmd, None, &wav);
        let _ = std::fs::remove_file(&txt);
        r
    }

    #[cfg(windows)]
    pub fn voices() -> Result<Vec<Voice>, TtsError> {
        let script = "Add-Type -AssemblyName System.Speech; (New-Object System.Speech.Synthesis.SpeechSynthesizer).GetInstalledVoices() | ForEach-Object { $_.VoiceInfo.Name + '|' + $_.VoiceInfo.Culture.Name }";
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
        let out = cmd.output().map_err(|e| TtsError::Other(e.to_string()))?;
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().split_once('|'))
            .map(|(n, c)| Voice { en: c.starts_with("en"), ..v(n, &format!("{n}（{c}）")) })
            .collect())
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn synthesize(voice: &str, text: &str, speed: f32) -> Result<Vec<u8>, TtsError> {
        let wav = temp_wav();
        let args = |c: &mut Command| {
            c.args(["-v", if voice.is_empty() { "cmn" } else { voice }, "-s", &format!("{}", (175.0 * speed).round() as i32), "--stdin", "-w"])
                .arg(&wav);
        };
        let mut cmd = Command::new("espeak-ng");
        args(&mut cmd);
        match run(cmd, Some(text), &wav) {
            Err(TtsError::Other(e)) if e.starts_with("找不到") => {
                let mut cmd = Command::new("espeak");
                args(&mut cmd);
                run(cmd, Some(text), &wav).map_err(|_| TtsError::Other("没找到系统朗读程序，请安装 espeak-ng，或改用 Edge 在线声音".into()))
            }
            r => r,
        }
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn voices() -> Result<Vec<Voice>, TtsError> {
        Ok(vec![v("cmn", "普通话"), v("yue", "粤语"), v("en-us", "英语（美国）"), v("en-gb", "英语（英国）")])
    }

    /// 解析 `say -v ?`：`名字   zh_CN    # 示例句`，只留中文和英文。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn parse_say_voices(out: &str) -> Vec<Voice> {
        out.lines()
            .filter_map(|l| {
                let (head, _) = l.split_once('#')?;
                let head = head.trim_end();
                let (name, locale) = head.rsplit_once(char::is_whitespace)?;
                let (name, locale) = (name.trim(), locale.trim());
                let zh = locale.starts_with("zh") || locale.starts_with("yue");
                let en = locale.starts_with("en_");
                // “Eddy (中文（中国大陆）)” → “Eddy（普通话）”
                let short = name.split_once(" (").map_or(name, |(n, _)| n);
                ((zh || en) && !name.is_empty()).then(|| Voice { en, ..v(name, &format!("{short}（{}）", locale_label(locale))) })
            })
            .collect()
    }

    fn locale_label(l: &str) -> &str {
        match l {
            "zh_CN" => "普通话",
            "zh_TW" => "台湾",
            "zh_HK" => "粤语",
            "en_US" => "美国",
            "en_GB" => "英国",
            "en_AU" => "澳大利亚",
            "en_IE" => "爱尔兰",
            "en_IN" => "印度",
            "en_ZA" => "南非",
            _ => l,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(src: Source) -> SourceCfg {
        SourceCfg { key: "k".into(), ..Default::default() }.filled(src)
    }

    #[test]
    fn edge_names_and_escape() {
        assert_eq!(edge_voice_name("zh-CN-XiaoxiaoNeural"), "Microsoft Server Speech Text to Speech Voice (zh-CN, XiaoxiaoNeural)");
        assert_eq!(
            edge_voice_name("zh-CN-liaoning-XiaobeiNeural"),
            "Microsoft Server Speech Text to Speech Voice (zh-CN-liaoning, XiaobeiNeural)"
        );
        assert_eq!(xml_escape("a<b>&'\""), "a&lt;b&gt;&amp;&apos;&quot;");
    }

    #[test]
    fn openai_and_azure_requests() {
        let (url, body) = openai_request(&filled(Source::OpenAi), "你好", 1.5);
        assert_eq!(url, "https://api.siliconflow.cn/v1/audio/speech");
        assert_eq!(body["model"], "FunAudioLLM/CosyVoice2-0.5B");
        assert_eq!(body["voice"], "FunAudioLLM/CosyVoice2-0.5B:anna");
        assert_eq!(body["speed"], 1.5);
        assert_eq!(body["input"], "你好");

        let ssml = azure_ssml("zh-CN-YunxiNeural", "他说<走>", 0.8);
        assert!(ssml.contains("xml:lang='zh-CN'"));
        assert!(ssml.contains("<voice name='zh-CN-YunxiNeural'><prosody rate='-20%'>他说&lt;走&gt;</prosody>"));
        let list = r#"[{"ShortName":"zh-CN-XiaoxiaoNeural","LocalName":"晓晓","Gender":"Female","Locale":"zh-CN"},
                        {"ShortName":"en-US-AvaNeural","LocalName":"Ava","Gender":"Female","Locale":"en-US"}]"#.as_bytes();
        assert_eq!(azure_voices(list).unwrap(), vec![v("zh-CN-XiaoxiaoNeural", "晓晓（女，zh-CN）"), v("en-US-AvaNeural", "Ava（女，en-US）")]);
    }

    #[test]
    fn openai_errors() {
        let ok = Reply { status: 200, content_type: "audio/mpeg".into(), body: vec![1, 2] };
        assert_eq!(audio_or_error(ok).unwrap(), vec![1, 2]);
        let auth = Reply { status: 401, content_type: "application/json".into(), body: r#"{"message":"Invalid token"}"#.as_bytes().to_vec() };
        assert_eq!(audio_or_error(auth), Err(TtsError::Auth));
        let poor = Reply { status: 403, content_type: "application/json".into(), body: r#"{"code":30001,"message":"Sorry, your account balance is insufficient"}"#.as_bytes().to_vec() };
        assert_eq!(audio_or_error(poor), Err(TtsError::Quota));
        let busy = Reply { status: 503, content_type: "text/plain".into(), body: b"busy".to_vec() };
        assert!(audio_or_error(busy).unwrap_err().retryable());
        let json200 = Reply { status: 200, content_type: "application/json".into(), body: r#"{"error":{"message":"bad voice"}}"#.as_bytes().to_vec() };
        assert_eq!(audio_or_error(json200), Err(TtsError::Bad("bad voice".into())));
    }

    #[test]
    fn minimax_request_and_parse() {
        let b = minimax_body(&filled(Source::MiniMax), "你好", 3.0);
        assert_eq!(b["model"], "speech-2.8-turbo");
        assert_eq!(b["voice_setting"]["voice_id"], "male-qn-qingse");
        assert_eq!(b["voice_setting"]["speed"], 2.0);
        assert_eq!(b["output_format"], "hex");

        let ok = r#"{"data":{"audio":"49443304ff","status":2},"base_resp":{"status_code":0,"status_msg":"success"}}"#.as_bytes();
        assert_eq!(minimax_parse(ok).unwrap(), vec![0x49, 0x44, 0x33, 0x04, 0xff]);
        let auth = r#"{"data":null,"base_resp":{"status_code":1004,"status_msg":"login fail"}}"#.as_bytes();
        assert_eq!(minimax_parse(auth), Err(TtsError::Auth));
        let poor = r#"{"base_resp":{"status_code":1008,"status_msg":"insufficient balance"}}"#.as_bytes();
        assert_eq!(minimax_parse(poor), Err(TtsError::Quota));
        let limit = r#"{"base_resp":{"status_code":1002,"status_msg":"rate limit"}}"#.as_bytes();
        assert!(minimax_parse(limit).unwrap_err().retryable());
        let bad_hex = r#"{"data":{"audio":"4g"},"base_resp":{"status_code":0}}"#.as_bytes();
        assert!(minimax_parse(bad_hex).is_err());

        let list = r#"{"system_voice":[{"voice_id":"male-qn-qingse","voice_name":"青涩青年音色"},{"voice_id":"x"}],"base_resp":{"status_code":0}}"#.as_bytes();
        assert_eq!(minimax_voices(list).unwrap(), vec![v("male-qn-qingse", "青涩青年音色"), v("x", "x")]);
    }

    #[test]
    fn volc_request_and_parse() {
        let b = volc_body(&filled(Source::Volc), "你好", 0.4);
        assert_eq!(b["req_params"]["speaker"], "zh_female_wenroushunv_uranus_bigtts");
        assert_eq!(b["req_params"]["audio_params"]["speech_rate"], -50);
        assert_eq!(b["req_params"]["audio_params"]["format"], "mp3");

        // AQID = [1,2,3], BAU= = [4,5]
        let ok = r#"{"code":0,"message":"","data":"AQID"}
{"code":0,"message":"","data":null,"sentence":{"text":"x"}}{"code":0,"message":"","data":"BAU="}
{"code":20000000,"message":"ok","data":null}"#.as_bytes();
        assert_eq!(volc_parse(ok).unwrap(), vec![1, 2, 3, 4, 5]);
        let voice = r#"{"code":45000000,"message":"speaker permission denied: get resource id: access denied","data":null}"#.as_bytes();
        assert!(matches!(volc_parse(voice), Err(TtsError::Voice(_))));
        let busy = r#"{"code":55000000,"message":"server error"}"#.as_bytes();
        assert!(volc_parse(busy).unwrap_err().retryable());
        let empty = r#"{"code":20000000,"message":"ok"}"#.as_bytes();
        assert!(volc_parse(empty).is_err());
        assert!(volc_parse(b"<html>").is_err());
    }

    #[test]
    fn builtin_voice_lists() {
        assert!(builtin_voices(Source::Edge, &SourceCfg::default()).iter().any(|x| x.id == "zh-CN-XiaoxiaoNeural"));
        let sf = builtin_voices(Source::OpenAi, &SourceCfg::default());
        assert_eq!(sf[0].id, "FunAudioLLM/CosyVoice2-0.5B:anna");
        let oa = builtin_voices(Source::OpenAi, &SourceCfg { model: "gpt-4o-mini-tts".into(), ..Default::default() });
        assert_eq!(oa[0].id, "alloy");
        let v1 = builtin_voices(Source::Volc, &SourceCfg { resource: "seed-tts-1.0".into(), ..Default::default() });
        assert!(v1[0].id.ends_with("_moon_bigtts"));
    }

    #[test]
    fn say_voice_list() {
        let out = "Albert              en_US    # Hello! My name is Albert.\n\
                   Eddy (中文（中国大陆）)     zh_CN    # 你好！我叫Eddy。\n\
                   Meijia              zh_TW    # 你好，我叫美佳。\n\
                   Tingting            zh_CN    # 你好！我叫婷婷。\n";
        let v = system::parse_say_voices(out);
        assert_eq!(v.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["Albert", "Eddy (中文（中国大陆）)", "Meijia", "Tingting"]);
        assert_eq!(v[3].name, "Tingting（普通话）");
        assert_eq!(v[1].name, "Eddy（普通话）");
        assert_eq!((v[0].name.as_str(), v[0].en, v[1].en), ("Albert（美国）", true, false));
    }

    // 联网 / 调系统命令的测试：cargo test -- --ignored
    #[test]
    #[ignore]
    fn live_edge() {
        let cfg = TtsConfig::default();
        let a = Synth::new().synthesize(&cfg, Source::Edge, "花果山福地，水帘洞洞天。").unwrap();
        assert!(a.len() > 1000);
        let mut s = Synth::new();
        for v in builtin_voices_en(Source::Edge) {
            let cfg = TtsConfig { edge: SourceCfg { voice_en: v.id.clone(), ..Default::default() }, ..Default::default() };
            let a = s.synthesize(&cfg, Source::Edge, "It was the best of times.");
            assert!(a.is_ok_and(|a| a.len() > 1000), "{}", v.id);
        }
    }

    #[test]
    #[ignore]
    fn live_system() {
        let cfg = TtsConfig::default();
        let a = Synth::new().synthesize(&cfg, Source::System, "花果山福地，水帘洞洞天。").unwrap();
        assert!(a.len() > 1000);
        let a = Synth::new().synthesize(&cfg, Source::System, "It was the best of times.").unwrap();
        assert!(a.len() > 1000);
        println!("{:?}", voices(&cfg, Source::System).unwrap());
    }

    /// 有 Key 时可测：NR_TTS=MiniMax NR_TTS_KEY=... cargo test live_paid -- --ignored
    #[test]
    #[ignore]
    fn live_paid() {
        let src = match std::env::var("NR_TTS").as_deref() {
            Ok("OpenAi") => Source::OpenAi,
            Ok("Azure") => Source::Azure,
            Ok("MiniMax") => Source::MiniMax,
            Ok("Volc") => Source::Volc,
            _ => return,
        };
        let mut cfg = TtsConfig::default();
        cfg.get_mut(src).key = std::env::var("NR_TTS_KEY").unwrap_or_default();
        let a = Synth::new().synthesize(&cfg, src, "花果山福地，水帘洞洞天。").unwrap();
        assert!(a.len() > 1000);
    }
}

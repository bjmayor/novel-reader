//! 本地 AI 声音：Pokka Mini（<https://github.com/bgub/pokka>，Apache 2.0），在本机 CPU 上合成。
//!
//! 模型不打进安装包，用到时下载到数据目录的 `models/` 里。目录名带版本，
//! 和 Cargo.toml 里锁定的 `pokka-core` 提交配套，升级时两边一起换。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pokka_core::{GenParams, PokkaFrontend, Runtime};
use sha2::{Digest, Sha256};

use super::TtsError;

/// 模型目录名（也是 GitHub Release 的标签）。
pub const MODEL: &str = "pokka-mini-1.2.0";
/// 模型压缩包。
pub const MODEL_URL: &str = "https://github.com/bjmayor/novel-reader/releases/download/pokka-mini-1.2.0/pokka-mini-1.2.0.zip";
pub const MODEL_SHA256: &str = "0bfde175b5de36935e482d3407cecd776c2591b609ccb2c9f13d9c4f1ed43b4b";
/// 压缩包字节数（服务器没给长度时用来算进度）。
pub const MODEL_BYTES: u64 = 150_330_231;

/// 模型输出的采样率。
const RATE: u32 = 24_000;
/// 模型每帧 80 毫秒。
const FRAME: usize = 1920;
/// 一次合成最多多少个 token，超过就拆开（上游的默认值）。
const MAX_TOKENS: usize = 280;

// ---------------------------------------------------------------------------
// 模型在哪

/// 模型目录：环境变量 `NOVEL_READER_POKKA` 指定的，或数据目录下的 `models/pokka-mini-…`。
pub fn model_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("NOVEL_READER_POKKA").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    crate::state::data_dir().map(|d| d.join("models").join(MODEL))
}

fn complete(dir: &Path) -> bool {
    dir.join("model.safetensors").is_file() && dir.join("tokenizer-v5.json").is_file()
}

/// 模型已经下载好了。
pub fn installed() -> bool {
    model_dir().is_some_and(|d| complete(&d))
}

/// 删除下载的模型（环境变量指定的目录不动）。
pub fn remove() -> std::io::Result<()> {
    if std::env::var_os("NOVEL_READER_POKKA").is_some_and(|d| !d.is_empty()) {
        return Ok(());
    }
    match model_dir() {
        Some(d) if d.exists() => std::fs::remove_dir_all(d),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// 合成

/// 句子里要读出来的字数（字母、数字、汉字）。
fn spoken(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

/// 很短的句子（“好。”“滚！”）模型读完停不下来，后面会多出几秒乱七八糟的声音。
/// 4 个字以内的把长度压到 `8 + 4 × 字数` 帧，并且一静下来就停；
/// 更长的用上游的上限（按 token 数算），不能静音即停——会在逗号处截断。
/// 返回（最多多少帧，静音多少个采样就停）。
fn limits(spoken: usize, tokens: usize) -> (usize, Option<usize>) {
    if spoken <= 4 {
        (8 + 4 * spoken, Some(RATE as usize * 3 / 10))
    } else {
        (pokka_core::audio::default_chunk_max_steps(tokens), None)
    }
}

/// 结尾淡出 `n` 个采样（撞到长度上限被硬切的，不淡出会“咔”一声）。
fn fade_out(pcm: &mut [f32], n: usize) {
    let n = n.min(pcm.len());
    let from = pcm.len() - n;
    for (i, x) in pcm[from..].iter_mut().enumerate() {
        *x *= 1.0 - (i + 1) as f32 / n as f32;
    }
}

/// 变速不变调（WSOLA）：`speed` 大于 1 变快。
///
/// 每 20 毫秒输出一帧 40 毫秒的加窗片段；片段从原声音里按 `speed` 倍的步子取，
/// 取的位置在前后 10 毫秒内挪一挪，挑和上一帧接得最顺的地方，这样音高不变、也没有回声。
pub fn stretch(pcm: &[f32], speed: f32) -> Vec<f32> {
    const N: usize = 960;
    const HOP: usize = N / 2;
    const SEARCH: isize = 240;
    if (speed - 1.0).abs() < 0.01 || pcm.len() < N * 2 {
        return pcm.to_vec();
    }
    let out_len = (pcm.len() as f64 / speed as f64) as usize;
    let mut out = vec![0f32; out_len + N];
    let window: Vec<f32> = (0..N).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / N as f32).cos()).collect();
    let last = (pcm.len() - N) as isize;
    // 上一帧在原声音里的位置；它往后一个 HOP 的地方是“最自然的下一帧”
    let mut prev: isize = 0;
    let mut k = 0usize;
    while k * HOP < out_len {
        let ideal = ((k * HOP) as f64 * speed as f64) as isize;
        let pos = if k == 0 {
            0
        } else {
            let natural = (prev + HOP as isize).min(last) as usize;
            let target = &pcm[natural..natural + HOP];
            let (lo, hi) = ((ideal - SEARCH).clamp(0, last), (ideal + SEARCH).clamp(0, last));
            let mut best = (f32::MIN, lo);
            for c in lo..=hi {
                let cand = &pcm[c as usize..c as usize + HOP];
                let score: f32 = cand.iter().zip(target).map(|(a, b)| a * b).sum();
                if score > best.0 {
                    best = (score, c);
                }
            }
            best.1
        };
        let o = k * HOP;
        for i in 0..N {
            out[o + i] += pcm[pos as usize + i] * window[i];
        }
        prev = pos;
        k += 1;
    }
    out.truncate(out_len);
    out
}

/// 16 位单声道 WAV。
pub fn wav(pcm: &[f32], rate: u32) -> Vec<u8> {
    let bytes = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + pcm.len() * 2);
    out.extend(b"RIFF");
    out.extend((36 + bytes).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // 单声道
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(bytes.to_le_bytes());
    for &s in pcm {
        out.extend(((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
    }
    out
}

/// 加载好的模型。合成线程里留着复用。
pub struct Local {
    dir: PathBuf,
    rt: Runtime,
    fe: PokkaFrontend,
}

impl Local {
    pub fn load(dir: &Path) -> Result<Self, TtsError> {
        if !complete(dir) {
            return Err(TtsError::NoModel);
        }
        let bad = |e: String| TtsError::Other(format!("本地声音的模型加载失败（{e}）。可以在「声音…」里删除后重新下载"));
        Ok(Self { dir: dir.to_path_buf(), rt: Runtime::new(dir, false, "cpu").map_err(bad)?, fe: PokkaFrontend::from_bundle_dir(dir).map_err(bad)? })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 一句话 → WAV。英文句子按英文读，其余按中文读。
    pub fn synthesize(&self, voice: &str, text: &str, speed: f32) -> Result<Vec<u8>, TtsError> {
        let lang = if super::is_english(text) { "en" } else { "zh" };
        let (_, latents) = self.rt.resolve_voice(voice, None).map_err(TtsError::Voice)?;
        let mut pcm: Vec<f32> = Vec::new();
        for (chunk, _) in self.fe.split_text_for_tts(text, lang, None, MAX_TOKENS) {
            let ids = self.fe.encode(lang, &chunk, None);
            let (max_steps, silence) = limits(spoken(&chunk), ids.len());
            let params = GenParams { max_steps, ..GenParams::default() };
            let (mut part, stats) = self.rt.synthesize(&ids, latents, &params, silence).map_err(TtsError::Other)?;
            if stats.steps >= max_steps {
                fade_out(&mut part, FRAME);
            }
            if !pcm.is_empty() {
                pcm.extend(std::iter::repeat_n(0.0, RATE as usize / 8));
            }
            pcm.append(&mut part);
        }
        if pcm.is_empty() {
            return Err(TtsError::Other("没有合成出声音".into()));
        }
        Ok(wav(&stretch(&pcm, speed), RATE))
    }
}

// ---------------------------------------------------------------------------
// 下载

/// 下载进度：已下载、总共（字节）。
pub type Progress<'a> = &'a mut dyn FnMut(u64, u64);

fn io_err(what: &str, e: impl std::fmt::Display) -> String {
    format!("{what}（{e}）")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 把 `body` 存成 `to`，边存边算 SHA-256。`cancel` 置位时中断，返回 `Ok(None)`。
fn save(mut body: impl Read, to: &Path, total: u64, cancel: &AtomicBool, progress: Progress) -> Result<Option<String>, String> {
    let mut file = std::fs::File::create(to).map_err(|e| io_err("写不了文件", e))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let (mut done, mut told) = (0u64, Instant::now());
    progress(0, total);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let n = body.read(&mut buf).map_err(|e| io_err("下载中断了", e))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| io_err("写不了文件", e))?;
        hash.update(&buf[..n]);
        done += n as u64;
        if told.elapsed() > Duration::from_millis(100) {
            told = Instant::now();
            progress(done, total.max(done));
        }
    }
    file.flush().map_err(|e| io_err("写不了文件", e))?;
    progress(done, total.max(done));
    Ok(Some(hex(&hash.finalize())))
}

/// 把压缩包解到 `dir`（必须是空的或不存在）。
fn unpack(zip_path: &Path, dir: &Path) -> Result<(), String> {
    let bad = |e: zip::result::ZipError| io_err("压缩包打不开", e);
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip_path).map_err(|e| io_err("压缩包打不开", e))?).map_err(bad)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(bad)?;
        // 只认压缩包里面的相对路径，带 `..` 的跳过
        let Some(rel) = entry.enclosed_name() else { continue };
        let path = dir.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&path).map_err(|e| io_err("写不了文件", e))?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err("写不了文件", e))?;
        }
        let mut out = std::fs::File::create(&path).map_err(|e| io_err("写不了文件", e))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| io_err("解压失败", e))?;
    }
    Ok(())
}

/// 把读到的压缩包装进 `dir`：先存到旁边的临时文件、核对 SHA-256、解到临时目录，都成了才改名成 `dir`。
/// 中途出错或取消不会留下半个模型。取消返回 `Ok(false)`。
pub fn install_from(body: impl Read, total: u64, sha256: &str, dir: &Path, cancel: &AtomicBool, progress: Progress) -> Result<bool, String> {
    let parent = dir.parent().ok_or("模型目录不对")?;
    std::fs::create_dir_all(parent).map_err(|e| io_err("建不了目录", e))?;
    let name = dir.file_name().and_then(|n| n.to_str()).ok_or("模型目录不对")?;
    let zip_path = parent.join(format!("{name}.zip.part"));
    let tmp_dir = parent.join(format!("{name}.part"));
    let result = (|| {
        let Some(got) = save(body, &zip_path, total, cancel, progress)? else { return Ok(false) };
        if !got.eq_ignore_ascii_case(sha256) {
            return Err("下载的文件不完整，请再试一次".to_string());
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
        unpack(&zip_path, &tmp_dir)?;
        if !complete(&tmp_dir) {
            return Err("压缩包里没有模型文件".to_string());
        }
        let _ = std::fs::remove_dir_all(dir);
        std::fs::rename(&tmp_dir, dir).map_err(|e| io_err("写不了文件", e))?;
        Ok(true)
    })();
    let _ = std::fs::remove_file(&zip_path);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    result
}

/// 下载并安装模型。取消返回 `Ok(false)`。
pub fn download(cancel: &AtomicBool, progress: Progress) -> Result<bool, String> {
    let dir = model_dir().ok_or("找不到存放模型的目录")?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    // 文件大，不能设总超时；连不上或半分钟没数据才算失败
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into();
    let resp = agent.get(MODEL_URL).call().map_err(|e| io_err("连不上下载服务器", e))?;
    if resp.status().as_u16() != 200 {
        return Err(format!("下载服务器返回 {}", resp.status().as_u16()));
    }
    let total = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(MODEL_BYTES);
    install_from(resp.into_body().into_reader(), total, MODEL_SHA256, &dir, cancel, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_sentences_get_a_tight_cap() {
        assert_eq!(spoken("“好。”"), 1);
        assert_eq!(spoken("他笑了。"), 3);
        assert_eq!(limits(1, 4), (12, Some(7200)));
        assert_eq!(limits(4, 10), (24, Some(7200)));
        // 5 个字以上：上游的上限，不开静音即停
        assert_eq!(limits(5, 12), (68, None));
        assert_eq!(limits(9, 23), (112, None));
        assert_eq!(limits(200, 280), (300, None));
    }

    #[test]
    fn fade_reaches_zero() {
        let mut pcm = vec![1.0f32; 100];
        fade_out(&mut pcm, 10);
        assert_eq!(pcm[89], 1.0);
        assert!(pcm[90] < 1.0 && pcm[95] < pcm[90]);
        assert_eq!(pcm[99], 0.0);
        let mut short = vec![1.0f32; 3];
        fade_out(&mut short, 10);
        assert_eq!(short[2], 0.0);
    }

    /// 过零次数 ÷ 时长 ≈ 2 × 频率。
    fn pitch(pcm: &[f32]) -> f32 {
        let crossings = pcm.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count();
        crossings as f32 / 2.0 / (pcm.len() as f32 / RATE as f32)
    }

    #[test]
    fn stretch_changes_length_not_pitch() {
        let tone: Vec<f32> = (0..RATE * 2).map(|i| (2.0 * std::f32::consts::PI * 220.0 * i as f32 / RATE as f32).sin() * 0.5).collect();
        assert_eq!(stretch(&tone, 1.0), tone);
        for speed in [0.5f32, 0.75, 1.5, 2.0] {
            let out = stretch(&tone, speed);
            let want = tone.len() as f32 / speed;
            assert!((out.len() as f32 - want).abs() < 10.0, "{speed}: {}", out.len());
            // 掐头去尾（开头结尾的窗口只叠了一半）
            let body = &out[2000..out.len() - 2000];
            assert!((pitch(body) - 220.0).abs() < 4.0, "{speed}: {}", pitch(body));
            let peak = body.iter().fold(0f32, |m, x| m.max(x.abs()));
            assert!((0.4..0.6).contains(&peak), "{speed}: {peak}");
        }
        // 太短的原样返回
        assert_eq!(stretch(&[0.1; 100], 2.0).len(), 100);
    }

    #[test]
    fn wav_header() {
        let w = wav(&[0.0, 1.0, -1.0, 2.0], RATE);
        assert_eq!(w.len(), 44 + 8);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 24_000);
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 8);
        assert_eq!(i16::from_le_bytes([w[46], w[47]]), 32767);
        assert_eq!(i16::from_le_bytes([w[48], w[49]]), -32767);
        assert_eq!(i16::from_le_bytes([w[50], w[51]]), 32767);
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("novel-reader-local-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn installs_and_replaces() {
        let root = scratch("install");
        let dir = root.join("models").join("m");
        let zip = zip_of(&[("model.safetensors", b"weights"), ("tokenizer-v5.json", b"{}"), ("voices/presets/zh.safetensors", b"v")]);
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let ok = install_from(&zip[..], zip.len() as u64, &sha(&zip), &dir, &cancel, &mut |d, t| seen.push((d, t)));
        assert_eq!(ok, Ok(true));
        assert!(complete(&dir));
        assert_eq!(std::fs::read(dir.join("voices/presets/zh.safetensors")).unwrap(), b"v");
        assert_eq!(seen.first(), Some(&(0, zip.len() as u64)));
        assert_eq!(seen.last(), Some(&(zip.len() as u64, zip.len() as u64)));
        // 临时文件都收拾掉了
        let left: Vec<_> = std::fs::read_dir(root.join("models")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["m"]);
        // 再装一次，旧的换掉
        let zip2 = zip_of(&[("model.safetensors", b"new"), ("tokenizer-v5.json", b"{}")]);
        assert_eq!(install_from(&zip2[..], 0, &sha(&zip2).to_uppercase(), &dir, &cancel, &mut |_, _| {}), Ok(true));
        assert_eq!(std::fs::read(dir.join("model.safetensors")).unwrap(), b"new");
        assert!(!dir.join("voices").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn bad_downloads_leave_nothing_behind() {
        let root = scratch("bad");
        let dir = root.join("models").join("m");
        let cancel = AtomicBool::new(false);
        let zip = zip_of(&[("model.safetensors", b"weights"), ("tokenizer-v5.json", b"{}")]);
        // 校验和不对
        assert!(install_from(&zip[..], 0, &sha(b"other"), &dir, &cancel, &mut |_, _| {}).unwrap_err().contains("不完整"));
        // 不是压缩包
        assert!(install_from(&b"oops"[..], 0, &sha(b"oops"), &dir, &cancel, &mut |_, _| {}).unwrap_err().contains("压缩包"));
        // 压缩包里没有模型
        let empty = zip_of(&[("readme.txt", b"hi")]);
        assert!(install_from(&empty[..], 0, &sha(&empty), &dir, &cancel, &mut |_, _| {}).unwrap_err().contains("没有模型"));
        // 取消
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(install_from(&zip[..], 0, &sha(&zip), &dir, &cancel, &mut |_, _| {}), Ok(false));
        assert!(!dir.exists());
        assert_eq!(std::fs::read_dir(root.join("models")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    /// 真实下载（要先发布模型的 Release）：
    /// `NOVEL_READER_POKKA=/tmp/某个空目录/m cargo test live_download -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_download() {
        assert!(std::env::var_os("NOVEL_READER_POKKA").is_some(), "用 NOVEL_READER_POKKA 指定一个临时目录，别下到真的数据目录里");
        let mut last = (0, 0);
        let ok = download(&AtomicBool::new(false), &mut |d, t| last = (d, t));
        assert_eq!(ok, Ok(true));
        assert_eq!(last, (MODEL_BYTES, MODEL_BYTES));
        assert!(installed());
        Local::load(&model_dir().unwrap()).unwrap().synthesize("zh", "下载好了。", 1.0).unwrap();
    }

    /// 真实合成：`NOVEL_READER_POKKA=<模型目录> cargo test live_local -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_local() {
        let dir = model_dir().filter(|d| complete(d)).expect("先下载模型，或用 NOVEL_READER_POKKA 指定目录");
        let local = Local::load(&dir).unwrap();
        let secs = |w: &[u8]| (w.len() - 44) as f32 / 2.0 / RATE as f32;
        for text in ["好。", "滚！", "“嗯。”", "不。", "“是吗？”"] {
            let s = secs(&local.synthesize("zh", text, 1.0).unwrap());
            println!("{text} {s:.2}s");
            assert!((0.3..1.3).contains(&s), "{text}: {s}");
        }
        let long = local.synthesize("zh", "“我知道了，你先回去吧。”", 1.0).unwrap();
        assert!((2.0..4.5).contains(&secs(&long)), "{}", secs(&long));
        let fast = local.synthesize("zh", "“我知道了，你先回去吧。”", 2.0).unwrap();
        assert!((secs(&fast) - secs(&long) / 2.0).abs() < 0.05);
        let en = local.synthesize("en-us-f", "It was the best of times, it was the worst of times.", 1.0).unwrap();
        assert!((2.5..6.0).contains(&secs(&en)), "{}", secs(&en));
        // 超过一次合成上限的长段落：拆开读，不能只读前 24 秒
        let para = "他沿着河岸慢慢地走，心里想着这些年发生的事情，".repeat(12) + "终于停了下来。";
        let s = secs(&local.synthesize("zh", &para, 1.0).unwrap());
        println!("long {s:.1}s");
        assert!(s > 40.0, "{s}");
        assert!(matches!(local.synthesize("nope", "你好。", 1.0), Err(TtsError::Voice(_))));
    }
}

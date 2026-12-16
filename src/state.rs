//! 需要保存到磁盘的数据：阅读设置 + 书架（每本书的进度）。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::Color32;
use serde::{Deserialize, Serialize};

use crate::book::Encoding;
use crate::clean::ZhConvert;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    Paper,
    Sepia,
    Green,
    Night,
}

impl Theme {
    pub const ALL: [Theme; 4] = [Theme::Paper, Theme::Sepia, Theme::Green, Theme::Night];

    pub fn label(self) -> &'static str {
        match self {
            Theme::Paper => "白纸",
            Theme::Sepia => "羊皮纸",
            Theme::Green => "护眼绿",
            Theme::Night => "夜间",
        }
    }

    pub fn background(self) -> Color32 {
        match self {
            Theme::Paper => Color32::from_rgb(0xFA, 0xFA, 0xF7),
            Theme::Sepia => Color32::from_rgb(0xF4, 0xEC, 0xD8),
            Theme::Green => Color32::from_rgb(0xCC, 0xE8, 0xCF),
            Theme::Night => Color32::from_rgb(0x1C, 0x1C, 0x1E),
        }
    }

    pub fn text(self) -> Color32 {
        match self {
            Theme::Paper => Color32::from_rgb(0x22, 0x22, 0x22),
            Theme::Sepia => Color32::from_rgb(0x3B, 0x30, 0x26),
            Theme::Green => Color32::from_rgb(0x1F, 0x33, 0x24),
            Theme::Night => Color32::from_rgb(0xB4, 0xB4, 0xB0),
        }
    }

    pub fn highlight(self) -> Color32 {
        match self {
            Theme::Night => Color32::from_rgb(0x6A, 0x55, 0x10),
            _ => Color32::from_rgb(0xFF, 0xE0, 0x6B),
        }
    }

    pub fn dark(self) -> bool {
        self == Theme::Night
    }
}

/// 朗读读什么。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum AloudMode {
    /// 书里写的是什么就读什么
    #[default]
    Original,
    /// 只读英文：英文段落读原文，中文段落读它的英文译文
    English,
    /// 每段先读中文、再读英文（外文段落先读中文译文、再读原文）
    ZhEn,
    /// 每段先读英文、再读中文
    EnZh,
}

impl AloudMode {
    pub const ALL: [AloudMode; 4] = [AloudMode::Original, AloudMode::English, AloudMode::ZhEn, AloudMode::EnZh];

    pub fn label(self) -> &'static str {
        match self {
            AloudMode::Original => "只读原文",
            AloudMode::English => "只读英文",
            AloudMode::ZhEn => "先中文后英文",
            AloudMode::EnZh => "先英文后中文",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            AloudMode::Original => "书里写的是什么就读什么",
            AloudMode::English => "练听力：英文段落读原文，中文段落读它的英文译文",
            AloudMode::ZhEn => "每段先读中文、再读它的英文（外文段落先读中文译文、再读原文）",
            AloudMode::EnZh => "每段先读英文、再读它的中文（外文段落先读原文、再读中文译文）",
        }
    }

    /// 读的是译文：要先把本章翻好，打开双语对照才看得到读到哪了。
    pub fn needs_translation(self) -> bool {
        self != AloudMode::Original
    }

    /// 每段中英文都读。
    pub fn is_pair(self) -> bool {
        matches!(self, AloudMode::ZhEn | AloudMode::EnZh)
    }
}

/// 老版本这个设置是个“只读英文”开关（true / false），新版本是上面几种。
/// 不认识的值（比如以后版本新加的）按“只读原文”处理，免得整个存档读不出来。
impl<'de> Deserialize<'de> for AloudMode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Legacy(bool),
            Name(String),
        }
        Ok(match Raw::deserialize(d)? {
            Raw::Legacy(true) => AloudMode::English,
            Raw::Legacy(false) => AloudMode::Original,
            Raw::Name(n) => match n.as_str() {
                "English" => AloudMode::English,
                "ZhEn" => AloudMode::ZhEn,
                "EnZh" => AloudMode::EnZh,
                _ => AloudMode::Original,
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub font_size: f32,
    /// 行高 = 字号 × line_spacing
    pub line_spacing: f32,
    /// 段间距，单位：字号
    pub para_spacing: f32,
    /// 正文最大宽度（像素）
    pub max_width: f32,
    pub indent: bool,
    pub theme: Theme,
    /// "黑体" / "宋体" / … / "file:/path/to/font.ttf"；None = 跟随界面
    pub font: Option<String>,
    /// 隐藏广告行
    pub purify: bool,
    /// 自定义屏蔽词
    pub custom_rules: Vec<String>,
    /// 修复固定宽度断行
    pub reflow: bool,
    pub convert: ZhConvert,
    /// PDF 缩放：1.0 = 适合宽度
    pub pdf_zoom: f32,
    /// 夜间主题下 PDF 反色显示
    pub pdf_invert: bool,
    /// 双语对照（每段下面显示译文）
    pub bilingual: bool,
    /// 朗读读什么（原文 / 只读英文 / 中英文都读）。老版本叫 `aloud_english`，是个开关
    #[serde(alias = "aloud_english")]
    pub aloud_mode: AloudMode,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_size: 21.0,
            line_spacing: 1.8,
            para_spacing: 0.7,
            max_width: 820.0,
            indent: true,
            theme: Theme::Sepia,
            font: Some("宋体".into()),
            purify: true,
            custom_rules: Vec::new(),
            reflow: true,
            convert: ZhConvert::None,
            pdf_zoom: 1.0,
            pdf_invert: true,
            bilingual: false,
            aloud_mode: AloudMode::Original,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BookRecord {
    pub path: PathBuf,
    pub title: String,
    pub chapter: usize,
    pub chapter_title: String,
    /// 本章内的滚动位置（像素）
    pub scroll: f32,
    /// 全书进度 0~1
    pub progress: f32,
    pub last_read: u64,
    #[serde(default)]
    pub encoding: Encoding,
    /// 固定编号（笔记文件按它命名），“重新定位”后不变
    #[serde(default)]
    pub id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub settings: Settings,
    /// 最近读的排在最前
    pub books: Vec<BookRecord>,
}

impl Saved {
    pub fn record(&self, path: &Path) -> Option<&BookRecord> {
        self.books.iter().find(|b| b.path == path)
    }

    pub fn record_mut(&mut self, path: &Path) -> Option<&mut BookRecord> {
        self.books.iter_mut().find(|b| b.path == path)
    }

    /// 加到书架末尾（已在书架上就不动），还没打开过所以没有阅读时间。
    pub fn add(&mut self, path: &Path, title: &str) {
        if self.record(path).is_none() {
            self.books.push(BookRecord {
                path: path.to_path_buf(),
                title: title.to_string(),
                chapter: 0,
                chapter_title: String::new(),
                scroll: 0.0,
                progress: 0.0,
                last_read: 0,
                encoding: Encoding::Auto,
                id: new_id(path),
            });
        }
    }

    /// 把某本书放到书架最前面（没有就新建）。
    pub fn touch(&mut self, path: &Path, title: &str) -> &mut BookRecord {
        let rec = match self.books.iter().position(|b| b.path == path) {
            Some(i) => self.books.remove(i),
            None => BookRecord {
                path: path.to_path_buf(),
                title: title.to_string(),
                chapter: 0,
                chapter_title: String::new(),
                scroll: 0.0,
                progress: 0.0,
                last_read: 0,
                encoding: Encoding::Auto,
                id: String::new(),
            },
        };
        self.books.insert(0, rec);
        let rec = &mut self.books[0];
        rec.title = title.to_string();
        rec.last_read = now();
        if rec.id.is_empty() {
            rec.id = new_id(path);
        }
        rec
    }
}

/// 存档文件：macOS ~/Library/Application Support/novel-reader/library.json，
/// Windows %APPDATA%\\novel-reader\\data\\library.json，Linux ~/.local/share/novel-reader/library.json
pub fn store_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("library.json"))
}

pub fn data_dir() -> Option<PathBuf> {
    eframe::storage_dir("novel-reader")
}

/// 写只有自己能读写的文件（里面有 Key）：先写临时文件再改名。
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)
}

/// 新书编号：路径 + 当前纳秒的哈希，16 位十六进制。
pub fn new_id(seed: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut h);
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .hash(&mut h);
    format!("{:016x}", h.finish())
}

/// 先写临时文件再改名，避免写到一半断电把文件弄坏。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

pub fn load() -> Saved {
    store_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn store(saved: &Saved) -> std::io::Result<()> {
    let Some(path) = store_path() else { return Ok(()) };
    write_atomic(&path, &serde_json::to_vec_pretty(saved).map_err(std::io::Error::other)?)
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn ago(ts: u64) -> String {
    let d = now().saturating_sub(ts);
    match d {
        0..60 => "刚刚".into(),
        60..3600 => format!("{} 分钟前", d / 60),
        3600..86400 => format!("{} 小时前", d / 3600),
        86400..2_592_000 => format!("{} 天前", d / 86400),
        _ => format!("{} 个月前", d / 2_592_000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_assigns_stable_id() {
        let mut s = Saved::default();
        let p = Path::new("/tmp/a.txt");
        let id = s.touch(p, "a").id.clone();
        assert_eq!(id.len(), 16);
        s.touch(Path::new("/tmp/b.txt"), "b");
        assert_eq!(s.touch(p, "a").id, id, "再次打开不应换编号");
        // 旧存档里没有 id 字段也能读
        let old = r#"{"books":[{"path":"/x.txt","title":"x","chapter":0,"chapter_title":"","scroll":0,"progress":0,"last_read":0}]}"#;
        let s: Saved = serde_json::from_str(old).unwrap();
        assert!(s.books[0].id.is_empty());
    }

    #[test]
    fn aloud_mode_reads_old_saves() {
        let load = |json: &str| serde_json::from_str::<Saved>(json).unwrap().settings.aloud_mode;
        // 老版本只有“只读英文”开关
        assert_eq!(load(r#"{"settings":{"aloud_english":true}}"#), AloudMode::English);
        assert_eq!(load(r#"{"settings":{"aloud_english":false}}"#), AloudMode::Original);
        // 没有这个设置、或是将来版本写的陌生值：按原文读，不能把整个书架读坏
        assert_eq!(load(r#"{"settings":{}}"#), AloudMode::Original);
        assert_eq!(load(r#"{"settings":{"aloud_mode":"SomethingNew"}}"#), AloudMode::Original);
        // 新值来回存取
        for m in AloudMode::ALL {
            let mut s = Saved::default();
            s.settings.aloud_mode = m;
            let back: Saved = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(back.settings.aloud_mode, m);
        }
    }
}

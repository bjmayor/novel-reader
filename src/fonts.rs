//! 正文字体。
//!
//! 界面里的中文由 eframe 0.37 自带的系统字体回退（fontique）自动解决；
//! 这里只负责“正文想用宋体/楷体”这类选择：用 fontique 按字体名查系统里装了哪些。

use std::path::Path;
use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use fontique::{Collection, CollectionOptions, FontStyle, FontWeight, FontWidth, SourceCache};

/// 正文使用的字体族名。
pub const READER_FAMILY: &str = "reader";

#[derive(Clone)]
pub struct FontOption {
    /// 设置里保存的键，例如 "宋体"
    pub key: String,
    /// 实际字体名，例如 "Songti SC"
    pub family: String,
    pub data: FontData,
}

/// (显示名, 按优先级排列的各平台字体名)
const CANDIDATES: &[(&str, &[&str])] = &[
    (
        "黑体",
        &[
            "PingFang SC",
            "Microsoft YaHei",
            "Hiragino Sans GB",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "Heiti SC",
            "WenQuanYi Micro Hei",
            "SimHei",
        ],
    ),
    (
        "宋体",
        &["Songti SC", "STSong", "SimSun", "Noto Serif CJK SC", "Source Han Serif SC", "AR PL UMing CN"],
    ),
    (
        "楷体",
        &["LXGW WenKai", "Kaiti SC", "STKaiti", "KaiTi", "AR PL UKai CN", "Adobe Kaiti Std"],
    ),
    ("仿宋", &["STFangsong", "FangSong", "Adobe Fangsong Std"]),
];

/// 查找系统里可用的中文字体（较慢，在后台线程调用）。
pub fn discover() -> Vec<FontOption> {
    let mut collection = Collection::new(CollectionOptions {
        shared: false,
        system_fonts: true,
    });
    let mut cache = SourceCache::default();
    let mut out = Vec::new();
    for (key, names) in CANDIDATES {
        for name in *names {
            let Some(family) = collection.family_by_name(name) else {
                continue;
            };
            let Some(font) = family.match_font(FontWidth::NORMAL, FontStyle::Normal, FontWeight::NORMAL, false)
            else {
                continue;
            };
            let Some(blob) = font.load(Some(&mut cache)) else {
                continue;
            };
            let (bytes, _) = blob.into_raw_parts();
            out.push(FontOption {
                key: (*key).to_string(),
                family: family.name().to_string(),
                data: FontData::from_blob(bytes, font.index()),
            });
            break;
        }
    }
    out
}

/// 用户自己选择的字体文件。
pub fn load_file(path: &Path) -> Result<FontOption, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("无法读取字体文件：{e}"))?;
    let magic = bytes.get(..4).unwrap_or_default();
    if !matches!(magic, [0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf") {
        return Err("这不是可用的字体文件（支持 .ttf / .otf / .ttc）。".into());
    }
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(FontOption {
        key: format!("file:{}", path.display()),
        family: name,
        data: FontData::from_owned(bytes),
    })
}

/// 安装字体。`reader` 为 None 时正文使用界面同款字体。
pub fn apply(ctx: &egui::Context, reader: Option<&FontOption>) {
    let mut defs = FontDefinitions::default();
    let mut family = Vec::new();
    if let Some(opt) = reader {
        defs.font_data
            .insert("reader-font".into(), Arc::new(opt.data.clone()));
        family.push("reader-font".to_string());
    }
    family.extend(defs.families[&FontFamily::Proportional].iter().cloned());
    defs.families
        .insert(FontFamily::Name(READER_FAMILY.into()), family);
    ctx.set_fonts(defs);
}

//! 正文处理：净化广告行、修复固定宽度断行、繁简转换。
//!
//! 都在打开书时（后台线程）做一次，生成“处理后的正文”。之后目录、搜索、进度都基于它，
//! 不会出现搜到的位置和显示的位置对不上的问题。

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ZhConvert {
    #[default]
    None,
    ToSimplified,
    ToTraditional,
}

impl ZhConvert {
    pub const ALL: [ZhConvert; 3] = [ZhConvert::None, ZhConvert::ToSimplified, ZhConvert::ToTraditional];

    pub fn label(self) -> &'static str {
        match self {
            ZhConvert::None => "不转换",
            ZhConvert::ToSimplified => "转成简体",
            ZhConvert::ToTraditional => "转成繁体",
        }
    }
}

pub fn convert(text: String, mode: ZhConvert) -> String {
    use ferrous_opencc::{OpenCC, config::BuiltinConfig};
    static T2S: LazyLock<Option<OpenCC>> = LazyLock::new(|| OpenCC::from_config(BuiltinConfig::T2s).ok());
    static S2T: LazyLock<Option<OpenCC>> = LazyLock::new(|| OpenCC::from_config(BuiltinConfig::S2t).ok());
    let cc = match mode {
        ZhConvert::None => return text,
        ZhConvert::ToSimplified => &*T2S,
        ZhConvert::ToTraditional => &*S2T,
    };
    match cc {
        Some(cc) => cc.convert(&text),
        None => text,
    }
}

// ---------------------------------------------------------------------------
// 净化

/// 整行都是广告/站点信息时才删除整行，且只看不长于这个字数的行，避免误删正文。
const AD_LINE_MAX_CHARS: usize = 100;

static AD_LINES: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"本站(域名|地址|网址)|记住本站|收藏本站|一秒记住|天才一秒|首发网址|最新网址|备用网址",
        r"(?i)最新章节|章节目录|全文阅读|免费阅读|无弹窗|全文免费|txt\s*(全集)?下载|电子书下载",
        r"手机(用户|阅读|版)|电脑(用户|版)|请(收藏|加入书签)|加入书签",
        r"笔趣阁|顶点小说|八一中文|飘天文学|书包网|八零电子书|(看|读)书网|小说网首发",
        r"本书(首发|由).{0,20}(首发|整理|提供|上传)",
        r"求(月票|推荐票|收藏|订阅|打赏)|月票加更",
    ])
    .unwrap()
});

/// 行内删除（剩下的正文保留）。
static AD_INLINE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)(https?://)?(www|m|wap)\.[a-z0-9-]+(\.[a-z0-9-]+)*\.(com|net|org|cc|la|info|co|me|tw|cn|xyz|top|vip)(/[^\s，。]*)?",
        r"(?i)https?://[^\s，。]+",
        r"[（(【\[]\s*(本章完|未完待续)\s*[)）】\]]",
    ]
    .iter()
    .map(|p| Regex::new(p).unwrap())
    .collect()
});

pub struct Cleaner {
    enabled: bool,
    custom: Vec<String>,
}

impl Cleaner {
    pub fn new(enabled: bool, custom: &[String]) -> Self {
        Self {
            enabled,
            custom: custom
                .iter()
                .map(|w| w.trim().to_string())
                .filter(|w| !w.is_empty())
                .collect(),
        }
    }

    /// 返回 None 表示整行隐藏。行已 trim。
    pub fn clean<'a>(&self, line: &'a str) -> Option<Cow<'a, str>> {
        if !self.enabled {
            return Some(Cow::Borrowed(line));
        }
        if self.custom.iter().any(|w| line.contains(w.as_str())) {
            return None;
        }
        if line.chars().count() <= AD_LINE_MAX_CHARS && AD_LINES.is_match(line) {
            return None;
        }
        let mut out = Cow::Borrowed(line);
        for re in AD_INLINE.iter() {
            if re.is_match(&out) {
                out = Cow::Owned(re.replace_all(&out, "").into_owned());
            }
        }
        let trimmed = trim(&out);
        if trimmed.is_empty() {
            None
        } else if trimmed.len() == out.len() {
            Some(out)
        } else {
            Some(Cow::Owned(trimmed.to_string()))
        }
    }
}

pub fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

// ---------------------------------------------------------------------------
// 重复段落
//
// 网上抓下来的 TXT 常见毛病：一章写完，又把本章开头几十行原样贴一遍（有时还丢了
// 后引号、拆错了行）。这里找出“和前文连续多行一致”的片段并去掉。

/// 至少连续这么多行、这么多字和前文一致，才算重复（避免误删“轰！”“是！”这类短句）。
const REPEAT_MIN_LINES: usize = 3;
const REPEAT_MIN_CHARS: usize = 40;
/// 重复片段中间允许夹几行对不上的（被拆开的行、改过一两个字的行）。
const REPEAT_MAX_GAP: usize = 2;

/// 比较用：只留文字和数字，忽略标点、引号、空格。
pub fn repeat_key(line: &str) -> String {
    line.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// `keys[..ctx]` 是上文（只用来比对，不会被删）。返回每行是否是重复内容。
pub fn find_repeats(keys: &[String], ctx: usize) -> Vec<bool> {
    let n = keys.len();
    let mut first = std::collections::HashMap::<&str, usize>::with_capacity(n);
    for (i, k) in keys.iter().enumerate() {
        if !k.is_empty() {
            first.entry(k.as_str()).or_insert(i);
        }
    }
    let mut dup = vec![false; n];
    let mut i = ctx;
    while i < n {
        let j = match first.get(keys[i].as_str()) {
            Some(&j) if j < i => j,
            _ => {
                i += 1;
                continue;
            }
        };
        // 从 i（副本）和 j（原文）同步往后比
        let (mut a, mut b) = (i, j);
        let (mut lines, mut chars, mut gap, mut end) = (0, 0, 0, i);
        while a < n && b < i {
            let k = keys[a].as_str();
            if !k.is_empty() && k == keys[b] {
                lines += 1;
                chars += k.chars().count();
                a += 1;
                b += 1;
                end = a;
                gap = 0;
            } else if let Some(skip) = (1..=REPEAT_MAX_GAP + 1).find(|&s| b + s < i && !k.is_empty() && k == keys[b + s]) {
                b += skip; // 副本少了几行
            } else {
                gap += 1; // 副本多出/改动了一行
                if gap > REPEAT_MAX_GAP {
                    break;
                }
                a += 1;
            }
        }
        if lines >= REPEAT_MIN_LINES && chars >= REPEAT_MIN_CHARS {
            if keys[end..].iter().all(|k| k.is_empty()) {
                end = n; // 重复片段后面只剩“…………”之类，一起去掉
            }
            dup[i..end].iter_mut().for_each(|d| *d = true);
            i = end;
        } else {
            i += 1;
        }
    }
    dup
}

// ---------------------------------------------------------------------------
// 固定宽度断行

/// 检测“按固定字数硬换行”的文件，返回行宽。
///
/// 很多网文作者本来就用换行代替逗号（“以她为中心 / 大量的蛛丝涌动过来”），
/// 这种换行不能合并；只有大量行恰好一样长时，才能确定是排版工具硬切的。
pub fn detect_wrap_width(text: &str) -> Option<usize> {
    let mut hist = std::collections::HashMap::<usize, usize>::new();
    let mut total = 0usize;
    for line in text.lines() {
        let t = trim(line);
        if t.is_empty() {
            continue;
        }
        total += 1;
        // 只去掉行尾：段首缩进也占行宽
        let n = line.trim_end().chars().count();
        if n >= 15 {
            *hist.entry(n).or_default() += 1;
        }
    }
    if total < 50 {
        return None;
    }
    let (&width, _) = hist.iter().max_by_key(|&(&len, &count)| (count, len))?;
    let near: usize = (width.saturating_sub(1)..=width + 1)
        .map(|l| hist.get(&l).copied().unwrap_or(0))
        .sum();
    (near * 100 >= total * 35).then_some(width)
}

/// 多数非空行以空白开头 = 用缩进标记段落开头。
pub fn uses_indent(text: &str) -> bool {
    let (mut indented, mut total) = (0usize, 0usize);
    for line in text.lines() {
        if trim(line).is_empty() {
            continue;
        }
        total += 1;
        if line.starts_with(|c: char| c.is_whitespace()) {
            indented += 1;
        }
    }
    total > 0 && indented * 10 >= total * 6
}

pub struct Reflow {
    pub width: Option<usize>,
    pub indent: bool,
}

impl Reflow {
    /// `prev_last_len`：上一段最后一行（原始行，含段首缩进）的字数。
    pub fn should_merge(&self, prev_last_len: usize, next_raw: &str, next: &str) -> bool {
        let Some(width) = self.width else { return false };
        if prev_last_len + 1 < width {
            return false; // 上一行没写满，说明段落本来就在这里结束
        }
        if self.indent && next_raw.starts_with(|c: char| c.is_whitespace()) {
            return false; // 新段落
        }
        !next.starts_with(['“', '「', '『'])
    }
}

/// 合并两行；英文单词之间补空格。
pub fn join(prev: &mut String, next: &str) {
    let a = prev.chars().last().is_some_and(|c| c.is_ascii_alphanumeric());
    let b = next.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    if a && b {
        prev.push(' ');
    }
    prev.push_str(next);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ad_lines_removed() {
        let c = Cleaner::new(true, &[]);
        for ad in [
            "天才一秒记住本站地址：www.example.com",
            "手机用户请浏览阅读，更优质的阅读体验。",
            "本书由某某网首发，请勿转载",
            "求月票！求推荐票！",
            "（本章完）",
            "最新章节请到笔趣阁",
        ] {
            assert!(c.clean(ad).is_none(), "应隐藏：{ad}");
        }
    }

    #[test]
    fn story_lines_kept() {
        let c = Cleaner::new(true, &[]);
        for ok in [
            "悟空犹豫了一下，看着手上还在呼呼大睡的小猴。",
            "这一站下车的人很多。",
            "他手机响了。",
            "以她为中心",
        ] {
            assert_eq!(c.clean(ok).as_deref(), Some(ok), "不应改动：{ok}");
        }
    }

    #[test]
    fn inline_url_stripped() {
        let c = Cleaner::new(true, &[]);
        assert_eq!(c.clean("他转身离去。www.biquge.com").as_deref(), Some("他转身离去。"));
        assert_eq!(c.clean("他转身离去。(未完待续)").as_deref(), Some("他转身离去。"));
    }

    #[test]
    fn custom_words_and_disabled() {
        let c = Cleaner::new(true, &["广告词".into(), "  ".into()]);
        assert!(c.clean("这里有广告词哦").is_none());
        let off = Cleaner::new(false, &["广告词".into()]);
        assert_eq!(off.clean("这里有广告词哦").as_deref(), Some("这里有广告词哦"));
    }

    #[test]
    fn wrap_detection() {
        // 作者风格的短行：不判定为硬换行
        let styled = "以她为中心\n大量的蛛丝涌动过来\n老者怒吼一声\n他纵横修仙界数千年，从未受过这样的气。\n".repeat(30);
        assert_eq!(detect_wrap_width(&styled), None);
        // 每行固定 20 字
        let para = "天地玄黄宇宙洪荒日月盈昃辰宿列张寒来暑往秋收冬藏闰余成岁律吕调阳云腾致雨露结为霜。";
        let mut wrapped = String::new();
        for _ in 0..40 {
            let chars: Vec<char> = para.chars().collect();
            for chunk in chars.chunks(20) {
                wrapped.push_str(&chunk.iter().collect::<String>());
                wrapped.push('\n');
            }
        }
        assert_eq!(detect_wrap_width(&wrapped), Some(20));
    }

    fn keys(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| repeat_key(l)).collect()
    }

    #[test]
    fn repeated_tail_removed() {
        let body = [
            "悟空拜别了菩提祖师，驾起筋斗云回到花果山。",
            "众猴见大王回来，一齐跪下磕头。",
            "“大王，你可算回来了！”",
            "“轰！”",
            "悟空问明缘由，原来是混世魔王趁他不在，抢走了许多小猴。",
            "他大怒，当即去找那魔王算账。",
            // 网站贴上的重复：丢了后引号、一行被拆成两行
            "悟空拜别了菩提祖师，驾起筋斗云回到花果山。",
            "众猴见大王回来，",
            "一齐跪下磕头。",
            "“大王，你可算回来了！",
            "“轰！",
            "悟空问明缘由，原来是混世魔王趁他不在，抢走了许多小猴。",
        ];
        let dup = find_repeats(&keys(&body), 0);
        assert_eq!(dup, [vec![false; 6], vec![true; 6]].concat());
    }

    #[test]
    fn short_repeats_kept() {
        // 作者自己重复的短句、口号不能删
        let body = ["“再小点！”", "葫芦又缩了一圈。", "“再小点！”", "“再小点！”", "“轰轰轰……”", "“轰轰轰……”", "“哎哟……”"];
        assert!(find_repeats(&keys(&body), 0).iter().all(|d| !d));
        // 上文只参与比对
        let ctx = ["他转身离开了这座破旧的山神庙，往北走去。", "身后传来一阵阵狼嚎，他头也不回。", "天色渐渐暗了下来，雪越下越大。"];
        let mut all = keys(&ctx);
        all.extend(keys(&ctx));
        assert_eq!(find_repeats(&all, 3), [false, false, false, true, true, true]);
    }

    #[test]
    fn zh_convert() {
        assert_eq!(convert("头发很干".into(), ZhConvert::ToTraditional), "頭髮很乾");
        assert_eq!(convert("頭髮很乾".into(), ZhConvert::ToSimplified), "头发很干");
        assert_eq!(convert("不变".into(), ZhConvert::None), "不变");
    }
}

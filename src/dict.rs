//! 查词典：用 macOS 自带的词典服务（和“词典”App、三指轻点查询是同一个），离线、免费。
//! 查的是“词典”App 设置里勾选的词典，按顺序取第一个查得到的；勾了“牛津英汉汉英词典”的话英文词给中文释义。
//! 只有 macOS 有，其他系统 `available()` 返回 false。

/// 查到的词条。
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// 查的词（点在段落里时是词典认出的那个词）
    pub term: String,
    /// 释义，已按义项分好行
    pub lines: Vec<String>,
}

pub fn available() -> bool {
    cfg!(target_os = "macos")
}

/// 查一段文字（选中的词或短语）。
pub fn lookup(text: &str) -> Option<Entry> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 60 {
        return None;
    }
    let def = mac::define(text, 0, text.encode_utf16().count())?;
    Some(Entry { term: text.to_string(), lines: format(&def) })
}

/// 查 `text` 里第 `ch` 个字符所在的词（词的边界由词典服务判断，中英文都行）。
pub fn lookup_at(text: &str, ch: usize) -> Option<Entry> {
    let offset: usize = text.chars().take(ch).map(char::len_utf16).sum();
    let (start, len) = mac::term_range(text, offset)?;
    let def = mac::define(text, start, len)?;
    let units: Vec<u16> = text.encode_utf16().collect();
    let term = String::from_utf16_lossy(units.get(start..start + len)?);
    Some(Entry { term: term.trim().to_string(), lines: format(&def) })
}

/// 词典服务返回一整行文字：在义项编号（①②…）、例句（▸）、参见（→）前面断行。
pub fn format(def: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = def.chars().collect();
    for &c in &chars {
        // ①–⑳、㉑–㉟、㊱–㊿
        let circled = ('\u{2460}'..='\u{2473}').contains(&c) || ('\u{3251}'..='\u{325F}').contains(&c) || ('\u{32B1}'..='\u{32BF}').contains(&c);
        let marker = circled || c == '▸' || c == '→' || c == '•';
        if marker && !cur.trim().is_empty() {
            lines.push(cur.trim().to_string());
            cur.clear();
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        lines.push(cur.trim().to_string());
    }
    lines
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;

    type CFStringRef = *const c_void;
    type CFIndex = isize;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CFRange {
        location: CFIndex,
        length: CFIndex,
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn DCSCopyTextDefinition(dictionary: *const c_void, text: CFStringRef, range: CFRange) -> CFStringRef;
        fn DCSGetTermRangeInString(dictionary: *const c_void, text: CFStringRef, offset: CFIndex) -> CFRange;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCharacters(alloc: *const c_void, chars: *const u16, len: CFIndex) -> CFStringRef;
        fn CFStringGetLength(s: CFStringRef) -> CFIndex;
        fn CFStringGetCharacters(s: CFStringRef, range: CFRange, buffer: *mut u16);
        fn CFRelease(p: *const c_void);
    }

    /// 自动释放的 CFString。
    struct Cf(CFStringRef);

    impl Cf {
        fn new(text: &str) -> Option<Cf> {
            let units: Vec<u16> = text.encode_utf16().collect();
            let s = unsafe { CFStringCreateWithCharacters(std::ptr::null(), units.as_ptr(), units.len() as CFIndex) };
            (!s.is_null()).then_some(Cf(s))
        }

        fn text(&self) -> String {
            unsafe {
                let len = CFStringGetLength(self.0);
                let mut buf = vec![0u16; len.max(0) as usize];
                CFStringGetCharacters(self.0, CFRange { location: 0, length: len }, buf.as_mut_ptr());
                String::from_utf16_lossy(&buf)
            }
        }
    }

    impl Drop for Cf {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) }
        }
    }

    /// 释义；查不到返回 None。`start`/`len` 是 UTF-16 单位。
    pub fn define(text: &str, start: usize, len: usize) -> Option<String> {
        let s = Cf::new(text)?;
        let r = CFRange { location: start as CFIndex, length: len as CFIndex };
        let def = unsafe { DCSCopyTextDefinition(std::ptr::null(), s.0, r) };
        if def.is_null() {
            return None;
        }
        Some(Cf(def).text()).filter(|d| !d.trim().is_empty())
    }

    /// `offset`（UTF-16）处那个词的范围 (起点, 长度)。
    pub fn term_range(text: &str, offset: usize) -> Option<(usize, usize)> {
        let s = Cf::new(text)?;
        let r = unsafe { DCSGetTermRangeInString(std::ptr::null(), s.0, offset as CFIndex) };
        // kCFNotFound = -1
        (r.location >= 0 && r.length > 0).then_some((r.location as usize, r.length as usize))
    }
}

#[cfg(not(target_os = "macos"))]
mod mac {
    pub fn define(_: &str, _: usize, _: usize) -> Option<String> {
        None
    }

    pub fn term_range(_: &str, _: usize) -> Option<(usize, usize)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_senses() {
        let raw = "rune | BrE ruːn | noun ① Linguistics 如尼字母 ② (stone) 如尼文石块▸ to cast the runes 算命→ road 1";
        assert_eq!(
            format(raw),
            ["rune | BrE ruːn | noun", "① Linguistics 如尼字母", "② (stone) 如尼文石块", "▸ to cast the runes 算命", "→ road 1"]
        );
        assert_eq!(format("plain"), ["plain"]);
    }

    /// 依赖本机词典，CI 上不跑：cargo test live_dict -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_dict() {
        let e = lookup_at("many complex roads are paved with jade", 25).unwrap();
        assert_eq!(e.term, "paved");
        assert!(e.lines[0].starts_with("pave"));
        println!("{:?}", lookup("mangroves"));
        println!("{:?}", lookup_at("花果山上有一块仙石", 5));
    }
}

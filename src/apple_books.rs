//! 从 macOS“图书”App（Apple Books）导入：读它的书库清单，列出 EPUB 和 PDF。
//!
//! 书不复制，书架直接指向图书 App 里的文件（EPUB 在那里是解压好的文件夹）。
//! 商店买的书有版权保护（DRM），只能在图书 App 里读，列出来但不能选。

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub title: String,
    pub author: String,
    pub kind: Kind,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Epub,
    Pdf,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Epub => "EPUB",
            Kind::Pdf => "PDF",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// 商店买的书
    Drm,
    /// 清单里有，但文件不在这台 Mac 上（还在 iCloud 里）
    Missing,
}

/// 图书 App 的书库目录。
pub fn library_dirs() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return Vec::new() };
    vec![
        home.join("Library/Containers/com.apple.BKAgentService/Data/Documents/iBooks/Books"),
        home.join("Library/Mobile Documents/iCloud~com~apple~iBooks/Documents"),
    ]
}

pub fn scan() -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = Vec::new();
    let mut found_dir = false;
    let mut seen: Vec<PathBuf> = Vec::new();
    for dir in library_dirs() {
        if !dir.is_dir() {
            continue;
        }
        found_dir = true;
        let listed = read_list(&dir.join("Books.plist"));
        for e in listed.into_iter().chain(loose_files(&dir)) {
            // 清单里的路径和目录里看到的可能写法不同（符号链接等），按真实路径去重
            let real = std::fs::canonicalize(&e.path).unwrap_or_else(|_| e.path.clone());
            if !seen.contains(&real) {
                seen.push(real);
                out.push(e);
            }
        }
    }
    if !found_dir {
        return Err("没找到“图书”App 的书库。用“图书”App 打开过书之后再试。".into());
    }
    out.sort_by(|a, b| (a.status != Status::Ok).cmp(&(b.status != Status::Ok)).then_with(|| a.title.cmp(&b.title)));
    Ok(out)
}

/// Books.plist：每本书的路径、书名、作者。
fn read_list(plist: &Path) -> Vec<Entry> {
    let Ok(v) = plist::Value::from_file(plist) else { return Vec::new() };
    let Some(books) = v.as_dictionary().and_then(|d| d.get("Books")).and_then(|b| b.as_array()) else {
        return Vec::new();
    };
    books
        .iter()
        .filter_map(|b| {
            let d = b.as_dictionary()?;
            let s = |k: &str| d.get(k).and_then(|v| v.as_string()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let path = PathBuf::from(s("path")?);
            let kind = kind_of(&path)?;
            let title = s("itemName").or_else(|| s("BKDisplayName")).unwrap_or_else(|| stem(&path));
            Some(entry(path, title, s("artistName").unwrap_or_default(), kind))
        })
        .collect()
}

/// 清单里没有、但放在书库目录里的文件（比如 iCloud 云盘里的“图书”文件夹）。
fn loose_files(dir: &Path) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .filter_map(|f| {
            let path = f.path();
            let kind = kind_of(&path)?;
            // EPUB 在这里的文件夹名是一串编号，书名从书里读
            let title = match kind {
                Kind::Epub => crate::epub::title(&path),
                Kind::Pdf => None,
            };
            Some(entry(path.clone(), title.unwrap_or_else(|| stem(&path)), String::new(), kind))
        })
        .collect()
}

fn entry(path: PathBuf, title: String, author: String, kind: Kind) -> Entry {
    let status = if !path.exists() {
        Status::Missing
    } else if kind == Kind::Epub && is_store_book(&path) {
        Status::Drm
    } else {
        Status::Ok
    };
    Entry { path, title, author, kind, status }
}

fn kind_of(p: &Path) -> Option<Kind> {
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "epub" => Some(Kind::Epub),
        "pdf" => Some(Kind::Pdf),
        _ => None,
    }
}

/// 商店买的书带 sinf.xml（FairPlay 版权保护）。
fn is_store_book(p: &Path) -> bool {
    p.is_dir() && (p.join("META-INF/sinf.xml").exists() || p.join("META-INF/rights.xml").exists())
}

fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_books_plist() {
        let dir = std::env::temp_dir().join(format!("nr-books-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("own.epub/META-INF")).unwrap();
        std::fs::create_dir_all(dir.join("store.epub/META-INF")).unwrap();
        std::fs::write(dir.join("store.epub/META-INF/sinf.xml"), "").unwrap();
        std::fs::write(dir.join("a.pdf"), "%PDF").unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();

        let book = |path: &str, name: &str, artist: Option<&str>| {
            let mut d = plist::Dictionary::new();
            d.insert("path".into(), dir.join(path).to_string_lossy().into_owned().into());
            d.insert("itemName".into(), name.into());
            if let Some(a) = artist {
                d.insert("artistName".into(), a.into());
            }
            plist::Value::Dictionary(d)
        };
        let mut root = plist::Dictionary::new();
        root.insert(
            "Books".into(),
            plist::Value::Array(vec![
                book("own.epub", "自己的书", Some("某人")),
                book("store.epub", "买的书", None),
                book("gone.epub", "在云端", None),
                book("a.pdf", "一本 PDF", None),
            ]),
        );
        plist::Value::Dictionary(root).to_file_binary(dir.join("Books.plist")).unwrap();

        let mut list = read_list(&dir.join("Books.plist"));
        list.sort_by(|a, b| a.title.cmp(&b.title));
        let got: Vec<(&str, &str, Kind, Status)> = list.iter().map(|e| (e.title.as_str(), e.author.as_str(), e.kind, e.status)).collect();
        assert_eq!(
            got,
            [
                ("一本 PDF", "", Kind::Pdf, Status::Ok),
                ("买的书", "", Kind::Epub, Status::Drm),
                ("在云端", "", Kind::Epub, Status::Missing),
                ("自己的书", "某人", Kind::Epub, Status::Ok),
            ]
        );
        // 目录里的散文件也能找到，非书文件忽略
        let loose: Vec<String> = loose_files(&dir).into_iter().map(|e| e.title).collect();
        assert!(loose.contains(&"a".to_string()) && !loose.contains(&"notes".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

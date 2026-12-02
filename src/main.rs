// Windows 下不弹出黑色命令行窗口
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod apple_books;
mod book;
mod clean;
mod dict;
mod fonts;
mod notes;
mod state;
mod translate;
mod epub;
mod pdf;
mod tts;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    // 支持 `novel-reader 小说.txt` 或在系统里用“打开方式”传入文件
    let initial = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .find(|p| !p.to_string_lossy().starts_with('-'));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("小说阅读器")
            .with_app_id("novel-reader")
            .with_inner_size([1100.0, 800.0])
            .with_min_inner_size([520.0, 380.0])
            .with_drag_and_drop(true)
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
                    .unwrap_or_default(),
            ),
        ..Default::default()
    };
    eframe::run_native(
        "novel-reader",
        options,
        Box::new(move |cc| Ok(Box::new(app::ReaderApp::new(cc, initial)))),
    )
}

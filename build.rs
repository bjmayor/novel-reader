// Windows 可执行文件的图标和版本信息（其他平台不需要）
fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "小说阅读器");
        res.set("FileDescription", "小说阅读器");
        res.compile().expect("编译 Windows 资源失败");
    }
    println!("cargo:rerun-if-changed=assets/icon.ico");
}

fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/app.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("ProductName", "Tuns");
        res.set("FileDescription", "Tuns Music Player");
        res.compile().expect("写入 Windows 图标资源失败");
    }
}

// 把 assets/icon.ico 與版本資訊嵌入 Windows 執行檔（檔案總管、捷徑、工作列會顯示這個圖示）。
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("FileDescription", "BigEdit");
        res.set("ProductName", "BigEdit");
        res.compile().expect("無法嵌入 Windows 資源（icon）");
    }
}

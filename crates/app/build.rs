fn main() {
    println!("cargo:rerun-if-changed=lynko.ico");
    slint_build::compile("ui/app.slint").unwrap();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let _ = winresource::WindowsResource::new()
            .set_icon("lynko.ico")
            .set("FileDescription", "Lynko")
            .set("ProductName", "Lynko")
            .compile();
    }
}

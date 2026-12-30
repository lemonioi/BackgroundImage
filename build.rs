fn main() {
    println!("cargo:rerun-if-changed=assets/lemon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("SKIP_ICON_RESOURCE").is_err()
    {
        // 把柠檬图标编进 exe（MSVC 用 rc.exe，gnu 用 windres，winresource 自动处理）
        winresource::WindowsResource::new()
            .set_icon("assets/lemon.ico")
            .compile()
            .expect("编译图标资源失败");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=assets/cliprust.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/cliprust.ico")
            .compile()
            .expect("cannot embed ClipRust icon");
    }
}

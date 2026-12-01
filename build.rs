fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/app.ico")
            .set("FileDescription", "MSRP Launcher")
            .set("ProductName", "MSRP Launcher")
            .compile()
            .expect("compile Windows branding");
    }
    println!("cargo:rerun-if-changed=assets/app.ico");
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config).expect("compile UI");
    println!("cargo:rerun-if-changed=lang");
}

fn main() {
    build_route_agent();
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

fn build_route_agent() {
    use std::{env, fs, path::PathBuf, process::Command};
    println!("cargo:rerun-if-changed=packaging/RouteAgent.java");
    println!("cargo:rerun-if-env-changed=JAVA_HOME");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let classes = out.join("route-classes");
    fs::create_dir_all(&classes).unwrap();
    let tool = |name: &str| {
        let path = env::var_os("JAVA_HOME")
            .map(|home| PathBuf::from(home).join("bin").join(name))
            .unwrap_or_else(|| PathBuf::from(name));
        Command::new(path)
    };
    assert!(
        tool("javac")
            .args([
                "-source",
                "17",
                "-target",
                "17",
                "--add-exports",
                "java.base/jdk.internal.org.objectweb.asm=ALL-UNNAMED",
                "-d"
            ])
            .arg(&classes)
            .arg("packaging/RouteAgent.java")
            .status()
            .expect("JDK 17+ required")
            .success()
    );
    let manifest = out.join("route.mf");
    fs::write(
        &manifest,
        "Premain-Class: msrp.RouteAgent\nCan-Retransform-Classes: true\n",
    )
    .unwrap();
    assert!(
        tool("jar")
            .arg("cfm")
            .arg(out.join("route.jar"))
            .arg(manifest)
            .arg("-C")
            .arg(classes)
            .arg(".")
            .status()
            .unwrap()
            .success()
    );
    // Exercise premain with a hostname without depending on external DNS.
    assert!(
        tool("java")
            .arg(format!(
                "-javaagent:{}=localhost,relay-test.invalid,192.0.2.1",
                out.join("route.jar").display()
            ))
            .arg("-version")
            .status()
            .unwrap()
            .success(),
        "RouteAgent DNS self-check failed"
    );
}

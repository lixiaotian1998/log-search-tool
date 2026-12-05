fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=../ui");
        println!("cargo:rerun-if-changed=icons");
        tauri_build::build();
    }
}

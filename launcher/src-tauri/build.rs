fn main() {
    // 把主 crate 的版本号带进编译期环境变量，界面「关于」页与侧栏用它显示版本。
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let parent = manifest.join("..").join("..").join("Cargo.toml");
    if let Ok(text) = std::fs::read_to_string(&parent) {
        if let Some(version) = text.lines().find_map(|line| {
            line.trim()
                .strip_prefix("version = \"")
                .and_then(|rest| rest.strip_suffix('"'))
        }) {
            println!("cargo:rustc-env=HEARCLEAR_VERSION={version}");
        }
    }
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    tauri_build::build()
}

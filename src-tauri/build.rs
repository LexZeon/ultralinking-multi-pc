use std::{env, fs, path::PathBuf};

fn main() {
    // 发布流程里的版本标签（v0.1.0-build.68），给 `ultralinking version` 用
    println!("cargo:rerun-if-env-changed=REL_TAG");
    embed_locales();
    tauri_build::build()
}

/// 把 ../src/locales/*.json 全部打进程序，并刷新 index.json。
/// 加语言只需要加一个 json 文件，这里不用改。
fn embed_locales() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../src/locales");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut codes: Vec<String> = fs::read_dir(&dir)
        .expect("找不到 src/locales")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .filter(|c| c != "index")
        .collect();
    codes.sort();

    let mut code = String::from("pub static LOCALES: &[(&str, &str)] = &[\n");
    for c in &codes {
        let path = dir.join(format!("{c}.json")).canonicalize().unwrap();
        println!("cargo:rerun-if-changed={}", path.display());
        code += &format!("    ({c:?}, include_str!({:?})),\n", path.display().to_string());
    }
    code += "];\n";
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("locales.rs");
    fs::write(out, code).unwrap();

    let index = format!("{}\n", serde_json::to_string(&codes).unwrap());
    let index_path = dir.join("index.json");
    if fs::read_to_string(&index_path).ok().as_deref() != Some(index.as_str()) {
        let _ = fs::write(index_path, index);
    }
}

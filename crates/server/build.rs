//! 내장 웹 클라이언트(`client/dist`) 감시 — agent-core 의 build.rs 와 같은 규칙.
//! 릴리스 빌드는 파일을 실행 파일에 넣으므로 dist 가 바뀌면 다시 빌드한다.
use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let client = Path::new(&manifest).join("../../client");
    let dist = client.join("dist");
    let release = std::env::var("PROFILE").map(|p| p == "release").unwrap_or(false);
    if release {
        if dist.exists() {
            println!("cargo::rerun-if-changed={}", dist.display());
        } else if client.exists() {
            println!("cargo::rerun-if-changed={}", client.display());
        }
    }
}

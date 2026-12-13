//! 내장 웹 클라이언트(`client/dist`) 감시.
//!
//! - 디버그 빌드: rust-embed 가 실행 중에 디스크에서 직접 읽으므로 다시 빌드할 필요 없음.
//! - 릴리스 빌드: 파일을 exe 에 넣으므로 `client/dist` 가 바뀌면(또는 새로 생기면) 다시 빌드.
//!   dist 가 아직 없으면 `client/` 폴더를 감시한다(없는 경로를 감시하면 매번 다시 빌드되므로).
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

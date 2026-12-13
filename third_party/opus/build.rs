//! libopus 공식 소스를 cc 로 정적 빌드한다 (cmake 없이). 소스 목록은 libopus 의 *_sources.mk 에서 읽는다.
use std::path::{Path, PathBuf};

/// `NAME = \` 다음 줄들의 `.c` 경로
fn mk_list(mk: &Path, var: &str) -> Vec<String> {
    let text = std::fs::read_to_string(mk).unwrap_or_else(|e| panic!("{} 읽기 실패: {e}", mk.display()));
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let l = line.trim();
        if !inside {
            if let Some(rest) = l.strip_prefix(var) {
                if rest.trim_start().starts_with('=') {
                    inside = true;
                    let v = rest.trim_start().trim_start_matches('=').trim().trim_end_matches('\\').trim();
                    if v.ends_with(".c") {
                        out.push(v.to_string());
                    }
                }
            }
            continue;
        }
        let v = l.trim_end_matches('\\').trim();
        if v.ends_with(".c") {
            out.push(v.to_string());
        }
        if !l.ends_with('\\') {
            break;
        }
    }
    assert!(!out.is_empty(), "{} 에 {var} 없음", mk.display());
    out
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("libopus");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=libopus");
    let mut files = Vec::new();
    for (mk, var) in [
        ("celt_sources.mk", "CELT_SOURCES"),
        ("silk_sources.mk", "SILK_SOURCES"),
        ("silk_sources.mk", "SILK_SOURCES_FLOAT"),
        ("opus_sources.mk", "OPUS_SOURCES"),
        ("opus_sources.mk", "OPUS_SOURCES_FLOAT"),
    ] {
        files.extend(mk_list(&root.join(mk), var));
    }
    let mut b = cc::Build::new();
    b.files(files.iter().map(|f| root.join(f)))
        .include(root.join("include"))
        .include(root.join("celt"))
        .include(root.join("silk"))
        .include(root.join("silk/float"))
        .include(root.join("src"))
        .define("OPUS_BUILD", None)
        // C99 가변 길이 배열 (clang 은 맥·mingw 모두 지원)
        .define("VAR_ARRAYS", "1")
        .define("HAVE_LRINT", "1")
        .define("HAVE_LRINTF", "1")
        .define("HAVE_STDINT_H", "1")
        .define("PACKAGE_VERSION", "\"1.5.2\"")
        .opt_level(2)
        .warnings(false);
    b.compile("opus");
}

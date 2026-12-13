//! 윈도우 대상일 때 아이콘·버전 정보·매니페스트 리소스를 넣는다 (llvm-mingw 의 windres 사용).
//! windres 를 못 찾으면 경고만 하고 리소스 없이 빌드한다.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    // 웹 클라이언트 빌드 결과가 바뀌면 다시 빌드 (rust-embed 는 폴더 추가/삭제를 추적하지 않는다)
    println!("cargo:rerun-if-changed=../../client/dist");
    println!("cargo:rerun-if-changed=res/taildesk.ico");
    println!("cargo:rerun-if-changed=res/taildesk.manifest");
    println!("cargo:rerun-if-env-changed=WINDRES");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:warning=MSVC 대상은 리소스(아이콘·버전)를 넣지 않습니다 (gnullvm 대상 권장)");
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let Some(windres) = find_windres() else {
        println!("cargo:warning=windres 를 찾지 못해 아이콘·버전 리소스 없이 빌드합니다");
        return;
    };

    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let mut nums: Vec<u32> = version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .take(3)
        .map(|s| s.parse().unwrap_or(0))
        .collect();
    nums.resize(4, 0);
    let vcomma = nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");

    let ico = rc_path(&manifest_dir.join("res").join("taildesk.ico"));
    let manifest = rc_path(&manifest_dir.join("res").join("taildesk.manifest"));
    let rc = format!(
        r#"#pragma code_page(65001)
1 ICON "{ico}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {vcomma}
PRODUCTVERSION {vcomma}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "041204B0"
    BEGIN
      VALUE "CompanyName", "tndnjstl"
      VALUE "FileDescription", "TailDesk 원격 데스크톱 클라이언트"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "TailDesk"
      VALUE "OriginalFilename", "TailDesk.exe"
      VALUE "ProductName", "TailDesk"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0412, 1200
  END
END
"#
    );
    let rc_file = out_dir.join("taildesk.rc");
    std::fs::write(&rc_file, rc).unwrap();
    let obj = out_dir.join("taildesk-res.o");
    let status = Command::new(&windres)
        .arg("-O")
        .arg("coff")
        .arg("-i")
        .arg(&rc_file)
        .arg("-o")
        .arg(&obj)
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bins={}", obj.display());
        }
        Ok(s) => panic!("windres 실패: {s}"),
        Err(e) => panic!("windres 실행 실패 ({}): {e}", windres.display()),
    }
}

fn rc_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

fn find_windres() -> Option<PathBuf> {
    if let Ok(w) = env::var("WINDRES") {
        return Some(PathBuf::from(w));
    }
    let names = ["x86_64-w64-mingw32-windres", "llvm-windres", "windres"];
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            for n in names {
                let p = dir.join(n);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    if let Some(home) = env::var_os("HOME") {
        let p = PathBuf::from(home).join(".local/toolchains/llvm-mingw/bin/x86_64-w64-mingw32-windres");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

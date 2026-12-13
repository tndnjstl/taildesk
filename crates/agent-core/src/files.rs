//! `file` 데이터채널: begin → 바이너리 조각들 → end. 받은 파일은 플랫폼이 알려준 다운로드 폴더에 저장
//! (begin 에 `dir` 이 있으면 그 폴더 — 파일 관리자에서 아무 폴더로 올리기).
//! 결과는 control 의 `fileStatus`. 이름이 겹치면 ` (1)`, ` (2)` … 를 붙인다.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use taildesk_proto::{AgentControl, DesktopCommand, DesktopEvent, FileControl};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use crate::core::Core;

pub enum FileMsg {
    Text(Bytes),
    Binary(Bytes),
}

/// 받는 중인 파일. 끝나지 않고 버려지면(세션 종료·취소·오류) 지운다.
struct Incoming {
    id: String,
    path: PathBuf,
    file: Option<tokio::fs::File>,
    size: u64,
    received: u64,
    done: bool,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if !self.done {
            self.file.take();
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn status(id: &str, ok: bool, path: Option<String>, error: Option<String>, received: u64) -> AgentControl {
    AgentControl::FileStatus { id: id.to_string(), ok, path, error, received }
}

/// 파일 이름에서 경로·위험 문자를 없앤다.
pub fn sanitize_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    let cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    let cleaned: String = cleaned.chars().take(180).collect();
    // 윈도우 예약 이름
    let stem_upper = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem_upper.as_str())
        || ((stem_upper.starts_with("COM") || stem_upper.starts_with("LPT")) && stem_upper.len() == 4 && stem_upper.as_bytes()[3].is_ascii_digit());
    if cleaned.is_empty() {
        "file".to_string()
    } else if reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

/// `a.zip` → `a (1).zip` 형식의 후보 이름
fn numbered(name: &str, n: u32) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{} ({n}){}", &name[..i], &name[i..]),
        _ => format!("{name} ({n})"),
    }
}

/// 겹치지 않는 새 파일 만들기 (create_new 라 경쟁 상황에서도 덮어쓰지 않음)
async fn create_unique(dir: &Path, name: &str) -> std::io::Result<(PathBuf, tokio::fs::File)> {
    for n in 0..10_000u32 {
        let cand = if n == 0 { name.to_string() } else { numbered(name, n) };
        let p = dir.join(&cand);
        match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&p).await {
            Ok(f) => return Ok((p, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("빈 이름을 찾지 못했습니다"))
}

fn fallback_download_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    if let Some(h) = home {
        let d = PathBuf::from(h).join("Downloads");
        if d.is_dir() {
            return d;
        }
    }
    std::env::temp_dir().join("taildesk-downloads")
}

async fn download_dir(core: &Core) -> PathBuf {
    match core.request(|req| DesktopCommand::GetDownloadDir { req }, Duration::from_secs(5)).await {
        Ok(DesktopEvent::DownloadDir { path: Some(p), .. }) if !p.is_empty() => PathBuf::from(p),
        _ => fallback_download_dir(),
    }
}

pub async fn file_task(core: Arc<Core>, session: String, mut rx: mpsc::Receiver<FileMsg>) {
    let mut cur: Option<Incoming> = None;
    // 보기 전용 등으로 거절한 전송의 id (그 바이너리는 버림)
    let mut rejected = false;
    while let Some(m) = rx.recv().await {
        match m {
            FileMsg::Text(t) => {
                let Ok(ctl) = serde_json::from_slice::<FileControl>(&t) else {
                    tracing::debug!("file: 알 수 없는 메시지");
                    continue;
                };
                match ctl {
                    FileControl::Begin { id, name, size, dir: target } => {
                        if let Some(old) = cur.take() {
                            core.send_to(&session, status(&old.id, false, None, Some("새 파일이 시작되어 취소됨".into()), old.received));
                        }
                        rejected = false;
                        if core.is_view_only(&session) {
                            rejected = true;
                            core.send_to(&session, status(&id, false, None, Some("보기 전용 세션은 파일을 보낼 수 없습니다".into()), 0));
                            continue;
                        }
                        let dir = match target {
                            Some(t) => match crate::fsmgr::clean_path(&t) {
                                Ok(p) if tokio::fs::metadata(&p).await.map(|m| m.is_dir()).unwrap_or(false) => p,
                                Ok(p) => {
                                    rejected = true;
                                    core.send_to(&session, status(&id, false, None, Some(format!("폴더가 없습니다: {}", crate::fsmgr::show(&p))), 0));
                                    continue;
                                }
                                Err(e) => {
                                    rejected = true;
                                    core.send_to(&session, status(&id, false, None, Some(e), 0));
                                    continue;
                                }
                            },
                            None => download_dir(&core).await,
                        };
                        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
                            rejected = true;
                            core.send_to(&session, status(&id, false, None, Some(format!("폴더를 만들 수 없습니다: {} ({e})", dir.display())), 0));
                            continue;
                        }
                        match create_unique(&dir, &sanitize_name(&name)).await {
                            Ok((path, file)) => {
                                tracing::info!("파일 받기 시작: {} ({size} 바이트)", path.display());
                                cur = Some(Incoming { id, path, file: Some(file), size, received: 0, done: false });
                            }
                            Err(e) => {
                                rejected = true;
                                core.send_to(&session, status(&id, false, None, Some(format!("파일을 만들 수 없습니다: {e}")), 0));
                            }
                        }
                    }
                    FileControl::End { id } => {
                        let Some(mut inc) = cur.take() else { continue };
                        if inc.id != id {
                            cur = Some(inc);
                            continue;
                        }
                        let flushed = match inc.file.as_mut() {
                            Some(f) => f.flush().await.and(f.sync_all().await),
                            None => Ok(()),
                        };
                        inc.file.take();
                        let msg = if let Err(e) = flushed {
                            status(&id, false, None, Some(format!("저장 실패: {e}")), inc.received)
                        } else if inc.received != inc.size {
                            status(&id, false, None, Some(format!("크기가 맞지 않습니다 (받음 {} / 예상 {})", inc.received, inc.size)), inc.received)
                        } else {
                            inc.done = true;
                            tracing::info!("파일 저장: {} ({} 바이트)", inc.path.display(), inc.received);
                            status(&id, true, Some(inc.path.display().to_string()), None, inc.received)
                        };
                        core.send_to(&session, msg);
                    }
                    FileControl::Cancel { id } => {
                        if cur.as_ref().is_some_and(|c| c.id == id) {
                            let inc = cur.take().unwrap();
                            core.send_to(&session, status(&id, false, None, Some("취소됨".into()), inc.received));
                        }
                    }
                }
            }
            FileMsg::Binary(b) => {
                if rejected {
                    continue;
                }
                let Some(inc) = cur.as_mut() else { continue };
                let res = match inc.file.as_mut() {
                    Some(f) => f.write_all(&b).await,
                    None => Ok(()),
                };
                inc.received += b.len() as u64;
                if let Err(e) = res {
                    let inc = cur.take().unwrap();
                    core.send_to(&session, status(&inc.id, false, None, Some(format!("쓰기 실패: {e}")), inc.received));
                    rejected = true;
                } else if inc.received > inc.size {
                    let inc = cur.take().unwrap();
                    core.send_to(&session, status(&inc.id, false, None, Some("알린 크기보다 많이 받았습니다".into()), inc.received));
                    rejected = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(sanitize_name("a.zip"), "a.zip");
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("C:\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_name("a<b>c?.txt"), "a_b_c_.txt");
        assert_eq!(sanitize_name(".."), "file");
        assert_eq!(sanitize_name(""), "file");
        assert_eq!(sanitize_name("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_name("한글 파일.pdf"), "한글 파일.pdf");
        assert_eq!(numbered("a.zip", 1), "a (1).zip");
        assert_eq!(numbered("archive.tar.gz", 2), "archive.tar (2).gz");
        assert_eq!(numbered("README", 1), "README (1)");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (1)");
    }

    #[tokio::test]
    async fn unique_create() {
        let dir = std::env::temp_dir().join(format!("taildesk-files-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (p1, _f1) = create_unique(&dir, "a.txt").await.unwrap();
        let (p2, _f2) = create_unique(&dir, "a.txt").await.unwrap();
        assert_eq!(p1.file_name().unwrap(), "a.txt");
        assert_eq!(p2.file_name().unwrap(), "a (1).txt");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

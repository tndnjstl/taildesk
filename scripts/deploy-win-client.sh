#!/bin/bash
# 윈도우 클라이언트(TailDesk.exe) 교차 빌드 → HP(ssh 별칭 windows)에 설치 → 시작 메뉴 바로가기 → 서버 모드 시험
#   scripts/deploy-win-client.sh             빌드 + 설치 + 시험
#   scripts/deploy-win-client.sh --build     빌드만 (dist/TailDesk.exe)
#   scripts/deploy-win-client.sh --no-test   시험 생략
#   WIN_HOST=windows                         ssh 별칭
#
# 설치 위치: C:\Program Files\TailDesk\Client\TailDesk.exe
#   (C:\Program Files\TailDesk\ 에는 windows 담당의 taildesk.exe(CLI)가 들어가는데,
#    NTFS 는 대소문자를 구분하지 않아 TailDesk.exe 와 같은 파일이 되므로 하위 폴더에 둔다)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
WIN_HOST="${WIN_HOST:-windows}"
MODE="${1:-}"
TARGET=x86_64-pc-windows-gnullvm

source "$HOME/.cargo/env" 2>/dev/null || true
[ -d /Library/Developer/CommandLineTools ] && export DEVELOPER_DIR=/Library/Developer/CommandLineTools
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target-shells}"

bash "$ROOT/scripts/ensure-client-dist.sh"

echo "▶ 교차 빌드 ($TARGET)"
cargo build --release --target "$TARGET" -p taildesk-client-win
EXE="$CARGO_TARGET_DIR/$TARGET/release/TailDesk.exe"
mkdir -p "$ROOT/dist"
cp "$EXE" "$ROOT/dist/TailDesk.exe"
echo "✓ dist/TailDesk.exe ($(du -h "$EXE" | cut -f1))"
[ "$MODE" = "--build" ] && exit 0

# PowerShell 스크립트(표준입력)를 UTF-8 BOM .ps1 로 HP 에 올려 -File 로 실행 (한글이 깨지지 않게)
PS_N=0
run_ps() {
  PS_N=$((PS_N + 1))
  local tmp name
  tmp="$(mktemp -t taildesk-ps)"
  name="deploy-client-$PS_N.ps1"
  {
    printf '\xef\xbb\xbf'
    echo '[Console]::OutputEncoding = [Text.Encoding]::UTF8'
    echo '$ProgressPreference = "SilentlyContinue"'
    cat
  } > "$tmp"
  scp -q "$tmp" "$WIN_HOST:taildesk-staging/$name"
  rm -f "$tmp"
  ssh -o ConnectTimeout=15 "$WIN_HOST" "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"\$env:USERPROFILE\\taildesk-staging\\$name\""
}

echo "▶ 복사 → $WIN_HOST"
ssh -o ConnectTimeout=15 "$WIN_HOST" 'New-Item -ItemType Directory -Force -Path "$env:USERPROFILE\taildesk-staging" | Out-Null'
scp -q "$EXE" "$WIN_HOST:taildesk-staging/TailDesk.exe"

echo "▶ 설치"
run_ps <<'PS'
$ErrorActionPreference = 'Stop'
$src = Join-Path $env:USERPROFILE 'taildesk-staging\TailDesk.exe'
$dir = 'C:\Program Files\TailDesk\Client'
$dst = Join-Path $dir 'TailDesk.exe'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
# 지난번에 밀어 둔 옛 파일 정리 (아직 실행 중이면 남겨 둔다)
Get-ChildItem $dir -Filter 'TailDesk.exe.old*' -ErrorAction SilentlyContinue | ForEach-Object {
  try { Remove-Item $_.FullName -Force -ErrorAction Stop } catch {}
}
try {
  Copy-Item $src $dst -Force -ErrorAction Stop
} catch {
  # 누군가 실행 중이면 덮어쓸 수 없다 → 실행 중인 파일은 이름만 바꾸고 새 파일을 넣는다 (프로세스는 건드리지 않음)
  $old = 'TailDesk.exe.old-' + (Get-Date -Format 'yyyyMMddHHmmss')
  Rename-Item $dst $old
  Copy-Item $src $dst -Force
  Write-Output "실행 중이던 TailDesk.exe 를 $old 로 바꾸고 새로 넣었습니다"
}
$lnk = 'C:\ProgramData\Microsoft\Windows\Start Menu\Programs\TailDesk.lnk'
$sh = New-Object -ComObject WScript.Shell
$s = $sh.CreateShortcut($lnk)
$s.TargetPath = $dst
$s.WorkingDirectory = $dir
$s.IconLocation = "$dst,0"
$s.Description = 'TailDesk 원격 데스크톱'
$s.Save()
$v = (Get-Item $dst).VersionInfo
Write-Output ("설치됨: {0} ({1:N0} 바이트, 버전 {2})" -f $dst, (Get-Item $dst).Length, $v.ProductVersion)
Write-Output "바로가기: $lnk"
PS

[ "$MODE" = "--no-test" ] && exit 0

echo "▶ 시험: --serve-only --port 47901 (ssh 세션 안, 화면에 창 없음)"
run_ps <<'PS'
$ErrorActionPreference = 'Stop'
$dst = 'C:\Program Files\TailDesk\Client\TailDesk.exe'
$p = Start-Process -FilePath $dst -ArgumentList '--serve-only','--port','47901' -PassThru -WindowStyle Hidden
try {
  $ok = $false
  for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 200
    try { $null = Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 'http://127.0.0.1:47901/__taildesk/ping'; $ok = $true; break } catch {}
  }
  if (-not $ok) { throw '서버가 뜨지 않았습니다' }
  $index = Invoke-WebRequest -UseBasicParsing -TimeoutSec 5 'http://127.0.0.1:47901/'
  Write-Output ("GET /           → {0} {1} ({2} 바이트)" -f $index.StatusCode, $index.Headers['Content-Type'], $index.RawContentLength)
  $title = [regex]::Match($index.Content, '<title>(.*?)</title>').Groups[1].Value
  Write-Output "  title: $title"
  $peers = Invoke-WebRequest -UseBasicParsing -TimeoutSec 10 'http://127.0.0.1:47901/api/peers'
  $j = $peers.Content | ConvertFrom-Json
  Write-Output ("GET /api/peers → {0}, 기기 {1}개" -f $peers.StatusCode, $j.peers.Count)
  foreach ($x in $j.peers) {
    $td = if ($x.taildesk) { "TailDesk " + $x.taildesk.version } else { "-" }
    Write-Output ("  {0,-22} {1,-16} {2,-8} online={3} self={4} {5}" -f $x.name, $x.ip, $x.os, $x.online, $x.isSelf, $td)
  }
  # 클립보드 왕복 (ssh 세션의 창 스테이션 클립보드라 콘솔 사용자에게는 영향 없음)
  $h = @{ 'x-taildesk' = '1' }
  $word = 'taildesk-클립보드-' + (Get-Random)
  $body = [Text.Encoding]::UTF8.GetBytes((@{ text = $word } | ConvertTo-Json -Compress))
  $null = Invoke-WebRequest -UseBasicParsing -Method Post -Headers $h -ContentType 'application/json; charset=utf-8' -Body $body 'http://127.0.0.1:47901/__taildesk/clipboard'
  $r = Invoke-WebRequest -UseBasicParsing -Headers $h 'http://127.0.0.1:47901/__taildesk/clipboard'
  $back = ([Text.Encoding]::UTF8.GetString($r.RawContentStream.ToArray()) | ConvertFrom-Json).text
  Write-Output ("클립보드 왕복  → {0}" -f $(if ($back -eq $word) { "일치 ($word)" } else { "불일치: '$back'" }))
} finally {
  Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
}
PS
echo "✓ 완료"

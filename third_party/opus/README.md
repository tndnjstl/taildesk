# taildesk-opus-sys

TailDesk 원격 소리(Opus 48kHz 스테레오) 인코딩용 libopus 정적 빌드.

- 원본: <https://downloads.xiph.org/releases/opus/opus-1.5.2.tar.gz>
  (SHA-256 `65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1`, xiph 공개 SHA256SUMS 와 일치 확인)
- `libopus/` 에는 빌드에 필요한 부분만 남겼다: `include/ src/ celt/ silk/`(+ `silk/float`), 소스 목록 `*_sources.mk`,
  `COPYING`(BSD 3조항)·`AUTHORS`·`README`. 지운 것: 시험·데모 프로그램, `dnn/`(심층 PLC·DRED·OSCE — 쓰지 않음),
  고정소수점 `silk/fixed`, MIPS, 빌드 시스템 파일.
- `build.rs` 가 `*_sources.mk` 의 `CELT_SOURCES`·`SILK_SOURCES`·`SILK_SOURCES_FLOAT`·`OPUS_SOURCES`·`OPUS_SOURCES_FLOAT`
  를 읽어 `cc` 로 컴파일한다 (cmake 불필요). SIMD 는 끔(런타임 CPU 감지 코드 없음) — 20ms 스테레오 인코딩은 이래도
  코어 하나의 1% 안팎.
- 맥(aarch64/x86_64 apple-darwin)과 윈도우(`x86_64-pc-windows-gnullvm`, llvm-mingw clang) 모두 정적 링크, 외부 DLL 없음.

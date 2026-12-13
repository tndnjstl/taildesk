// swift-tools-version:5.9
// TailDesk 맥 클라이언트 (AppKit + WKWebView). Xcode 없이 Command Line Tools 의 SwiftPM 으로 빌드한다.
//   ./build.sh  → build/TailDesk.app (웹 클라이언트 번들 + 서명)
import PackageDescription

let package = Package(
    name: "TailDesk",
    platforms: [.macOS(.v13)],
    targets: [
        .executableTarget(
            name: "TailDesk",
            path: "Sources/TailDesk",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("WebKit"),
            ]
        )
    ],
    swiftLanguageVersions: [.v5]
)

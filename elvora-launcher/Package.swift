// swift-tools-version:5.9
import Foundation
import PackageDescription

let packageRoot = URL(fileURLWithPath: #filePath).deletingLastPathComponent().path

let package = Package(
    name: "ElvoraLauncher",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "Elvora", targets: ["Elvora"]),
        .executable(name: "elvora-tool", targets: ["elvora-tool"]),
        // The product is built as `elvora-cli` because macOS filesystems compare `Elvora` and
        // `elvora` as the same path; the app bundle installs this product under the public name
        // `elvora` (scripts/bundle.sh).
        .executable(name: "elvora-cli", targets: ["ElvoraCommand"]),
    ],
    dependencies: [
        // Google's WebRTC, prebuilt (BSD-3-Clause), for voice in parties: arm64 and x86_64.
        .package(url: "https://github.com/stasel/WebRTC.git", exact: "155.0.0"),
        // LiveKit's client (Apache-2.0), for the optional media server: share plays with more
        // viewers than the mesh holds and big party calls. It brings its own renamed WebRTC
        // (LiveKitWebRTC), which links beside stasel's.
        .package(url: "https://github.com/livekit/client-sdk-swift.git", exact: "2.18.0"),
    ],
    targets: [
        // Game folders, SELF unwrapping, patches and the conversion into a Mac bundle: no UI.
        // Archive, SELF and theme-song byte work lives in the Rust backend (`elvora-backend`).
        .target(name: "ElvoraCore", path: "Sources/ElvoraCore"),
        // C declarations for the native Rust ASTRIX Vision engine (`elvora-astrix`).
        .target(name: "CAstrix", path: "Sources/CAstrix", publicHeadersPath: "include"),
        // ASTRIX Vision: a thin Swift host for ScreenCaptureKit capture and the Metal preview,
        // over the native Rust Metal frame-generation engine. It has no dependency on ARCANE's
        // guest CPU or graphics backend.
        .target(name: "AstrixVision", dependencies: ["ElvoraCore", "CAstrix"], path: "Sources/AstrixVision",
                linkerSettings: [
                    .linkedFramework("Metal"), .linkedFramework("MetalKit"),
                    .linkedFramework("ScreenCaptureKit"), .linkedFramework("CoreVideo"),
                    .linkedFramework("CoreFoundation"), .linkedFramework("CoreGraphics"),
                    .linkedFramework("QuartzCore"), .linkedFramework("AppKit"),
                    .linkedFramework("Foundation"),
                    // Build `libelvora_astrix.a` first with scripts/build-rust.sh; one explicit
                    // release archive avoids mixing a stale release with a debug library.
                    .unsafeFlags(["-L\(packageRoot)/rust/target/release", "-lelvora_astrix"]),
                ]),
        // Share play's audio device for WebRTC: the game's sound in, the received sound out.
        .target(name: "CShareAudio", dependencies: [.product(name: "WebRTC", package: "WebRTC")], path: "Sources/CShareAudio"),
        // Share play over WebRTC: the host's stream to each viewer and a viewer's side of it.
        .target(name: "ElvoraSharePlay", dependencies: ["ElvoraCore", "CShareAudio", .product(name: "WebRTC", package: "WebRTC")], path: "Sources/ElvoraSharePlay"),
        // The optional media server (LiveKit): a big share play's picture and sound published once,
        // watched from it, and a big party's voice.
        .target(name: "ElvoraMediaServer", dependencies: ["ElvoraCore", .product(name: "LiveKit", package: "client-sdk-swift")], path: "Sources/ElvoraMediaServer"),
        // Online play's game packets between players over WebRTC data channels.
        .target(name: "ElvoraOnline", dependencies: ["ElvoraCore", "CShareAudio", .product(name: "WebRTC", package: "WebRTC")], path: "Sources/ElvoraOnline"),
        // The PS5-style launcher.
        .executableTarget(name: "Elvora", dependencies: ["ElvoraCore", "AstrixVision", "ElvoraSharePlay", "ElvoraOnline", "ElvoraMediaServer", .product(name: "WebRTC", package: "WebRTC")], path: "Sources/Elvora"),
        // The shared, versioned command surface used by both command-line entry points.
        .target(name: "ElvoraCLI", dependencies: ["ElvoraCore"], path: "Sources/ElvoraCLI"),
        // The public `elvora` command.
        .executableTarget(name: "ElvoraCommand", dependencies: ["ElvoraCLI"], path: "Sources/ElvoraCommand"),
        // A reproducible live-window probe for ASTRIX Vision, with measured counters and
        // source/generated frame exports. It uses the same target as the launcher.
        .executableTarget(name: "AstrixVisionProbe", dependencies: ["AstrixVision"], path: "Sources/AstrixVisionProbe"),
        // The same pipeline from the command line, for scripted checks. Its older commands stay.
        .executableTarget(name: "elvora-tool", dependencies: ["ElvoraCore", "ElvoraCLI"], path: "Sources/elvora-tool"),
        // Unit tests of the core, run with `swift test`.
        .testTarget(name: "ElvoraCoreTests", dependencies: ["ElvoraCore"], path: "Tests/ElvoraCoreTests", exclude: ["Fixtures"]),
        // Share play's WebRTC wiring end to end in one process, with a synthetic picture.
        .testTarget(name: "ElvoraSharePlayTests", dependencies: ["ElvoraSharePlay"], path: "Tests/ElvoraSharePlayTests"),
        // The media server end to end against a LiveKit dev server, when CONCORDIA_LIVEKIT_URL names one.
        .testTarget(name: "ElvoraMediaServerTests", dependencies: ["ElvoraMediaServer"], path: "Tests/ElvoraMediaServerTests"),
        // Online play end to end in one process: two launchers, two fake engines, real data channels.
        .testTarget(name: "ElvoraOnlineTests", dependencies: ["ElvoraOnline"], path: "Tests/ElvoraOnlineTests"),
        // The launcher's English texts against l10n/en.json.
        .testTarget(name: "ElvoraTests", dependencies: ["Elvora"], path: "Tests/ElvoraTests"),
        // ASTRIX Vision's Metal correctness and bounded-memory checks.
        .testTarget(name: "AstrixVisionTests", dependencies: ["AstrixVision"], path: "Tests/AstrixVisionTests"),
        // The command surface: parsing, schema matching and JSON-safe encoding (no GUI needed).
        .testTarget(name: "ElvoraCLITests", dependencies: ["ElvoraCLI", "ElvoraCore"], path: "Tests/ElvoraCLITests"),
    ]
)

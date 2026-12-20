import AppKit
import CAstrix
import CoreGraphics
import CoreMedia
import CoreVideo
import ElvoraCore
import Foundation
import ScreenCaptureKit

/// A live ScreenCaptureKit source for ASTRIX Vision. It captures the largest on-screen window
/// belonging to a recognised game/runtime, never an arbitrary application, with a bounded
/// output size and a three-deep queue.
///
/// This type never creates a synthetic frame. If permission or a real window is missing, it
/// reports a failure and leaves the pipeline empty.
public final class VisionCapture: NSObject, VisionFrameSource, SCStreamOutput, SCStreamDelegate,
    @unchecked Sendable {
    public private(set) var sourceDescription = "No source"
    /// The captured game area and its display, in ScreenCaptureKit's global top-left points.
    /// The preview uses these to sit exactly over the real game window.
    public private(set) var sourceArea: CGRect?
    public private(set) var sourceDisplayFrame: CGRect?
    public private(set) var sourceDisplayID: CGDirectDisplayID?

    /// Set these before calling `start()`. They are read once when the stream is created, so a
    /// later change cannot race the capture queue.
    public var onFrame: (@Sendable (VisionFrame) -> Void)?
    public var onState: (@Sendable (VisionState, String) -> Void)?

    private let quality: VisionQuality
    private let queue = DispatchQueue(label: "org.elvora.astrix-vision.capture", qos: .userInitiated)
    let lifecycle = VisionCaptureLifecycle()
    private var output: Output?
    /// Serializes state publication with teardown so a running callback cannot be delivered after
    /// stop has cleared the handler.
    private let stateLock = NSLock()
    private var stateHandler: (@Sendable (VisionState, String) -> Void)?

    public init(quality: VisionQuality) {
        self.quality = quality
        super.init()
    }

    public func start() async throws {
        guard let token = lifecycle.begin() else { return }

        stateLock.lock()
        if lifecycle.isCurrent(token) { stateHandler = onState }
        stateLock.unlock()
        publishStateIfCurrent(token, .starting, "Checking Screen Recording permission…")

        do {
            // Asking only when the permission is absent avoids a prompt on every toggle.
            let permitted = CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess()
            guard permitted else { throw VisionSourceError.permissionDenied }

            let content: SCShareableContent
            do {
                content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            } catch {
                throw VisionSourceError.capture(error.localizedDescription)
            }
            guard lifecycle.isCurrent(token) else { throw CancellationError() }

            guard let window = Self.pickWindow(in: content),
                  let app = window.owningApplication else {
                throw VisionSourceError.noWindow
            }
            guard let display = content.displays.first(where: { $0.frame.intersects(window.frame) }) ?? content.displays.first else {
                throw VisionSourceError.noWindow
            }
            guard lifecycle.isCurrent(token) else { throw CancellationError() }

            // Capture the game's application through the display filter, not a window-only filter:
            // window-only capture can be throttled when the Metal preview covers the game. The
            // sourceRect crops the game area and the filter excludes this process's preview.
            let area = GameWindowArea.capture(window: window.frame, display: display.frame, titleBar: Self.titleBar)
            let filter = SCContentFilter(display: display, including: [app], exceptingWindows: [])
            let size = GameWindowArea.outputSize(
                area: area.size,
                scale: CGFloat(filter.pointPixelScale),
                maxWidth: quality.maxWidth,
                maxHeight: quality.maxHeight
            )

            let configuration = SCStreamConfiguration()
            configuration.sourceRect = area
            configuration.width = size.width
            configuration.height = size.height
            configuration.minimumFrameInterval = CMTime(value: 1, timescale: 60)
            configuration.pixelFormat = kCVPixelFormatType_32BGRA
            configuration.colorSpaceName = CGColorSpace.sRGB
            configuration.queueDepth = 3
            configuration.showsCursor = false
            configuration.capturesAudio = false

            let output = Output(onFrame: onFrame, onState: onState)
            let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
            guard lifecycle.isCurrent(token) else {
                output.cancel()
                throw CancellationError()
            }

            do {
                try stream.addStreamOutput(output, type: .screen, sampleHandlerQueue: queue)
            } catch {
                output.cancel()
                let wrapped = VisionSourceError.capture(error.localizedDescription)
                publishStateIfCurrent(token, .failed(wrapped.localizedDescription), "")
                _ = lifecycle.cancel(token)
                throw wrapped
            }

            let owner = window.owningApplication?.applicationName ?? "unknown process"
            let title = window.title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let description = title.isEmpty ? owner : "\(owner) — \(title)"
            let capturedArea = CGRect(x: display.frame.minX + area.minX,
                                      y: display.frame.minY + area.minY,
                                      width: area.width, height: area.height)
            _ = try await startPrepared(token: token, stream: stream, output: output,
                                        description: description, area: capturedArea,
                                        displayFrame: display.frame,
                                        displayID: display.displayID,
                                        size: CGSize(width: size.width, height: size.height))
        } catch is CancellationError {
            // A cancelled task has no stream to publish. A concurrent stop already invalidated
            // the token; this also releases a token cancelled for another reason.
            _ = lifecycle.cancel(token)
            return
        } catch let error as VisionSourceError {
            switch error {
            case .noWindow:
                publishStateIfCurrent(token, .noSource(error.localizedDescription), "")
            default:
                publishStateIfCurrent(token, .failed(error.localizedDescription), "")
            }
            _ = lifecycle.cancel(token)
            throw error
        } catch {
            let wrapped = VisionSourceError.capture(error.localizedDescription)
            publishStateIfCurrent(token, .failed(wrapped.localizedDescription), "")
            _ = lifecycle.cancel(token)
            throw wrapped
        }
    }

    /// The shared post-preparation start path. Production calls it after it has found the real
    /// window and built the stream; the regression test calls it with a gated stream. Keeping
    /// the lifecycle and commit here means the test exercises the same ordering as the app.
    func startPrepared(token: UInt64,
                       stream: any VisionCaptureStream,
                       output: Output,
                       description: String,
                       area: CGRect,
                       displayFrame: CGRect,
                       displayID: CGDirectDisplayID,
                       size: CGSize) async throws -> Bool {
        let state = onState
        do {
            let didStart = try await lifecycle.start(stream, token: token,
                                                     cancelOutput: { output.cancel() })
            guard didStart else { return false }

            let committed = lifecycle.commitIfRunning(token) {
                self.output = output
                self.sourceArea = area
                self.sourceDisplayFrame = displayFrame
                self.sourceDisplayID = displayID
                self.sourceDescription = description
            }
            guard committed else {
                output.cancel()
                return false
            }
            publishStateIfCurrent(token, .running,
                                  "\(description) · \(Int(size.width))×\(Int(size.height)) source",
                                  handler: state)
            return true
        } catch {
            let wrapped = VisionSourceError.capture(error.localizedDescription)
            publishStateIfCurrent(token, .failed(wrapped.localizedDescription), "", handler: state)
            _ = lifecycle.cancel(token)
            throw wrapped
        }
    }

    public func stop() {
        stateLock.lock()
        _ = lifecycle.stop()
        output?.cancel()
        output = nil
        clearSourceState()
        // Drop the callbacks before the asynchronous stopCapture. A late sample or failure from
        // this stream must not reach a new run.
        stateHandler = nil
        onFrame = nil
        onState = nil
        stateLock.unlock()
    }

    deinit {
        // `deinit` cannot await; the lifecycle hands the stream to its detached cleanup task.
        _ = lifecycle.stop()
        output?.cancel()
    }

    private func publishStateIfCurrent(_ token: UInt64, _ state: VisionState, _ detail: String,
                                       handler: (@Sendable (VisionState, String) -> Void)? = nil) {
        stateLock.lock()
        defer { stateLock.unlock() }
        guard lifecycle.isCurrent(token), let handler = handler ?? stateHandler else { return }
        handler(state, detail)
    }

    private func clearSourceState() {
        sourceDescription = "No source"
        sourceArea = nil
        sourceDisplayFrame = nil
        sourceDisplayID = nil
    }

    /// A titled window's title bar height in points, as the existing clip recorder computes it.
    private static var titleBar: CGFloat {
        NSWindow.frameRect(forContentRect: NSRect(x: 0, y: 0, width: 100, height: 100), styleMask: [.titled]).height - 100
    }

    /// The biggest normal window on screen, excluding this process. A title clearly belonging to
    /// the game or its runtime wins over a larger unrelated window.
    private static func pickWindow(in content: SCShareableContent) -> SCWindow? {
        let current = ProcessInfo.processInfo.processIdentifier
        let windows = content.windows.filter { window in
            guard window.isOnScreen, window.windowLayer == 0,
                  window.frame.width >= 480, window.frame.height >= 270,
                  window.owningApplication?.processID != current else { return false }
            return !(window.title?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
        }
        guard !windows.isEmpty else { return nil }

        // Capturing the largest window regardless of what it is would let a browser or this
        // editor silently masquerade as a game feed. Only a recognised game/runtime window is a
        // valid ASTRIX source; with none, the honest result is “no source”.
        let preferredWords = ["gta", "grand theft", "victory", "scarlett", "wine", "americas"]
        let preferred = windows.filter { window in
            let title = (window.title ?? "").lowercased()
            let owner = (window.owningApplication?.applicationName ?? "").lowercased()
            return preferredWords.contains { title.contains($0) || owner.contains($0) }
        }
        return preferred.max { lhs, rhs in
            lhs.frame.width * lhs.frame.height < rhs.frame.width * rhs.frame.height
        }
    }

    // MARK: - SCStreamDelegate

    public func stream(_ stream: SCStream, didStopWithError error: Error) {
        stateLock.lock()
        guard lifecycle.isCurrentStream(stream) else {
            stateLock.unlock()
            return
        }
        _ = lifecycle.stop()
        output?.cancel()
        output = nil
        clearSourceState()
        let handler = stateHandler
        stateHandler = nil
        onFrame = nil
        onState = nil
        handler?(.failed(error.localizedDescription), "")
        stateLock.unlock()
    }

    /// A bounded 32×18 luma comparison owned by the Rust engine. Internal rather than private so
    /// the transition thresholds can be checked without a display or ScreenCaptureKit permission.
    static func sceneFlags(previous: [Float], current: [Float]) -> (cut: Bool, duplicate: Bool) {
        guard previous.count == current.count, !previous.isEmpty else { return (false, false) }
        let flags = previous.withUnsafeBufferPointer { old in
            current.withUnsafeBufferPointer { new in
                astrix_scene_flags(old.baseAddress, new.baseAddress, previous.count)
            }
        }
        return (flags.cut, flags.duplicate)
    }

    // MARK: - Frames

    /// Receives complete screen frames on the capture queue, keeps their PTS and sequence, and
    /// flags a genuine scene cut from a 32×18 luma sample.
    final class Output: NSObject, SCStreamOutput, @unchecked Sendable {
        private let onFrame: (@Sendable (VisionFrame) -> Void)?
        private let onState: (@Sendable (VisionState, String) -> Void)?
        private var sequence: UInt64 = 0
        private var previousLuma: [Float]?
        private let activeLock = NSLock()
        private var active = true

        init(onFrame: (@Sendable (VisionFrame) -> Void)?,
             onState: (@Sendable (VisionState, String) -> Void)?) {
            self.onFrame = onFrame
            self.onState = onState
        }

        func cancel() {
            activeLock.lock()
            active = false
            activeLock.unlock()
        }

        var isActive: Bool {
            activeLock.lock()
            defer { activeLock.unlock() }
            return active
        }

        func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer,
                    of type: SCStreamOutputType) {
            activeLock.lock()
            let stillActive = active
            activeLock.unlock()
            guard stillActive, type == .screen, sample.isValid else { return }
            guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
                  let raw = attachments.first?[.status] as? Int,
                  SCFrameStatus(rawValue: raw) == .complete,
                  let pixels = CMSampleBufferGetImageBuffer(sample) else { return }

            let luma = Self.lumaSample(of: pixels)
            let flags = previousLuma.map { VisionCapture.sceneFlags(previous: $0, current: luma) } ?? (cut: false, duplicate: false)
            if !luma.isEmpty { previousLuma = luma }

            let frame = VisionFrame(
                pixelBuffer: pixels,
                timestamp: CMSampleBufferGetPresentationTimeStamp(sample),
                sequence: sequence,
                sceneCut: flags.cut,
                isDuplicate: flags.duplicate
            )
            sequence &+= 1
            onFrame?(frame)
        }

        /// 32×18 samples of BT.709 luma from a BGRA buffer, sampled by the Rust engine. This is a
        /// bounded heuristic for a scene cut, not a motion estimate and never a substitute for a
        /// frame.
        private static func lumaSample(of pixels: CVPixelBuffer) -> [Float] {
            guard CVPixelBufferGetPixelFormatType(pixels) == kCVPixelFormatType_32BGRA else { return [] }
            guard CVPixelBufferLockBaseAddress(pixels, .readOnly) == kCVReturnSuccess,
                  let base = CVPixelBufferGetBaseAddress(pixels) else { return [] }
            defer { CVPixelBufferUnlockBaseAddress(pixels, .readOnly) }

            let width = CVPixelBufferGetWidth(pixels)
            let height = CVPixelBufferGetHeight(pixels)
            let bytesPerRow = CVPixelBufferGetBytesPerRow(pixels)
            guard width > 0, height > 0, bytesPerRow >= width * 4 else { return [] }
            var result = [Float](repeating: 0, count: 32 * 18)
            let sampled = result.withUnsafeMutableBufferPointer { output -> Bool in
                guard let destination = output.baseAddress else { return false }
                return astrix_luma_sample(base.assumingMemoryBound(to: UInt8.self), width, height,
                                          bytesPerRow, destination)
            }
            return sampled ? result : []
        }

    }
}

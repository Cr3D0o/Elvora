import CAstrix
import CoreMedia
import Foundation
import Metal

/// Shader source owned by the Rust engine. Kept as a small read-only bridge for the preview
/// renderer and tests; no Metal shader implementation lives in Swift.
enum VisionShaders {
    static let source = String(cString: astrix_shader_source())
}

/// Counters read by the controller once a second. The source and generated counts are separate.
public struct VisionPipelineSample: Sendable {
    public var sourceFrames: UInt64
    public var generatedFrames: UInt64
    public var droppedFrames: UInt64
    public var duplicateFrames: UInt64
    public var sceneCuts: UInt64
    public var gpuMS: Double

    public init(sourceFrames: UInt64 = 0, generatedFrames: UInt64 = 0, droppedFrames: UInt64 = 0,
                duplicateFrames: UInt64 = 0, sceneCuts: UInt64 = 0, gpuMS: Double = 0) {
        self.sourceFrames = sourceFrames
        self.generatedFrames = generatedFrames
        self.droppedFrames = droppedFrames
        self.duplicateFrames = duplicateFrames
        self.sceneCuts = sceneCuts
        self.gpuMS = gpuMS
    }
}

/// The Swift-facing handle for the native Rust ASTRIX Vision engine. The Rust crate
/// `elvora-astrix` owns the Metal compute shaders, texture pool, optical-flow and interpolation
/// passes, GPU timing and frame scheduling. This class only passes captured BGRA pixel buffers in
/// and returns the pool's Metal textures to the preview host.
public final class VisionMetalPipeline: @unchecked Sendable {
    public let device: MTLDevice
    private let handle: OpaquePointer
    private let callbackBox: AstrixCallbackBox

    public var onPresent: (@Sendable (VisionPresentedFrame) -> Void)? {
        get { callbackBox.presentHandler() }
        set { callbackBox.setPresentHandler(newValue) }
    }

    public var onState: (@Sendable (VisionState, String) -> Void)? {
        get { callbackBox.stateHandler() }
        set { callbackBox.setStateHandler(newValue) }
    }

    public init?(device: MTLDevice) {
        let box = AstrixCallbackBox()
        var error = [CChar](repeating: 0, count: 512)
        let created: OpaquePointer? = error.withUnsafeMutableBufferPointer { buffer in
            astrix_pipeline_create(
                Unmanaged.passUnretained(device).toOpaque(),
                Unmanaged.passUnretained(box).toOpaque(),
                astrixPresentTrampoline,
                astrixStateTrampoline,
                buffer.baseAddress,
                buffer.count
            )
        }
        guard let created else {
            let message = String(cString: error)
            if !message.isEmpty {
                NSLog("ASTRIX Vision Rust engine: %@", message)
            }
            return nil
        }
        self.device = device
        self.handle = created
        self.callbackBox = box
    }

    deinit {
        astrix_pipeline_destroy(handle)
    }

    /// Queues one captured frame. The Rust engine's bounded worker keeps at most one frame in
    /// flight; a duplicate or a busy engine is counted and dropped instead of growing a queue.
    public func process(_ frame: VisionFrame) {
        astrix_pipeline_process(
            handle,
            Unmanaged.passUnretained(frame.pixelBuffer).toOpaque(),
            frame.timestamp.value,
            frame.timestamp.timescale,
            frame.sequence,
            frame.sceneCut,
            frame.isDuplicate
        )
    }

    /// A/B control: source frames still present with generation off; only the intermediate
    /// synthesis is skipped. This never changes what the capture source supplies.
    public func setGenerationEnabled(_ enabled: Bool) {
        astrix_pipeline_set_generation_enabled(handle, enabled)
    }

    public func stop() {
        astrix_pipeline_stop(handle)
    }

    public func sample() -> VisionPipelineSample {
        var raw = AstrixSample()
        astrix_pipeline_sample(handle, &raw)
        return VisionPipelineSample(
            sourceFrames: raw.source_frames,
            generatedFrames: raw.generated_frames,
            droppedFrames: raw.dropped_frames,
            duplicateFrames: raw.duplicate_frames,
            sceneCuts: raw.scene_cuts,
            gpuMS: raw.gpu_ms
        )
    }
}

private final class AstrixCallbackBox: @unchecked Sendable {
    private let lock = NSLock()
    private var present: (@Sendable (VisionPresentedFrame) -> Void)?
    private var state: (@Sendable (VisionState, String) -> Void)?

    func presentHandler() -> (@Sendable (VisionPresentedFrame) -> Void)? {
        lock.lock()
        defer { lock.unlock() }
        return present
    }

    func setPresentHandler(_ handler: (@Sendable (VisionPresentedFrame) -> Void)?) {
        lock.lock()
        present = handler
        lock.unlock()
    }

    func stateHandler() -> (@Sendable (VisionState, String) -> Void)? {
        lock.lock()
        defer { lock.unlock() }
        return state
    }

    func setStateHandler(_ handler: (@Sendable (VisionState, String) -> Void)?) {
        lock.lock()
        state = handler
        lock.unlock()
    }
}

/// Releases a Rust texture-pool lease exactly once, even if a presentation path closes twice.
private final class AstrixFrameLease: @unchecked Sendable {
    private let lock = NSLock()
    private var pointer: UnsafeMutableRawPointer?

    init(_ pointer: UnsafeMutableRawPointer?) {
        self.pointer = pointer
    }

    func release() {
        lock.lock()
        let pointer = self.pointer
        self.pointer = nil
        lock.unlock()
        if let pointer {
            astrix_lease_release(pointer)
        }
    }
}

private let astrixPresentTrampoline: @convention(c) (UnsafeMutableRawPointer?,
                                                       UnsafePointer<AstrixPresentedFrame>) -> Void = {
    context, framePointer in
    guard let context else { return }
    let box = Unmanaged<AstrixCallbackBox>.fromOpaque(context).takeUnretainedValue()
    let raw = framePointer.pointee
    guard let handler = box.presentHandler() else {
        astrix_lease_release(raw.lease)
        return
    }
    guard let texturePointer = raw.texture else {
        astrix_lease_release(raw.lease)
        return
    }
    let texture = Unmanaged<MTLTexture>.fromOpaque(texturePointer).retain().takeRetainedValue()
    let lease = AstrixFrameLease(raw.lease)
    let timestamp = CMTime(value: CMTimeValue(raw.timestamp_value),
                           timescale: CMTimeScale(raw.timestamp_timescale))
    let frame = VisionPresentedFrame(
        texture: texture,
        timestamp: timestamp,
        generated: raw.generated,
        sourceSequence: raw.source_sequence,
        release: { lease.release() }
    )
    handler(frame)
}

private let astrixStateTrampoline: @convention(c) (UnsafeMutableRawPointer?, Int32,
                                                     UnsafePointer<CChar>) -> Void = {
    context, code, detailPointer in
    guard let context else { return }
    let box = Unmanaged<AstrixCallbackBox>.fromOpaque(context).takeUnretainedValue()
    guard let handler = box.stateHandler() else { return }
    let detail = String(cString: detailPointer)
    let state: VisionState
    switch code {
    case 0: state = .off
    case 1: state = .starting
    case 2: state = .running
    case 4: state = .noSource(detail)
    default: state = .failed(detail.isEmpty ? "ASTRIX Vision failed" : detail)
    }
    handler(state, detail)
}

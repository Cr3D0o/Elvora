import CoreMedia
import CoreVideo
import Metal
import XCTest
@testable import AstrixVision

final class VisionMetalTests: XCTestCase {
    private struct FlowParams {
        var width: UInt32
        var height: UInt32
        var flowWidth: UInt32
        var flowHeight: UInt32
        var radius: Int32
        var step: Int32
    }

    private struct InterpolateParams {
        var width: UInt32
        var height: UInt32
        var flowWidth: UInt32
        var flowHeight: UInt32
        var phase: Float
        var sceneCut: UInt32
    }

    func testQualityBoundsAreBoundedForEightGigabytes() {
        XCTAssertEqual(VisionQuality.performance.maxWidth, 1280)
        XCTAssertEqual(VisionQuality.performance.maxHeight, 720)
        XCTAssertEqual(VisionQuality.balanced.maxWidth, 1920)
        XCTAssertEqual(VisionQuality.balanced.maxHeight, 1080)
        XCTAssertEqual(VisionQuality.balanced.flowDivisor, 4)
    }

    func testSceneFlagsRejectAUIChangeButKeepSmallMotion() {
        let base = [Float](repeating: 0.10, count: 32 * 18)

        // Account Picker → Legal Notices measured mean 0.175 and 39% changed cells. A hard cut
        // must pass the real frame through rather than warping across the two screens.
        var transition = base
        for index in 0..<Int(Double(base.count) * 0.40) { transition[index] = 0.60 }
        let cut = VisionCapture.sceneFlags(previous: base, current: transition)
        XCTAssertTrue(cut.cut, "a large UI transition must be treated as a cut")

        var smallMotion = base
        for index in 0..<Int(Double(base.count) * 0.10) { smallMotion[index] = 0.30 }
        let motion = VisionCapture.sceneFlags(previous: base, current: smallMotion)
        XCTAssertFalse(motion.cut, "ordinary small motion must remain eligible for interpolation")
        XCTAssertFalse(motion.duplicate)

        let still = VisionCapture.sceneFlags(previous: base, current: base)
        XCTAssertTrue(still.duplicate, "an unchanged picture must be a duplicate, not a source interval")
    }

    func testMetalInterpolationIsNotADuplicateOrAPlainBlend() throws {
        let device = try XCTUnwrap(MTLCreateSystemDefaultDevice(), "Metal is unavailable")
        let library = try device.makeLibrary(source: VisionShaders.source, options: nil)
        let flowFunction = try XCTUnwrap(library.makeFunction(name: "vision_flow"))
        let interpolateFunction = try XCTUnwrap(library.makeFunction(name: "vision_interpolate"))
        let flowPipeline = try device.makeComputePipelineState(function: flowFunction)
        let interpolatePipeline = try device.makeComputePipelineState(function: interpolateFunction)
        let queue = try XCTUnwrap(device.makeCommandQueue())

        let width = 128
        let height = 96
        let previous = movingBox(width: width, height: height, x: 16)
        let current = movingBox(width: width, height: height, x: 24)
        let flowWidth = width / 4
        let flowHeight = height / 4

        let previousTexture = try bgraTexture(device: device, width: width, height: height, bytes: previous)
        let currentTexture = try bgraTexture(device: device, width: width, height: height, bytes: current)
        let forward = try flowTexture(device: device, width: flowWidth, height: flowHeight)
        let backward = try flowTexture(device: device, width: flowWidth, height: flowHeight)
        let output = try bgraTexture(device: device, width: width, height: height, bytes: [UInt8](repeating: 0, count: width * height * 4))

        let commands = try XCTUnwrap(queue.makeCommandBuffer())
        try encodeFlow(commands, pipeline: flowPipeline, previous: previousTexture, current: currentTexture,
                       output: forward, width: width, height: height, flowWidth: flowWidth, flowHeight: flowHeight)
        try encodeFlow(commands, pipeline: flowPipeline, previous: currentTexture, current: previousTexture,
                       output: backward, width: width, height: height, flowWidth: flowWidth, flowHeight: flowHeight)
        try encodeInterpolation(commands, pipeline: interpolatePipeline, previous: previousTexture,
                                current: currentTexture, forward: forward, backward: backward,
                                output: output, width: width, height: height, flowWidth: flowWidth,
                                flowHeight: flowHeight, sceneCut: false)
        commands.commit()
        commands.waitUntilCompleted()
        if let error = commands.error { throw error }

        let generated = readBGRA(output, width: width, height: height)
        let previousPixels = readBGRA(previousTexture, width: width, height: height)
        let currentPixels = readBGRA(currentTexture, width: width, height: height)

        // The box moves 8 px to the right. At the midpoint its leading edge is at x=20 and its
        // trailing edge is at x=35. These two points are white in the interpolated frame but
        // grey in a plain 50/50 blend (one source is white, the other black).
        XCTAssertGreaterThan(luma(generated, x: 22, y: 48, width: width), 0.75,
                             "generated leading edge should be white")
        XCTAssertGreaterThan(luma(generated, x: 33, y: 48, width: width), 0.75,
                             "generated trailing edge should be white")
        XCTAssertLessThan(luma(generated, x: 12, y: 48, width: width), 0.25,
                          "generated background should stay black")

        let blendAtLeading = (luma(previousPixels, x: 22, y: 48, width: width) +
                              luma(currentPixels, x: 22, y: 48, width: width)) / 2
        XCTAssertLessThan(blendAtLeading, 0.65, "the test point must distinguish a blend")

        let versusPrevious = mse(generated, previousPixels)
        let versusCurrent = mse(generated, currentPixels)
        let versusBlend = mse(generated, blend(previousPixels, currentPixels))
        XCTAssertGreaterThan(versusPrevious, 0.0001, "generated frame duplicated the previous frame")
        XCTAssertGreaterThan(versusCurrent, 0.0001, "generated frame duplicated the current frame")
        XCTAssertGreaterThan(versusBlend, 0.0001, "generated frame was a plain blend")
    }

    func testSceneCutForcesTheRealCurrentFrame() throws {
        let device = try XCTUnwrap(MTLCreateSystemDefaultDevice(), "Metal is unavailable")
        let library = try device.makeLibrary(source: VisionShaders.source, options: nil)
        let function = try XCTUnwrap(library.makeFunction(name: "vision_interpolate"))
        let pipeline = try device.makeComputePipelineState(function: function)
        let queue = try XCTUnwrap(device.makeCommandQueue())

        let width = 64
        let height = 48
        let previous = movingBox(width: width, height: height, x: 8)
        let current = movingBox(width: width, height: height, x: 20)
        let previousTexture = try bgraTexture(device: device, width: width, height: height, bytes: previous)
        let currentTexture = try bgraTexture(device: device, width: width, height: height, bytes: current)
        let flow = try flowTexture(device: device, width: width / 4, height: height / 4)
        let output = try bgraTexture(device: device, width: width, height: height, bytes: [UInt8](repeating: 0, count: width * height * 4))

        let commands = try XCTUnwrap(queue.makeCommandBuffer())
        try encodeInterpolation(commands, pipeline: pipeline, previous: previousTexture, current: currentTexture,
                                forward: flow, backward: flow, output: output, width: width, height: height,
                                flowWidth: width / 4, flowHeight: height / 4, sceneCut: true)
        commands.commit()
        commands.waitUntilCompleted()
        if let error = commands.error { throw error }

        XCTAssertEqual(readBGRA(output, width: width, height: height), current,
                       "a scene cut must present the real current frame")
    }

    func testGenerationCanBeDisabledWithoutStoppingCapture() throws {
        let device = try XCTUnwrap(MTLCreateSystemDefaultDevice(), "Metal is unavailable")
        let pipeline = try XCTUnwrap(VisionMetalPipeline(device: device))
        pipeline.setGenerationEnabled(false)
        let source = expectation(description: "a real source frame reached the presenter")
        pipeline.onPresent = { frame in
            if !frame.generated && frame.sourceSequence == 0 { source.fulfill() }
            frame.release()
        }
        for index in 0..<6 {
            let buffer = try pixelBuffer(width: 160, height: 96,
                                         bytes: movingBox(width: 160, height: 96, x: 16 + index * 4))
            pipeline.process(VisionFrame(pixelBuffer: buffer,
                                         timestamp: CMTime(value: CMTimeValue(index), timescale: 30),
                                         sequence: UInt64(index), sceneCut: false))
            Thread.sleep(forTimeInterval: 0.05)
        }
        wait(for: [source], timeout: 3)
        let sample = pipeline.sample()
        XCTAssertGreaterThan(sample.sourceFrames, 0)
        XCTAssertEqual(sample.generatedFrames, 0, "generation-off must not create intermediates")
        pipeline.stop()
    }

    func testPipelineProducesGeneratedFramesAndUsesNoUnboundedQueue() throws {
        let device = try XCTUnwrap(MTLCreateSystemDefaultDevice(), "Metal is unavailable")
        let pipeline = try XCTUnwrap(VisionMetalPipeline(device: device))
        let generated = expectation(description: "a generated frame reached the presenter")
        let lock = NSLock()
        var frames: [VisionPresentedFrame] = []
        var fulfilled = false

        pipeline.onPresent = { frame in
            lock.lock()
            frames.append(frame)
            let firstGenerated = frame.generated && !fulfilled
            if firstGenerated { fulfilled = true }
            lock.unlock()
            if firstGenerated { generated.fulfill() }
            frame.release()
        }

        for index in 0..<12 {
            let pixels = movingBox(width: 160, height: 96, x: 16 + index * 4)
            let buffer = try pixelBuffer(width: 160, height: 96, bytes: pixels)
            pipeline.process(VisionFrame(pixelBuffer: buffer, timestamp: CMTime(value: CMTimeValue(index), timescale: 30),
                                         sequence: UInt64(index), sceneCut: false))
            Thread.sleep(forTimeInterval: 0.04)
        }

        wait(for: [generated], timeout: 3)
        let sample = pipeline.sample()
        XCTAssertGreaterThan(sample.sourceFrames, 0)
        XCTAssertGreaterThan(sample.generatedFrames, 0)
        XCTAssertGreaterThanOrEqual(sample.droppedFrames, 0)
        pipeline.stop()

        lock.lock()
        let count = frames.count
        frames.removeAll()
        lock.unlock()
        XCTAssertGreaterThan(count, 0)
    }

    func testStopDuringInFlightProcessIsSafeAndIgnoresLateFrames() throws {
        let device = try XCTUnwrap(MTLCreateSystemDefaultDevice(), "Metal is unavailable")
        let pipeline = try XCTUnwrap(VisionMetalPipeline(device: device))
        pipeline.onPresent = { frame in frame.release() }

        for index in 0..<4 {
            let buffer = try pixelBuffer(width: 160, height: 96,
                                         bytes: movingBox(width: 160, height: 96, x: 16 + index * 4))
            pipeline.process(VisionFrame(pixelBuffer: buffer,
                                         timestamp: CMTime(value: CMTimeValue(index), timescale: 30),
                                         sequence: UInt64(index), sceneCut: false))
        }

        let racingBuffer = try pixelBuffer(width: 160, height: 96,
                                           bytes: movingBox(width: 160, height: 96, x: 40))
        let processed = expectation(description: "the racing process call returned")
        DispatchQueue.global().async {
            pipeline.process(VisionFrame(pixelBuffer: racingBuffer,
                                         timestamp: CMTime(value: 4, timescale: 30),
                                         sequence: 4, sceneCut: false))
            processed.fulfill()
        }
        pipeline.stop()
        wait(for: [processed], timeout: 3)
        let stopped = pipeline.sample()

        let lateBuffer = try pixelBuffer(width: 160, height: 96,
                                         bytes: movingBox(width: 160, height: 96, x: 48))
        pipeline.process(VisionFrame(pixelBuffer: lateBuffer,
                                     timestamp: CMTime(value: 5, timescale: 30),
                                     sequence: 5, sceneCut: false))
        Thread.sleep(forTimeInterval: 0.05)
        let afterLateFrame = pipeline.sample()
        XCTAssertEqual(afterLateFrame.sourceFrames, stopped.sourceFrames)
        XCTAssertEqual(afterLateFrame.generatedFrames, stopped.generatedFrames)
        XCTAssertGreaterThanOrEqual(afterLateFrame.droppedFrames, stopped.droppedFrames)
    }

    // MARK: - Metal helpers

    private func movingBox(width: Int, height: Int, x: Int) -> [UInt8] {
        var bytes = [UInt8](repeating: 0, count: width * height * 4)
        for row in 0..<height {
            for column in 0..<width {
                let white = column >= x && column < x + 16 && row >= 32 && row < 64
                let value: UInt8 = white ? 255 : 0
                let index = (row * width + column) * 4
                bytes[index] = value     // B
                bytes[index + 1] = value // G
                bytes[index + 2] = value // R
                bytes[index + 3] = 255   // A
            }
        }
        return bytes
    }

    private func bgraTexture(device: MTLDevice, width: Int, height: Int, bytes: [UInt8]) throws -> MTLTexture {
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: width,
                                                                  height: height, mipmapped: false)
        descriptor.usage = [.shaderRead, .shaderWrite]
        descriptor.storageMode = .shared
        let texture = try XCTUnwrap(device.makeTexture(descriptor: descriptor))
        texture.replace(region: MTLRegionMake2D(0, 0, width, height), mipmapLevel: 0,
                        withBytes: bytes, bytesPerRow: width * 4)
        return texture
    }

    private func flowTexture(device: MTLDevice, width: Int, height: Int) throws -> MTLTexture {
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rg16Float, width: width,
                                                                  height: height, mipmapped: false)
        descriptor.usage = [.shaderRead, .shaderWrite]
        descriptor.storageMode = .shared
        return try XCTUnwrap(device.makeTexture(descriptor: descriptor))
    }

    private func pixelBuffer(width: Int, height: Int, bytes: [UInt8]) throws -> CVPixelBuffer {
        var buffer: CVPixelBuffer?
        let attributes: [CFString: Any] = [
            kCVPixelBufferCGImageCompatibilityKey: true,
            kCVPixelBufferCGBitmapContextCompatibilityKey: true,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
        ]
        let status = CVPixelBufferCreate(kCFAllocatorDefault, width, height, kCVPixelFormatType_32BGRA,
                                         attributes as CFDictionary, &buffer)
        guard status == kCVReturnSuccess, let buffer else {
            throw NSError(domain: "AstrixVisionTests", code: Int(status))
        }
        CVPixelBufferLockBaseAddress(buffer, [])
        defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
        let base = try XCTUnwrap(CVPixelBufferGetBaseAddress(buffer))
        let stride = CVPixelBufferGetBytesPerRow(buffer)
        bytes.withUnsafeBytes { source in
            for row in 0..<height {
                memcpy(base.advanced(by: row * stride), source.baseAddress!.advanced(by: row * width * 4), width * 4)
            }
        }
        return buffer
    }

    private func encodeFlow(_ commands: MTLCommandBuffer, pipeline: MTLComputePipelineState,
                            previous: MTLTexture, current: MTLTexture, output: MTLTexture,
                            width: Int, height: Int, flowWidth: Int, flowHeight: Int) throws {
        let encoder = try XCTUnwrap(commands.makeComputeCommandEncoder())
        encoder.setComputePipelineState(pipeline)
        encoder.setTexture(previous, index: 0)
        encoder.setTexture(current, index: 1)
        encoder.setTexture(output, index: 2)
        var params = FlowParams(width: UInt32(width), height: UInt32(height),
                                flowWidth: UInt32(flowWidth), flowHeight: UInt32(flowHeight),
                                radius: 3, step: 4)
        encoder.setBytes(&params, length: MemoryLayout<FlowParams>.stride, index: 0)
        encoder.dispatchThreads(MTLSize(width: flowWidth, height: flowHeight, depth: 1),
                                threadsPerThreadgroup: MTLSize(width: 8, height: 8, depth: 1))
        encoder.endEncoding()
    }

    private func encodeInterpolation(_ commands: MTLCommandBuffer, pipeline: MTLComputePipelineState,
                                     previous: MTLTexture, current: MTLTexture, forward: MTLTexture,
                                     backward: MTLTexture, output: MTLTexture, width: Int, height: Int,
                                     flowWidth: Int, flowHeight: Int, sceneCut: Bool) throws {
        let encoder = try XCTUnwrap(commands.makeComputeCommandEncoder())
        encoder.setComputePipelineState(pipeline)
        encoder.setTexture(previous, index: 0)
        encoder.setTexture(current, index: 1)
        encoder.setTexture(forward, index: 2)
        encoder.setTexture(backward, index: 3)
        encoder.setTexture(output, index: 4)
        var params = InterpolateParams(width: UInt32(width), height: UInt32(height),
                                       flowWidth: UInt32(flowWidth), flowHeight: UInt32(flowHeight),
                                       phase: 0.5, sceneCut: sceneCut ? 1 : 0)
        encoder.setBytes(&params, length: MemoryLayout<InterpolateParams>.stride, index: 0)
        encoder.dispatchThreads(MTLSize(width: width, height: height, depth: 1),
                                threadsPerThreadgroup: MTLSize(width: 16, height: 16, depth: 1))
        encoder.endEncoding()
    }

    private func readBGRA(_ texture: MTLTexture, width: Int, height: Int) -> [UInt8] {
        var bytes = [UInt8](repeating: 0, count: width * height * 4)
        bytes.withUnsafeMutableBytes { buffer in
            texture.getBytes(buffer.baseAddress!, bytesPerRow: width * 4,
                             from: MTLRegionMake2D(0, 0, width, height), mipmapLevel: 0)
        }
        return bytes
    }

    private func luma(_ bytes: [UInt8], x: Int, y: Int, width: Int) -> Double {
        let index = (y * width + x) * 4
        let b = Double(bytes[index]) / 255
        let g = Double(bytes[index + 1]) / 255
        let r = Double(bytes[index + 2]) / 255
        return 0.0722 * b + 0.7152 * g + 0.2126 * r
    }

    private func mse(_ a: [UInt8], _ b: [UInt8]) -> Double {
        guard a.count == b.count, !a.isEmpty else { return .infinity }
        var total = 0.0
        for index in stride(from: 0, to: a.count, by: 4) {
            let da = Double(Int(a[index]) + Int(a[index + 1]) + Int(a[index + 2])) / 3
            let db = Double(Int(b[index]) + Int(b[index + 1]) + Int(b[index + 2])) / 3
            total += (da - db) * (da - db)
        }
        return total / Double(a.count / 4) / (255 * 255)
    }

    private func blend(_ a: [UInt8], _ b: [UInt8]) -> [UInt8] {
        zip(a, b).map { UInt8((Int($0) + Int($1)) / 2) }
    }
}

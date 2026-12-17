import AVFoundation
import Foundation

/// A game's theme song (sce_sys/snd0.at9), the music the PS5 plays while the game is selected:
/// ATRAC9 in a RIFF file, decoded by the Rust backend to interleaved float samples.
public struct ThemeSong: Sendable {
    public let sampleRate: Int
    public let channels: Int
    public let samples: [Float]
    /// The part that repeats, in frames; nil repeats the whole song.
    public let loop: Range<Int>?

    public var frames: Int { samples.count / max(channels, 1) }

    /// Decode `url` through the Rust backend. The RIFF header, ATRAC9 superframes, encoder delay
    /// and declared length are all handled there; this type holds the decoded audio and builds
    /// the playback buffers.
    public static func decode(_ url: URL) throws -> ThemeSong {
        let read = try RustBackend.decodeThemeSong(url)
        return ThemeSong(sampleRate: read.sampleRate, channels: read.channels, samples: read.samples, loop: read.loop)
    }

    public typealias Buffers = (intro: AVAudioPCMBuffer, loop: AVAudioPCMBuffer?)

    /// For playing: the song up to the end of its loop, and the loop to repeat after it (nil: the whole song repeats).
    public func buffers() -> Buffers? {
        let song = self
        guard let format = AVAudioFormat(standardFormatWithSampleRate: Double(song.sampleRate), channels: AVAudioChannelCount(song.channels)) else { return nil }
        func buffer(_ frames: Range<Int>) -> AVAudioPCMBuffer? {
            guard !frames.isEmpty, let made = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames.count)),
                  let channels = made.floatChannelData else { return nil }
            made.frameLength = AVAudioFrameCount(frames.count)
            song.samples.withUnsafeBufferPointer { samples in
                for channel in 0..<song.channels {
                    let out = channels[channel]
                    for (index, frame) in frames.enumerated() { out[index] = samples[frame * song.channels + channel] }
                }
            }
            return made
        }
        guard let loop = song.loop, loop.lowerBound > 0 else { return buffer(0..<song.frames).map { ($0, nil) } }
        guard let intro = buffer(0..<loop.upperBound), let repeating = buffer(loop) else { return nil }
        return (intro, repeating)
    }
}

import AVFoundation
import BrazierKit

@MainActor
final class VoiceEngine {
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private let playback = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1)!
    private var tap = false
    private var playbackFrames = 0

    static func authorize() async throws {
        let allowed: Bool
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: allowed = true
        case .notDetermined: allowed = await AVCaptureDevice.requestAccess(for: .audio)
        default: allowed = false
        }
        guard allowed else {
            throw BrazierError.response("Microphone access is off. Allow Brazier Native in System Settings → Privacy & Security → Microphone.")
        }
    }

    func start(_ receive: @escaping @MainActor ([Float]) -> Void) throws {
        let input = engine.inputNode
        let source = input.outputFormat(forBus: 0)
        guard source.sampleRate > 0, source.channelCount > 0,
              let target = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1),
              let converter = AVAudioConverter(from: source, to: target)
        else { throw BrazierError.response("No microphone input is available.") }
        engine.attach(player)
        engine.connect(player, to: engine.mainMixerNode, format: playback)
        input.installTap(onBus: 0, bufferSize: 960, format: source) { buffer, _ in
            let count = AVAudioFrameCount(ceil(Double(buffer.frameLength) * 24_000 / source.sampleRate)) + 32
            guard let capture = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: count) else { return }
            var supplied = false
            let status = converter.convert(to: capture, error: nil) { _, inputStatus in
                inputStatus.pointee = supplied ? .noDataNow : .haveData
                if supplied { return nil }
                supplied = true
                return buffer
            }
            guard status != .error, let samples = capture.floatChannelData?.pointee, capture.frameLength > 0 else { return }
            let frames = Array(UnsafeBufferPointer(start: samples, count: Int(capture.frameLength)))
            Task { @MainActor in receive(frames) }
        }
        tap = true
        try engine.start()
        player.play()
    }

    func play(_ buffer: AVAudioPCMBuffer) {
        guard playbackFrames < 48_000 else { return }
        let count = Int(buffer.frameLength)
        playbackFrames += count
        player.scheduleBuffer(buffer) { [weak self] in
            Task { @MainActor in self?.playbackFrames = max(0, (self?.playbackFrames ?? 0) - count) }
        }
    }

    var isPlaying: Bool { playbackFrames > 0 }

    func interrupt() {
        player.stop()
        playbackFrames = 0
        if engine.isRunning { player.play() }
    }

    func stop() {
        if tap { engine.inputNode.removeTap(onBus: 0); tap = false }
        player.stop()
        engine.stop()
        playbackFrames = 0
    }
}

final class VoiceOpus {
    private let pcm = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1)!
    private let opus: AVAudioFormat
    private let encoder: AVAudioConverter
    private let decoder: AVAudioConverter

    init() throws {
        var format = AudioStreamBasicDescription(mSampleRate: 48_000, mFormatID: kAudioFormatOpus,
                                                mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: 960,
                                                mBytesPerFrame: 0, mChannelsPerFrame: 1, mBitsPerChannel: 0,
                                                mReserved: 0)
        guard let compressed = AVAudioFormat(streamDescription: &format),
              let encoder = AVAudioConverter(from: pcm, to: compressed),
              let decoder = AVAudioConverter(from: compressed, to: pcm)
        else { throw BrazierError.response("This Mac does not provide the Opus encoder and decoder required for the legacy voice transport.") }
        opus = compressed
        self.encoder = encoder
        self.decoder = decoder
        encoder.bitRate = 32_000
        encoder.primeMethod = .none
    }

    func encode(_ frame: [Float]) throws -> [Data] {
        let samples = VoiceFrames.resample(frame, from: 24_000, to: 48_000)
        guard let input = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: AVAudioFrameCount(samples.count)),
              let channel = input.floatChannelData?.pointee else { return [] }
        input.frameLength = input.frameCapacity
        samples.withUnsafeBufferPointer { if let source = $0.baseAddress { channel.update(from: source, count: $0.count) } }
        let output = AVAudioCompressedBuffer(format: opus, packetCapacity: 2,
                                             maximumPacketSize: max(1_275, encoder.maximumOutputPacketSize))
        try convert(encoder, from: input, to: output)
        guard let descriptions = output.packetDescriptions else { return [] }
        return (0..<Int(output.packetCount)).map { index in
            let packet = descriptions[index]
            return Data(bytes: output.data.advanced(by: Int(packet.mStartOffset)), count: Int(packet.mDataByteSize))
        }
    }

    func decode(_ packet: Data) throws -> AVAudioPCMBuffer? {
        let input = AVAudioCompressedBuffer(format: opus, packetCapacity: 1,
                                            maximumPacketSize: packet.count)
        guard let descriptions = input.packetDescriptions,
              let output = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: 5760) else { return nil }
        packet.copyBytes(to: input.data.assumingMemoryBound(to: UInt8.self), count: packet.count)
        input.byteLength = UInt32(packet.count)
        input.packetCount = 1
        descriptions[0] = AudioStreamPacketDescription(mStartOffset: 0, mVariableFramesInPacket: 0,
                                                      mDataByteSize: UInt32(packet.count))
        try convert(decoder, from: input, to: output)
        return output.frameLength > 0 ? output : nil
    }

    private func convert(_ converter: AVAudioConverter, from input: AVAudioBuffer, to output: AVAudioBuffer) throws {
        var provided = false
        var error: NSError?
        let status = converter.convert(to: output, error: &error) { _, state in
            state.pointee = provided ? .noDataNow : .haveData
            if provided { return nil }
            provided = true
            return input
        }
        if status == .error { throw error ?? BrazierError.response("Opus audio conversion failed.") }
    }
}

import Foundation

public struct VoiceFrames: Sendable {
    private var pending: [Float] = []
    public init() {}

    public mutating func consume(_ samples: [Float]) -> [[Float]] {
        pending += samples
        let count = pending.count / 480
        guard count > 0 else { return [] }
        let frames = (0..<count).map { Array(pending[($0 * 480)..<(($0 + 1) * 480)]) }
        pending.removeFirst(count * 480)
        return frames
    }

    public static func resample(_ samples: [Float], from: Int, to: Int) -> [Float] {
        guard !samples.isEmpty, from > 0, to > 0, from != to else { return samples }
        return (0..<(samples.count * to / from)).map { index in
            let position = Double(index * from) / Double(to)
            let left = Int(position)
            let fraction = Float(position - Double(left))
            return samples[left] + (samples[min(left + 1, samples.count - 1)] - samples[left]) * fraction
        }
    }

    public static func rms(_ frame: [Float]) -> Float {
        sqrt(frame.reduce(0) { $0 + $1 * $1 } / Float(max(1, frame.count)))
    }

    public static func pcm(_ samples: [Float]) -> Data {
        var bytes = Data()
        for sample in samples {
            bytes.appendLE(Int16((sample.isFinite ? min(1, max(-1, sample)) : 0) * 32767))
        }
        return bytes
    }

    public static func wav(_ pcm: Data) -> Data {
        var bytes = Data("RIFF".utf8)
        bytes.appendLE(UInt32(pcm.count + 36))
        bytes.append(Data("WAVEfmt ".utf8))
        bytes.appendLE(UInt32(16))
        bytes.appendLE(UInt16(1))
        bytes.appendLE(UInt16(1))
        bytes.appendLE(UInt32(16_000))
        bytes.appendLE(UInt32(32_000))
        bytes.appendLE(UInt16(2))
        bytes.appendLE(UInt16(16))
        bytes.append(Data("data".utf8))
        bytes.appendLE(UInt32(pcm.count))
        bytes.append(pcm)
        return bytes
    }
}

public struct VoiceActivityDetector: Sendable {
    public enum Event: Equatable, Sendable {
        case start([[Float]]), frame([Float]), end(valid: Bool)
    }

    private var preroll: [[Float]] = []
    private var consecutive = 0, speech = 0, silence = 0, total = 0
    public private(set) var noiseFloor: Float = 0.002
    public private(set) var isSpeaking = false
    public init() {}

    public mutating func push(_ frame: [Float], playback: Bool) -> [Event] {
        let level = VoiceFrames.rms(frame)
        let voiced = level > max(playback ? 0.025 : 0.007, noiseFloor * (playback ? 5 : 3))
        if !voiced && !isSpeaking && !playback { noiseFloor += (level - noiseFloor) * 0.04 }
        if !isSpeaking {
            preroll.append(frame)
            if preroll.count > 10 { preroll.removeFirst() }
            consecutive = voiced ? consecutive + 1 : 0
            guard consecutive >= 3 else { return [] }
            isSpeaking = true
            speech = consecutive
            total = preroll.count
            silence = 0
            let frames = preroll
            preroll = []
            return [.start(frames)]
        }
        if voiced { speech += 1; silence = 0 } else { silence += 1 }
        total += 1
        guard silence >= 25 || total >= 1_000 else { return [.frame(frame)] }
        return [.frame(frame), finish()]
    }

    public mutating func finish() -> Event {
        let valid = isSpeaking && speech >= 5
        isSpeaking = false
        preroll = []
        consecutive = 0
        return .end(valid: valid)
    }
}

public struct VoiceOgg: Sendable {
    private let serial: UInt32
    private var sequence: UInt32 = 0
    private var granule: UInt64 = 0
    private var input: [UInt8] = []
    private var partial = Data()
    public private(set) var hasHead = false
    private static let magic = Array("OggS".utf8)

    public init(serial: UInt32 = UInt32.random(in: 1...UInt32.max)) { self.serial = serial }

    public mutating func headers() -> Data {
        var head = Data("OpusHead".utf8)
        head.append(contentsOf: [1, 1])
        head.appendLE(UInt16(0))
        head.appendLE(UInt32(48_000))
        head.appendLE(UInt16(0))
        head.append(0)
        var tags = Data("OpusTags".utf8)
        tags.appendLE(UInt32(7))
        tags.append(Data("brazier".utf8))
        tags.appendLE(UInt32(0))
        return page(head, flags: 2) + page(tags)
    }

    public mutating func encode(_ packet: Data) -> Data {
        granule += 960
        return page(packet)
    }

    private mutating func page(_ packet: Data, flags: UInt8 = 0) -> Data {
        var data = Data(Self.magic + [0, flags])
        data.appendLE(granule)
        data.appendLE(serial)
        data.appendLE(sequence)
        data.appendLE(UInt32(0))
        let lacing = Array(repeating: UInt8(255), count: packet.count / 255) + [UInt8(packet.count % 255)]
        data.append(UInt8(lacing.count))
        data.append(contentsOf: lacing)
        data.append(packet)
        var crc: UInt32 = 0
        for byte in data {
            crc = (crc << 8) ^ Self.crcTable[Int((crc >> 24) ^ UInt32(byte))]
        }
        var check = Data()
        check.appendLE(crc)
        data.replaceSubrange(22..<26, with: check)
        sequence &+= 1
        return data
    }

    private static let crcTable: [UInt32] = (0..<256).map { byte in
        var crc = UInt32(byte) << 24
        for _ in 0..<8 { crc = (crc << 1) ^ ((crc & 0x80000000) == 0 ? 0 : 0x04c11db7) }
        return crc
    }

    public mutating func decode(_ chunk: Data) throws -> [Data] {
        input.append(contentsOf: chunk)
        var packets: [Data] = []
        var offset = 0
        while input.count - offset >= 27 {
            guard input[offset..<(offset + 4)].elementsEqual(Self.magic), input[offset + 4] == 0
            else { throw BrazierError.response("Invalid Ogg page from the voice host.") }
            let count = Int(input[offset + 26])
            let table = offset + 27
            guard input.count >= table + count else { break }
            let lacing = input[table..<(table + count)]
            var body = table + count
            let end = body + lacing.reduce(0) { $0 + Int($1) }
            guard input.count >= end else { break }
            if input[offset + 5] & 1 == 0 { partial = Data() }
            for size in lacing {
                partial.append(contentsOf: input[body..<(body + Int(size))])
                body += Int(size)
                guard partial.count <= 64 * 1024 else { throw BrazierError.response("Oversized voice packet.") }
                if size < 255 {
                    if partial.starts(with: "OpusHead".utf8) {
                        guard partial.count >= 19, partial[9] == 1
                        else { throw BrazierError.response("The voice host did not send mono Opus.") }
                        hasHead = true
                    } else if hasHead && !partial.starts(with: "OpusTags".utf8) && !partial.isEmpty {
                        packets.append(partial)
                    }
                    partial = Data()
                }
            }
            offset = end
        }
        if offset > 0 { input.removeFirst(offset) }
        return packets
    }
}

private extension Data {
    mutating func appendLE<T: FixedWidthInteger>(_ value: T) {
        var value = value.littleEndian
        Swift.withUnsafeBytes(of: &value) { append(contentsOf: $0) }
    }
}

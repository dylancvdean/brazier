import Foundation

public struct ServerEvents: Sendable {
    private var pending: [String] = []
    private var bytes: [UInt8] = []
    private var afterCR = false
    private var firstLine = true

    public init() {}

    public mutating func consume(_ byte: UInt8) -> String? {
        if afterCR {
            afterCR = false
            if byte == 10 { return nil }
        }
        guard byte == 10 || byte == 13 else {
            bytes.append(byte)
            return nil
        }
        afterCR = byte == 13
        let line = String(decoding: bytes, as: UTF8.self)
        bytes.removeAll(keepingCapacity: true)
        return consume(line)
    }

    public mutating func consume(_ line: String) -> String? {
        var line = line
        if firstLine {
            firstLine = false
            if line.first == "\u{FEFF}" { line.removeFirst() }
        }
        if line.isEmpty {
            guard !pending.isEmpty else { return nil }
            defer { pending.removeAll(keepingCapacity: true) }
            return pending.joined(separator: "\n")
        }
        let delimiter = line.firstIndex(of: ":")
        guard line.prefix(upTo: delimiter ?? line.endIndex) == "data" else { return nil }
        let value = delimiter.map { line[line.index(after: $0)...] } ?? ""
        pending.append(String(value.first == " " ? value.dropFirst() : value))
        return nil
    }
}

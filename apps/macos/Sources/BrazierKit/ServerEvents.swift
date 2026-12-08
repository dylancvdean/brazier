import Foundation

public struct ServerEvents: Sendable {
    private var pending: [String] = []

    public init() {}

    public mutating func consume(_ line: String) -> String? {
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

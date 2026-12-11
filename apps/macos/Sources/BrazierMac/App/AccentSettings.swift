import AppKit
import SwiftUI

struct AccentColorOption: Identifiable {
    let id: String
    let name: String
    let color: UInt32
    let darkColor: UInt32
    let onColor: UInt32

    var cssColor: String { String(format: "#%06X", color) }
    var cssDarkColor: String { String(format: "#%06X", darkColor) }

    static let ember = Self(id: "ember", name: "Ember", color: 0xFF8A3D, darkColor: 0x2A1608, onColor: 0x1A0E04)
    static let monochrome = Self(id: "monochrome", name: "Black / White", color: 0xFFFFFF, darkColor: 0x222222, onColor: 0x000000)
    static let all = [
        ember,
        Self(id: "blue", name: "Blue", color: 0x6AA9FF, darkColor: 0x10253D, onColor: 0x081522),
        Self(id: "green", name: "Green", color: 0x63D68B, darkColor: 0x102A1B, onColor: 0x07190F),
        Self(id: "violet", name: "Violet", color: 0xB59AFF, darkColor: 0x211738, onColor: 0x120C20),
        Self(id: "rose", name: "Rose", color: 0xFF7FAE, darkColor: 0x331322, onColor: 0x200A12),
        Self(id: "gold", name: "Gold", color: 0xE8BC58, darkColor: 0x2B220D, onColor: 0x1B1506),
        monochrome
    ]

    static func option(for id: String) -> Self {
        all.first { $0.id == id } ?? ember
    }

    func resolved(for scheme: ColorScheme) -> Self {
        guard id == Self.monochrome.id, scheme == .light else { return self }
        return Self(id: id, name: name, color: 0x000000, darkColor: 0xE6E6E6, onColor: 0xFFFFFF)
    }

    /// Use the window's appearance, rather than the system preference: a dark
    /// workspace still needs a white accent when macOS itself uses light mode.
    func dynamicColor(_ component: KeyPath<Self, UInt32>) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            let scheme: ColorScheme = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? .dark : .light
            let hex = resolved(for: scheme)[keyPath: component]
            return NSColor(srgbRed: Double((hex >> 16) & 0xFF) / 255,
                           green: Double((hex >> 8) & 0xFF) / 255,
                           blue: Double(hex & 0xFF) / 255, alpha: 1)
        })
    }
}

@Observable
final class AccentSettings {
    static let shared = AccentSettings()
    private static let storageKey = "accentPreset"

    @ObservationIgnored private let defaults: UserDefaults

    var selection: String {
        didSet { defaults.set(selection, forKey: Self.storageKey) }
    }
    var option: AccentColorOption { .option(for: selection) }

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        let saved = defaults.string(forKey: Self.storageKey) ?? AccentColorOption.ember.id
        selection = AccentColorOption.option(for: saved).id
    }
}

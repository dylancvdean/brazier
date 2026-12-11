import AppKit
import SwiftUI

/// The Electron app's palette: true black, surfaces lifting from it in small
/// steps, and a configurable accent with Ember as its default.
enum Theme {
    static let bg = Color.black
    static let sidebar = Color(hex: 0x060606)
    static let panel = Color(hex: 0x0B0B0C)
    static let raised = Color(hex: 0x131315)
    static let hover = Color(hex: 0x19191C)
    static let line = Color(hex: 0x1E1E20)
    static let lineStrong = Color(hex: 0x2A2A2E)
    static let text = Color(hex: 0xEDEDEF)
    static let soft = Color(hex: 0xC8C8CD)
    static let muted = Color(hex: 0x7C7C82)
    static var accent: Color { Color(hex: AccentSettings.shared.option.color) }
    static var accentDark: Color { Color(hex: AccentSettings.shared.option.darkColor) }
    static var onAccent: Color { Color(hex: AccentSettings.shared.option.onColor) }

    /// One ember glow at the top edge, as if the light source sits just off-screen.
    static var glow: some View {
        ZStack {
            bg
            RadialGradient(colors: [accent.opacity(0.07), .clear],
                           center: UnitPoint(x: 0.72, y: -0.22), startRadius: 0, endRadius: 520)
        }
        .ignoresSafeArea()
    }
}

extension Color {
    init(hex: UInt32) {
        self.init(.sRGB, red: Double((hex >> 16) & 0xFF) / 255, green: Double((hex >> 8) & 0xFF) / 255,
                  blue: Double(hex & 0xFF) / 255, opacity: 1)
    }
}

extension View {
    /// A bordered panel, the Electron app's basic card.
    func emberCard(_ radius: CGFloat = 10, fill: Color = Theme.panel, stroke: Color = Theme.line) -> some View {
        background(fill, in: RoundedRectangle(cornerRadius: radius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).strokeBorder(stroke))
    }

    /// Grouped forms keep their density but sit on the ember background instead of system grey.
    func emberForm() -> some View {
        formStyle(.grouped).scrollContentBackground(.hidden)
    }

    /// Sheets do not reliably inherit the workspace's background or color scheme.
    func emberModal() -> some View {
        background(Theme.glow)
            .preferredColorScheme(.dark)
            .tint(Theme.accent)
            .groupBoxStyle(EmberGroupBoxStyle())
    }

    /// Popovers keep a flat panel rather than the window's radial glow.
    func emberPopover() -> some View {
        background(Theme.panel)
            .preferredColorScheme(.dark)
            .tint(Theme.accent)
    }
}

/// Square, bordered icon button like the Electron toolbar's.
struct EmberIconButtonStyle: ButtonStyle {
    var active = false
    var size: CGFloat = 28

    func makeBody(configuration: Configuration) -> some View {
        Styled(configuration: configuration, active: active, size: size)
    }

    private struct Styled: View {
        let configuration: Configuration
        let active: Bool
        let size: CGFloat
        @Environment(\.isEnabled) private var enabled
        @State private var hovering = false

        var body: some View {
            configuration.label
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(active ? Theme.accent : hovering ? Theme.text : Theme.soft)
                .frame(minWidth: size, minHeight: size)
                .background(active ? Theme.accentDark : configuration.isPressed ? Theme.hover : hovering ? Theme.raised : Theme.panel,
                            in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(active ? Theme.accent.opacity(0.35) : Theme.line))
                .opacity(enabled ? 1 : 0.4)
                .contentShape(Rectangle())
                .onHover { hovering = $0 }
        }
    }
}

/// The Electron sidebar's "New chat" row: bordered, ember icon.
struct EmberSidebarButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        Styled(configuration: configuration)
    }

    private struct Styled: View {
        let configuration: Configuration
        @State private var hovering = false

        var body: some View {
            configuration.label
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(Theme.text)
                .labelStyle(EmberLeadingIconLabel())
                .padding(.horizontal, 10).frame(minHeight: 30)
                .emberCard(8, fill: configuration.isPressed ? Theme.hover : hovering ? Theme.raised : Theme.panel)
                .contentShape(Rectangle())
                .onHover { hovering = $0 }
        }
    }
}

private struct EmberLeadingIconLabel: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 8) {
            configuration.icon.foregroundStyle(Theme.accent)
            configuration.title
        }
    }
}

/// Filled ember button for the one primary action on screen.
struct EmberPrimaryButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        Styled(configuration: configuration)
    }

    private struct Styled: View {
        let configuration: Configuration
        @Environment(\.isEnabled) private var enabled

        var body: some View {
            configuration.label
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(enabled ? Theme.onAccent : Theme.muted)
                .padding(.horizontal, 10).frame(minHeight: 28)
                .background(enabled ? Theme.accent.opacity(configuration.isPressed ? 0.8 : 1) : Theme.raised,
                            in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .contentShape(Rectangle())
        }
    }
}

/// The Electron app's pill of workspace modes.
struct ModeSwitcher: View {
    let surfaces: [Surface]
    @Binding var selection: Surface
    @Namespace private var pill

    var body: some View {
        HStack(spacing: 2) {
            ForEach(surfaces) { surface in
                Button { selection = surface } label: {
                    Text(surface.rawValue)
                        .font(.system(size: 12.5, weight: selection == surface ? .semibold : .regular))
                        .foregroundStyle(selection == surface ? Theme.accent : Theme.soft)
                        .padding(.horizontal, 10).padding(.vertical, 4)
                        .background {
                            if selection == surface {
                                RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Theme.raised)
                                    .matchedGeometryEffect(id: "pill", in: pill)
                            }
                        }
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(surface.rawValue)
            }
        }
        .padding(2)
        .emberCard(8, fill: Theme.bg)
        .animation(.snappy(duration: 0.18), value: selection)
    }
}

/// Small rounded tag (engine, capability, status) as in the Electron lists.
struct EmberTag: View {
    let text: String
    var tint: Color = Theme.muted

    var body: some View {
        Text(text)
            .font(.system(size: 10.5, weight: .medium))
            .foregroundStyle(tint)
            .padding(.horizontal, 6).padding(.vertical, 2)
            .background(tint.opacity(0.12), in: RoundedRectangle(cornerRadius: 4, style: .continuous))
    }
}

/// The Electron transcript's avatar tile: a bordered "You" or an ember robot.
struct ChatAvatar: View {
    let user: Bool
    var active = false
    var symbol = "flame"

    var body: some View {
        Group {
            if user {
                Text("You").font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.text)
            } else {
                Image(systemName: symbol).font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.accent)
                    .symbolEffect(.pulse, isActive: active)
            }
        }
        .frame(width: 28, height: 28)
        .emberCard(8, fill: user ? Theme.panel : Theme.accentDark,
                   stroke: user ? Theme.lineStrong : Theme.accent.opacity(0.3))
    }
}

/// Groups render as bordered ember panels instead of system grey boxes.
struct EmberGroupBoxStyle: GroupBoxStyle {
    func makeBody(configuration: Configuration) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            configuration.label
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Theme.muted)
                .textCase(.uppercase)
            configuration.content
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .emberCard(10)
    }
}

extension View {
    /// The floating, rounded input box used by every workspace's composer.
    func emberComposer(focused: Bool = false) -> some View {
        padding(.horizontal, 14).padding(.vertical, 11)
            .emberCard(14, fill: Theme.panel, stroke: focused ? Theme.accent.opacity(0.45) : Theme.lineStrong)
            .shadow(color: .black.opacity(0.5), radius: 18, y: 6)
    }

    /// Sidebar list chrome: no system material, ember background.
    func emberSidebarList() -> some View {
        scrollContentBackground(.hidden).background(Theme.sidebar)
    }
}

/// Status card with a tinted edge (approvals, warnings, errors).
struct EmberNotice<Content: View>: View {
    var tint: Color = .orange
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 7, content: content)
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(tint.opacity(0.08), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(tint.opacity(0.3)))
    }
}

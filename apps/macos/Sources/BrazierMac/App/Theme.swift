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
    static var accent: Color { AccentSettings.shared.option.dynamicColor(\.color) }
    static var accentDark: Color { AccentSettings.shared.option.dynamicColor(\.darkColor) }
    static var onAccent: Color { AccentSettings.shared.option.dynamicColor(\.onColor) }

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
    func emberAccent() -> some View { modifier(EmberAccentModifier()) }

    func pointingHandCursor() -> some View { modifier(PointingHandCursor()) }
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
            .emberAccent()
            .groupBoxStyle(EmberGroupBoxStyle())
    }

    /// Let Liquid Glass sample the window backdrop instead of painting an
    /// opaque toolbar behind it. Older systems keep the exact ember color.
    @ViewBuilder func emberToolbarBackground() -> some View {
        if #available(macOS 26.0, *) {
            toolbarBackground(.hidden, for: .windowToolbar)
        } else {
            toolbarBackground(Theme.bg, for: .windowToolbar)
        }
    }

    /// Popovers keep a flat panel rather than the window's radial glow.
    func emberPopover() -> some View {
        background(Theme.panel)
            .preferredColorScheme(.dark)
            .emberAccent()
    }

    /// A single outline for a control group, shared by the mode selector and
    /// toolbar actions. The toolbar's own shared background is hidden below.
    @ViewBuilder func emberControlGroup() -> some View {
        if #available(macOS 26.0, *) {
            glassEffect(.regular.interactive(), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        } else {
            emberCard(8, fill: Theme.bg)
        }
    }
}

/// Observe in a View body so native control tint updates along with the custom
/// colors. Computing tint only in App's Scene body left existing sidebars stale.
private struct EmberAccentModifier: ViewModifier {
    @State private var accents = AccentSettings.shared

    func body(content: Content) -> some View {
        let accent = accents.option.dynamicColor(\.color)
        content.tint(accent).accentColor(accent)
    }
}

/// SwiftUI can replace AppKit cursor rectangles while moving within a control.
/// Continuous hover reapplies the hand without unbalanced cursor stack pushes.
private struct PointingHandCursor: ViewModifier {
    @Environment(\.isEnabled) private var enabled
    @State private var hovering = false

    func body(content: Content) -> some View {
        content.onContinuousHover { phase in
            switch phase {
            case .active:
                hovering = true
                if enabled { NSCursor.pointingHand.set() }
            case .ended:
                if hovering && enabled { NSCursor.arrow.set() }
                hovering = false
            }
        }
        .onChange(of: enabled) { _, value in
            if hovering { (value ? NSCursor.pointingHand : NSCursor.arrow).set() }
        }
        .onDisappear {
            if hovering && enabled { NSCursor.arrow.set() }
            hovering = false
        }
    }
}

extension ToolbarContent {
    @ToolbarContentBuilder func emberToolbarItemBackground() -> some ToolbarContent {
        if #available(macOS 26.0, *) {
            sharedBackgroundVisibility(.hidden)
        } else {
            self
        }
    }
}

/// Toolbar actions sit inside one glass group, so individual icons need no
/// second card or stroke. Their hit targets match the segmented control height.
struct EmberToolbarIconButtonStyle: ButtonStyle {
    var active = false

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 13, weight: .medium))
            .foregroundStyle(active ? Theme.accent : Theme.soft)
            .frame(width: 28, height: 28)
            .background(active ? Theme.accentDark.opacity(0.65) : configuration.isPressed ? Theme.hover : .clear,
                        in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .contentShape(Rectangle())
            .pointingHandCursor()
    }
}

/// The backdrop owns outside clicks; content stays interactive above it.
struct DismissibleCommandOverlay<Content: View>: View {
    @Binding var isPresented: Bool
    @ViewBuilder let content: () -> Content

    var body: some View {
        ZStack {
            Button { isPresented = false } label: {
                Color.black.opacity(0.38)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Dismiss command palette")
            content()
                .contentShape(Rectangle())
                .onTapGesture {} // Empty space inside the palette isn't its backdrop.
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .ignoresSafeArea()
        .onExitCommand { isPresented = false }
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
                .pointingHandCursor()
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
                .pointingHandCursor()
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
                .pointingHandCursor()
        }
    }
}

struct EmberSegment<Value: Hashable & Sendable>: Identifiable {
    let value: Value
    let title: String
    var systemImage: String? = nil
    var id: Value { value }
}

/// One segmented-control treatment for workspace modes, Zot panes, and
/// generation modalities. Liquid Glass needs transparent backgrounds; putting
/// the old opaque card behind it makes the effect disappear.
struct EmberSegmentedControl<Value: Hashable & Sendable>: View {
    let items: [EmberSegment<Value>]
    @Binding var selection: Value
    @Namespace private var pill

    var body: some View {
        if #available(macOS 26.0, *) {
            liquidGlass
        } else {
            fallback
        }
    }

    @available(macOS 26.0, *)
    private var liquidGlass: some View {
        GlassEffectContainer(spacing: 2) {
            HStack(spacing: 2) {
                ForEach(items) { item in
                    Button { selection = item.value } label: { label(item) }
                        .buttonStyle(.plain)
                        .pointingHandCursor()
                        .help(item.title)
                        .accessibilityAddTraits(selection == item.value ? .isSelected : [])
                        .background {
                            if selection == item.value {
                                RoundedRectangle(cornerRadius: 6, style: .continuous)
                                    .fill(.clear)
                                    .glassEffect(.clear.tint(Theme.accent.opacity(0.18)).interactive(),
                                                 in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                    .glassEffectID("selection", in: pill)
                                    .matchedGeometryEffect(id: "selection", in: pill)
                            }
                        }
                }
            }
            .padding(2)
            .emberControlGroup()
        }
        .animation(.snappy(duration: 0.18), value: selection)
    }

    private var fallback: some View {
        HStack(spacing: 2) {
            ForEach(items) { item in
                Button { selection = item.value } label: {
                    label(item)
                        .background {
                            if selection == item.value {
                                RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Theme.raised)
                                    .matchedGeometryEffect(id: "selection", in: pill)
                            }
                        }
                }
                .buttonStyle(.plain)
                .pointingHandCursor()
                .help(item.title)
                .accessibilityAddTraits(selection == item.value ? .isSelected : [])
            }
        }
        .padding(2)
        .emberControlGroup()
        .animation(.snappy(duration: 0.18), value: selection)
    }

    private func label(_ item: EmberSegment<Value>) -> some View {
        HStack(spacing: 5) {
            if let systemImage = item.systemImage {
                Image(systemName: systemImage)
            }
            Text(item.title)
        }
        .font(.system(size: 12.5, weight: selection == item.value ? .semibold : .regular))
        .foregroundStyle(selection == item.value ? Theme.accent : Theme.soft)
        .padding(.horizontal, 10)
        .frame(height: 28)
        .contentShape(Rectangle())
    }
}

struct ModeSwitcher: View {
    let surfaces: [Surface]
    @Binding var selection: Surface

    var body: some View {
        EmberSegmentedControl(items: surfaces.map { EmberSegment(value: $0, title: $0.rawValue) },
                              selection: $selection)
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

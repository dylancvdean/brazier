import XCTest
@testable import BrazierMac

final class AccentSettingsTests: XCTestCase {
    func testMissingPreferenceDefaultsToEmber() throws {
        let (defaults, suite) = try isolatedDefaults()
        defer { defaults.removePersistentDomain(forName: suite) }

        let settings = AccentSettings(defaults: defaults)
        XCTAssertEqual(settings.selection, "ember")
        XCTAssertEqual(settings.option.color, 0xFF8A3D)
        XCTAssertEqual(settings.option.darkColor, 0x2A1608)
        XCTAssertEqual(settings.option.onColor, 0x1A0E04)
    }

    func testInvalidPersistedPreferenceFallsBackToEmber() throws {
        let (defaults, suite) = try isolatedDefaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set("not-a-preset", forKey: "accentPreset")

        let settings = AccentSettings(defaults: defaults)
        XCTAssertEqual(settings.selection, "ember")
    }

    func testSelectionPersistsAcrossInstances() throws {
        let (defaults, suite) = try isolatedDefaults()
        defer { defaults.removePersistentDomain(forName: suite) }

        let settings = AccentSettings(defaults: defaults)
        settings.selection = "violet"
        XCTAssertEqual(defaults.string(forKey: "accentPreset"), "violet")
        XCTAssertEqual(AccentSettings(defaults: defaults).option.name, "Violet")
    }

    func testPresetsHaveUniqueIDsAndCompleteColors() {
        XCTAssertEqual(Set(AccentColorOption.all.map(\.id)).count, AccentColorOption.all.count)
        for option in AccentColorOption.all {
            XCTAssertEqual(option.cssColor, String(format: "#%06X", option.color))
            XCTAssertEqual(option.cssDarkColor, String(format: "#%06X", option.darkColor))
            XCTAssertNotEqual(option.color, option.darkColor)
            XCTAssertNotEqual(option.color, option.onColor)
        }
    }

    func testChangingSelectionInvalidatesObservedPalette() throws {
        let (defaults, suite) = try isolatedDefaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        let settings = AccentSettings(defaults: defaults)
        let invalidated = ObservationFlag()

        withObservationTracking {
            _ = settings.option
        } onChange: {
            invalidated.value = true
        }
        settings.selection = "blue"

        XCTAssertTrue(invalidated.value)
    }

    func testMonochromeTracksCanvasAppearanceWithContrastingButtonText() {
        let option = AccentColorOption.monochrome
        XCTAssertEqual(option.resolved(for: .dark).color, 0xFFFFFF)
        XCTAssertEqual(option.resolved(for: .dark).onColor, 0x000000)
        XCTAssertEqual(option.resolved(for: .light).color, 0x000000)
        XCTAssertEqual(option.resolved(for: .light).onColor, 0xFFFFFF)
        XCTAssertEqual(AccentColorOption.ember.resolved(for: .light).color, AccentColorOption.ember.color)
    }

    func testMonochromeSelectionPersists() throws {
        let (defaults, suite) = try isolatedDefaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        let settings = AccentSettings(defaults: defaults)
        settings.selection = "monochrome"
        XCTAssertEqual(AccentSettings(defaults: defaults).option.id, "monochrome")
    }

    private func isolatedDefaults() throws -> (UserDefaults, String) {
        let suite = "AccentSettingsTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defaults.removePersistentDomain(forName: suite)
        return (defaults, suite)
    }
}

private final class ObservationFlag: @unchecked Sendable {
    var value = false
}

import XCTest
@testable import BrazierMac

final class BuildFeaturesTests: XCTestCase {
    func testVoiceEntryPointsFollowBuildFlag() {
        XCTAssertEqual(Surface.shortcutOrder.contains(.voice), BuildFeatures.voice)
        XCTAssertEqual(ManageSection.groups.flatMap(\.1).contains(.voice), BuildFeatures.voice)
        XCTAssertEqual(WorkspaceModesSection.modes.contains { $0.0 == "voice" }, BuildFeatures.voice)
        XCTAssertEqual(RecommendationList.allCategories.contains("voice"), BuildFeatures.voice)
    }
}

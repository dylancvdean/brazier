import Foundation
import Sparkle

final class BrazierUpdaterUserDriverDelegate: NSObject, SPUStandardUserDriverDelegate {
    private let versionDisplay = BrazierVersionDisplay()

    func standardUserDriverRequestsVersionDisplayer() -> (any SUVersionDisplay)? {
        versionDisplay
    }
}

/// Ensures Sparkle alerts show the full prerelease version from `BrazierVersion`
/// (e.g. `0.5.1-beta.4`) instead of the stripped numeric `CFBundleShortVersionString`.
private final class BrazierVersionDisplay: NSObject, SUVersionDisplay {
    private var installedDisplayVersion: String? {
        Bundle.main.object(forInfoDictionaryKey: "BrazierVersion") as? String
    }

    func formatUpdateVersion(
        fromUpdate update: SUAppcastItem,
        andBundleDisplayVersion inOutBundleDisplayVersion: AutoreleasingUnsafeMutablePointer<NSString>,
        withBundleVersion bundleVersion: String
    ) -> String {
        if let full = installedDisplayVersion, !full.isEmpty {
            inOutBundleDisplayVersion.pointee = full as NSString
        }
        return update.displayVersionString
    }

    func formatBundleDisplayVersion(
        _ bundleDisplayVersion: String,
        withBundleVersion bundleVersion: String,
        matchingUpdate: SUAppcastItem?
    ) -> String {
        if let full = installedDisplayVersion, !full.isEmpty {
            return full
        }
        return bundleDisplayVersion
    }
}

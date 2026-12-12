import Foundation
import Sparkle

// Sparkle retains neither delegate. Keep them and the controller alive for the app's lifetime.
@MainActor
private final class DesktopUpdater: NSObject, SPUUpdaterDelegate {
    static let shared = DesktopUpdater()
    private let display = BrazierUpdaterUserDriverDelegate()
    lazy var controller = SPUStandardUpdaterController(
        startingUpdater: true, updaterDelegate: self, userDriverDelegate: display
    )

    func allowedChannels(for updater: SPUUpdater) -> Set<String> {
        let version = Bundle.main.object(forInfoDictionaryKey: "BrazierVersion") as? String
        return version?.contains("-beta.") == true ? ["beta"] : []
    }
}

@MainActor @_cdecl("brazier_start_updater")
func startUpdater() {
    _ = DesktopUpdater.shared.controller
}

@MainActor @_cdecl("brazier_check_for_updates")
func checkForUpdates() {
    let controller = DesktopUpdater.shared.controller
    if controller.updater.canCheckForUpdates { controller.checkForUpdates(nil) }
}

@MainActor @_cdecl("brazier_checks_automatically")
func checksAutomatically() -> Bool {
    DesktopUpdater.shared.controller.updater.automaticallyChecksForUpdates
}

@MainActor @_cdecl("brazier_downloads_automatically")
func downloadsAutomatically() -> Bool {
    DesktopUpdater.shared.controller.updater.automaticallyDownloadsUpdates
}

@MainActor @_cdecl("brazier_set_automatic_checks")
func setAutomaticChecks(_ enabled: Bool) {
    DesktopUpdater.shared.controller.updater.automaticallyChecksForUpdates = enabled
}

@MainActor @_cdecl("brazier_set_automatic_downloads")
func setAutomaticDownloads(_ enabled: Bool) {
    DesktopUpdater.shared.controller.updater.automaticallyDownloadsUpdates = enabled
}

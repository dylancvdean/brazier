//! Policy decisions for Computer Use actions.

use brazier_protocol::computer_types::{ComputerAction, ComputerPermissionMode, ComputerTarget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputerPolicyDecision {
    Allow,
    Ask,
    Refuse(&'static str),
}

pub struct ComputerPolicyRequest<'a> {
    pub target: ComputerTarget,
    pub mode: ComputerPermissionMode,
    pub action: &'a ComputerAction,
    pub desktop_permitted: bool,
}

pub fn decide(request: &ComputerPolicyRequest<'_>) -> ComputerPolicyDecision {
    if !request.action.allowed_on(request.target) {
        return ComputerPolicyDecision::Refuse("This action is not available on this target.");
    }

    // These are broker-local control actions; they do not capture or inject
    // anything into the desktop and therefore do not depend on OS grants.
    if matches!(
        request.action,
        ComputerAction::Memorize { .. }
            | ComputerAction::Terminate { .. }
            | ComputerAction::AskUser { .. }
    ) {
        return ComputerPolicyDecision::Allow;
    }

    if request.target == ComputerTarget::Isolated
        && request.mode == ComputerPermissionMode::BrowserOnly
    {
        return ComputerPolicyDecision::Refuse(
            "Desktop computer use is disabled in browser-only mode.",
        );
    }
    if matches!(
        request.target,
        ComputerTarget::Android | ComputerTarget::IosSimulator
    ) && request.mode == ComputerPermissionMode::BrowserOnly
    {
        return ComputerPolicyDecision::Refuse(
            "Mobile device computer use is disabled in browser-only mode.",
        );
    }
    if request.target == ComputerTarget::Desktop {
        if request.mode == ComputerPermissionMode::BrowserOnly {
            return ComputerPolicyDecision::Refuse(
                "Desktop computer use is disabled in browser-only mode.",
            );
        }
        if !request.desktop_permitted {
            return ComputerPolicyDecision::Refuse(
                "Desktop capture or input permission is missing.",
            );
        }
    }

    if request
        .action
        .requires_approval_on(request.target, request.mode)
    {
        ComputerPolicyDecision::Ask
    } else {
        ComputerPolicyDecision::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_allowed_without_ask() {
        let action = ComputerAction::Screenshot;
        let decision = decide(&ComputerPolicyRequest {
            target: ComputerTarget::Browser,
            mode: ComputerPermissionMode::Ask,
            action: &action,
            desktop_permitted: false,
        });
        assert_eq!(decision, ComputerPolicyDecision::Allow);
    }

    #[test]
    fn click_asks_in_ask_mode() {
        let action = ComputerAction::LeftClick { x: 10.0, y: 10.0 };
        let decision = decide(&ComputerPolicyRequest {
            target: ComputerTarget::Browser,
            mode: ComputerPermissionMode::Ask,
            action: &action,
            desktop_permitted: false,
        });
        assert_eq!(decision, ComputerPolicyDecision::Ask);
    }

    #[test]
    fn skip_permissions_still_asks_for_ambiguous_interactive_actions() {
        for action in [
            ComputerAction::LeftClick { x: 10.0, y: 10.0 },
            ComputerAction::Type { text: "a".into() },
            ComputerAction::Keypress {
                keys: vec!["Enter".into()],
            },
            ComputerAction::VisitUrl {
                url: "https://example.com".into(),
            },
            ComputerAction::WebSearch {
                query: "sensitive account".into(),
            },
        ] {
            let decision = decide(&ComputerPolicyRequest {
                target: ComputerTarget::Browser,
                mode: ComputerPermissionMode::SkipPermissions,
                action: &action,
                desktop_permitted: false,
            });
            assert_eq!(decision, ComputerPolicyDecision::Ask, "{}", action.kind());
        }
    }

    #[test]
    fn only_skip_permissions_lets_looking_around_run_without_asking() {
        for action in [
            ComputerAction::Scroll {
                x: 10.0,
                y: 10.0,
                delta_x: 0.0,
                delta_y: 500.0,
            },
            ComputerAction::MouseMove { x: 10.0, y: 10.0 },
            ComputerAction::HistoryBack,
        ] {
            for (mode, expected) in [
                (
                    ComputerPermissionMode::SkipPermissions,
                    ComputerPolicyDecision::Allow,
                ),
                (ComputerPermissionMode::Ask, ComputerPolicyDecision::Ask),
                (
                    ComputerPermissionMode::BrowserOnly,
                    ComputerPolicyDecision::Ask,
                ),
            ] {
                let decision = decide(&ComputerPolicyRequest {
                    target: ComputerTarget::Browser,
                    mode,
                    action: &action,
                    desktop_permitted: false,
                });
                assert_eq!(decision, expected, "{} {}", action.kind(), mode.as_str());
            }
        }
    }

    #[test]
    fn the_isolated_desktop_asks_before_it_runs_a_command() {
        let decision = |target, mode| {
            decide(&ComputerPolicyRequest {
                target,
                mode,
                action: &ComputerAction::LaunchApp {
                    command: "kcalc".into(),
                },
                // It needs no access to the person's own desktop.
                desktop_permitted: false,
            })
        };
        for mode in [
            ComputerPermissionMode::Ask,
            ComputerPermissionMode::SkipPermissions,
        ] {
            assert_eq!(
                decision(ComputerTarget::Isolated, mode),
                ComputerPolicyDecision::Ask
            );
        }
        for (target, mode) in [
            (
                ComputerTarget::Isolated,
                ComputerPermissionMode::BrowserOnly,
            ),
            (ComputerTarget::Browser, ComputerPermissionMode::AllowAll),
            (ComputerTarget::Desktop, ComputerPermissionMode::AllowAll),
        ] {
            assert!(matches!(
                decision(target, mode),
                ComputerPolicyDecision::Refuse(_)
            ));
        }
    }

    #[test]
    fn allow_all_does_not_pause_an_os_permitted_desktop_click() {
        let action = ComputerAction::LeftClick { x: 10.0, y: 10.0 };
        assert_eq!(
            decide(&ComputerPolicyRequest {
                target: ComputerTarget::Desktop,
                mode: ComputerPermissionMode::AllowAll,
                action: &action,
                desktop_permitted: true,
            }),
            ComputerPolicyDecision::Allow
        );
    }

    #[test]
    fn mobile_targets_respect_browser_only_and_allow_scroll_in_skip_permissions() {
        for target in [ComputerTarget::Android, ComputerTarget::IosSimulator] {
            let tap = ComputerAction::LeftClick { x: 200.0, y: 400.0 };
            assert!(matches!(
                decide(&ComputerPolicyRequest {
                    target,
                    mode: ComputerPermissionMode::BrowserOnly,
                    action: &tap,
                    desktop_permitted: false,
                }),
                ComputerPolicyDecision::Refuse(_)
            ));
            assert_eq!(
                decide(&ComputerPolicyRequest {
                    target,
                    mode: ComputerPermissionMode::Ask,
                    action: &tap,
                    desktop_permitted: false,
                }),
                ComputerPolicyDecision::Ask
            );
            assert_eq!(
                decide(&ComputerPolicyRequest {
                    target,
                    mode: ComputerPermissionMode::SkipPermissions,
                    action: &ComputerAction::Scroll {
                        x: 500.0,
                        y: 500.0,
                        delta_x: 0.0,
                        delta_y: 400.0,
                    },
                    desktop_permitted: false,
                }),
                ComputerPolicyDecision::Allow
            );
            assert_eq!(
                decide(&ComputerPolicyRequest {
                    target,
                    mode: ComputerPermissionMode::AllowAll,
                    action: &tap,
                    desktop_permitted: false,
                }),
                ComputerPolicyDecision::Allow
            );
        }
    }
}

//! The feature flag for Brazier knowledge packs.
//!
//! Packs are off unless `BRAZIER_KNOWLEDGE_PACKS` turns them on: `all` (or
//! `1`, `true`, `on`) offers every pack the registry lists, and a
//! comma-separated list of pack ids offers only those. Kiwix archives are not
//! packs and are never affected.

use std::collections::BTreeSet;
use std::sync::RwLock;

pub const PACKS_ENV: &str = "BRAZIER_KNOWLEDGE_PACKS";

/// Tools that only make sense with a pack installed.
pub const PACK_TOOLS: &[&str] = &["knowledge_query", "knowledge_entity"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PackFlag {
    #[default]
    Off,
    All,
    Only(BTreeSet<String>),
}

static OVERRIDE: RwLock<Option<PackFlag>> = RwLock::new(None);

impl PackFlag {
    pub fn parse(value: Option<&str>) -> Self {
        let value = value.unwrap_or("").trim();
        match value.to_ascii_lowercase().as_str() {
            "" | "0" | "false" | "off" | "none" => Self::Off,
            "1" | "true" | "on" | "all" | "*" => Self::All,
            _ => {
                let ids: BTreeSet<String> = value
                    .split(',')
                    .map(|id| id.trim().to_owned())
                    .filter(|id| !id.is_empty())
                    .collect();
                if ids.is_empty() {
                    Self::Off
                } else {
                    Self::Only(ids)
                }
            }
        }
    }

    /// The flag in effect for this process.
    pub fn current() -> Self {
        if let Some(flag) = OVERRIDE.read().ok().and_then(|flag| flag.clone()) {
            return flag;
        }
        Self::parse(std::env::var(PACKS_ENV).ok().as_deref())
    }

    /// Replace the environment's answer for this process. Tests use it.
    pub fn set_for_process(flag: Self) {
        if let Ok(mut current) = OVERRIDE.write() {
            *current = Some(flag);
        }
    }

    /// Whether any pack feature is offered at all.
    pub fn enabled(&self) -> bool {
        *self != Self::Off
    }

    /// Whether the registry pack `id` is offered.
    pub fn allows(&self, id: &str) -> bool {
        match self {
            Self::Off => false,
            Self::All => true,
            Self::Only(ids) => ids.contains(id),
        }
    }

    /// Whether a tool is offered: the pack tools need the flag, the rest do not.
    pub fn allows_tool(&self, name: &str) -> bool {
        self.enabled() || !PACK_TOOLS.contains(&name)
    }
}

pub const DISABLED_MESSAGE: &str = "Knowledge packs are not enabled on this host.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_are_off_unless_named() {
        for off in [
            None,
            Some(""),
            Some(" "),
            Some("0"),
            Some("off"),
            Some("False"),
            Some(" , "),
        ] {
            let flag = PackFlag::parse(off);
            assert_eq!(flag, PackFlag::Off, "{off:?}");
            assert!(!flag.enabled() && !flag.allows("geonames"));
            assert!(!flag.allows_tool("knowledge_query") && !flag.allows_tool("knowledge_entity"));
            assert!(flag.allows_tool("knowledge_search") && flag.allows_tool("wikipedia"));
        }
    }

    #[test]
    fn all_or_a_list_of_ids_turns_packs_on() {
        for all in ["1", "true", "ALL", "on", "*"] {
            assert_eq!(PackFlag::parse(Some(all)), PackFlag::All);
        }
        assert!(PackFlag::All.allows("anything"));
        let some = PackFlag::parse(Some("geonames, rfc ,"));
        assert!(some.enabled() && some.allows("geonames") && some.allows("rfc"));
        assert!(!some.allows("wikidata"));
        assert!(some.allows_tool("knowledge_query"));
    }
}

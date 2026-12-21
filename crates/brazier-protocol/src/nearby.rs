//! Finding Brazier hosts on the local network over multicast DNS.
//!
//! A host advertises only while its HTTPS listener is open to other devices.
//! The record carries the stable instance ID, so a paired computer can find a
//! host whose address changed, and adds the host's name only while an
//! invitation is waiting. Nothing here is trusted: a device still proves the
//! pairing code or checks the pinned certificate before it sends anything.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::IpAddr,
};

use mdns_sd::{Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};

const SERVICE: &str = "_brazier._tcp.local.";
const MAX_NAME_BYTES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advert {
    pub instance_id: String,
    pub port: u16,
    /// Shown to devices looking for a host to pair with, while one can.
    pub pairing_name: Option<String>,
}

pub struct Advertiser {
    daemon: ServiceDaemon,
    current: Option<(Advert, String)>,
}

impl Advertiser {
    pub fn new() -> Result<Self, mdns_sd::Error> {
        Ok(Self {
            daemon: ServiceDaemon::new()?,
            current: None,
        })
    }

    /// Advertise this, or nothing. Does nothing when it is already so.
    pub fn set(&mut self, advert: Option<Advert>) -> Result<(), mdns_sd::Error> {
        if self.current.as_ref().map(|(current, _)| current) == advert.as_ref() {
            return Ok(());
        }
        let Some(advert) = advert else {
            if let Some((_, name)) = self.current.take() {
                self.daemon.unregister(&name)?;
            }
            return Ok(());
        };
        let mut properties = HashMap::from([
            ("v".to_owned(), "1".to_owned()),
            ("id".to_owned(), advert.instance_id.clone()),
        ]);
        if let Some(name) = &advert.pairing_name {
            properties.insert("name".to_owned(), clipped(name));
        }
        let label: String = advert
            .instance_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(32)
            .collect();
        let info = ServiceInfo::new(
            SERVICE,
            &label,
            &format!("brazier-{label}.local."),
            "",
            advert.port,
            properties,
        )?
        .enable_addr_auto();
        let name = info.get_fullname().to_owned();
        // Registering the same name again announces the new record in its place.
        self.daemon.register(info)?;
        self.current = Some((advert, name));
        Ok(())
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

fn clipped(name: &str) -> String {
    let mut end = name.len().min(MAX_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub instance_id: String,
    /// Set while the host has an invitation waiting.
    pub pairing_name: Option<String>,
    /// HTTPS origins to try, most likely first.
    pub origins: Vec<String>,
}

/// Watches the network until dropped.
pub struct Browser {
    daemon: ServiceDaemon,
    events: Receiver<ServiceEvent>,
    hosts: BTreeMap<String, Host>,
}

impl Browser {
    pub fn new() -> Result<Self, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;
        let events = daemon.browse(SERVICE)?;
        Ok(Self {
            daemon,
            events,
            hosts: BTreeMap::new(),
        })
    }

    /// Waits for the list of hosts to change. `None` when the watch has ended.
    pub async fn changed(&mut self) -> Option<Vec<Host>> {
        loop {
            let changed = match self.events.recv_async().await.ok()? {
                ServiceEvent::ServiceResolved(info) => {
                    let text = |key: &str| info.get_property_val_str(key).map(str::to_owned);
                    let Some(host) = host(
                        text("id"),
                        text("name"),
                        info.get_addresses().iter().map(|ip| ip.to_ip_addr()),
                        info.get_port(),
                    ) else {
                        continue;
                    };
                    let name = info.get_fullname().to_owned();
                    self.hosts.insert(name, host.clone()) != Some(host)
                }
                ServiceEvent::ServiceRemoved(_, name) => self.hosts.remove(&name).is_some(),
                _ => false,
            };
            if changed {
                return Some(self.hosts.values().cloned().collect());
            }
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

fn host(
    instance_id: Option<String>,
    pairing_name: Option<String>,
    addresses: impl Iterator<Item = IpAddr>,
    port: u16,
) -> Option<Host> {
    let instance_id =
        instance_id.filter(|id| (1..=64).contains(&id.len()) && id.is_ascii() && port != 0)?;
    // Names come from the network: keep them to one short printable line.
    let pairing_name = pairing_name
        .map(|name| {
            name.chars()
                .filter(|c| !c.is_control())
                .take(80)
                .collect::<String>()
        })
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());
    // The listener is IPv4 only. Ordinary home and office ranges come before
    // the ones virtual machines and containers tend to use.
    let addresses: BTreeSet<_> = addresses
        .filter_map(|ip| match ip {
            IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() => {
                let rank = match ip.octets() {
                    [192, 168, ..] => 0,
                    [10, ..] => 1,
                    [172, ..] => 2,
                    _ => 3,
                };
                Some((rank, ip))
            }
            _ => None,
        })
        .collect();
    let origins: Vec<_> = addresses
        .into_iter()
        .take(8)
        .map(|(_, ip)| format!("https://{ip}:{port}"))
        .collect();
    (!origins.is_empty()).then_some(Host {
        instance_id,
        pairing_name,
        origins,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_addresses_are_offered_and_names_are_cleaned() {
        let found = host(
            Some("id".into()),
            Some(" Studio\n\u{7} ".into()),
            [
                "172.17.0.1",
                "8.8.8.8",
                "fe80::1",
                "127.0.0.1",
                "192.168.1.9",
            ]
            .into_iter()
            .map(|ip| ip.parse().unwrap()),
            7614,
        )
        .unwrap();
        assert_eq!(found.pairing_name.as_deref(), Some("Studio"));
        assert_eq!(
            found.origins,
            ["https://192.168.1.9:7614", "https://172.17.0.1:7614"]
        );
        let public = || std::iter::once("8.8.8.8".parse().unwrap());
        assert!(host(Some("id".into()), None, public(), 1).is_none());
        assert!(host(None, None, public(), 1).is_none());
    }

    #[test]
    fn long_names_are_clipped_on_a_character() {
        assert!(clipped(&"é".repeat(150)).len() <= MAX_NAME_BYTES);
        assert_eq!(clipped("Studio"), "Studio");
    }
}

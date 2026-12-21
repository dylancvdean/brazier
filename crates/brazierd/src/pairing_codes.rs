//! Invitations that can be claimed with a short typed code.
//!
//! The code only fetches the full invitation, which the device then previews
//! and claims like a scanned one. Codes live in memory: they last minutes, and
//! a restarted host simply issues another. See `brazier_protocol::pairing_code`
//! for why nine digits are enough.

use std::{
    net::IpAddr,
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use brazier_protocol::{
    nearby::{Advert, Advertiser},
    pairing_code::{Agreement, Code, MAX_SLOTS, answer},
};
use tokio::sync::Notify;
use uuid::Uuid;

/// Guesses per code. A guess is spent when an exchange starts, so abandoning
/// one early does not save it.
pub const MAX_ATTEMPTS: usize = 5;
/// How long interface and listener changes that announce nothing may go unseen.
const REFRESH: Duration = Duration::from_secs(60);

/// Whether a peer may try a typed code: this computer, the local network or a
/// tailnet. A code is short, so a port forwarded from the internet must not let
/// strangers spend its guesses. Longer invitations are not held to this.
pub fn may_try(peer: IpAddr) -> bool {
    match peer.to_canonical() {
        IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || matches!(ip.octets(), [100, 64..=127, _, _])
        }
        // Tailscale's IPv6 addresses are unique local ones.
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

struct Live {
    code: Code,
    pairing_id: String,
    invite_code: String,
    expires_at: u64,
    attempts: usize,
    exchanges: Vec<(String, Agreement)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub pairing_id: String,
    pub invite_code: String,
}

#[derive(Default)]
pub struct PairingCodes {
    live: Mutex<Vec<Live>>,
    /// Port and certificate when the daemon was started serving other devices.
    launch_listener: OnceLock<(u16, String)>,
    changed: Notify,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl PairingCodes {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Live>> {
        let mut live = self
            .live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = now();
        live.retain(|entry| entry.expires_at > now);
        live
    }

    pub fn set_launch_listener(&self, port: u16, certificate_sha256: String) {
        let _ = self.launch_listener.set((port, certificate_sha256));
    }

    /// The port and certificate other devices are served, if any.
    pub async fn served(&self) -> Option<(u16, String)> {
        match crate::remote_access::controller() {
            Some(controller) => {
                let status = controller.status().await;
                status.port.zip(status.tls_certificate_sha256)
            }
            None => self.launch_listener.get().cloned(),
        }
    }

    /// A code for this invitation, unless every slot is taken.
    pub fn issue(&self, pairing_id: &str, invite_code: &str, expires_at: u64) -> Option<Code> {
        let mut live = self.lock();
        let slot = (0..MAX_SLOTS).find(|slot| live.iter().all(|e| e.code.slot() != *slot))?;
        let code = Code::generate(slot);
        live.push(Live {
            code: code.clone(),
            pairing_id: pairing_id.to_owned(),
            invite_code: invite_code.to_owned(),
            expires_at,
            attempts: 0,
            exchanges: Vec::new(),
        });
        drop(live);
        self.changed.notify_one();
        Some(code)
    }

    /// Spends one guess and answers the device. `None` when no such code can
    /// be tried any more.
    pub fn begin(
        &self,
        slot: u8,
        message: &str,
        certificate_sha256: &str,
    ) -> Option<(String, String)> {
        let mut live = self.lock();
        let entry = live
            .iter_mut()
            .find(|entry| entry.code.slot() == slot && entry.attempts < MAX_ATTEMPTS)?;
        entry.attempts += 1;
        let (agreement, reply) = answer(&entry.code, message, certificate_sha256).ok()?;
        let exchange = Uuid::new_v4().to_string();
        entry.exchanges.push((exchange.clone(), agreement));
        Some((exchange, reply))
    }

    /// Hands over the invitation once the device proves it knew the code and
    /// saw this host's own certificate. Each exchange can be finished once.
    pub fn finish(&self, exchange: &str, proof: &str) -> Option<(String, Invitation)> {
        let mut live = self.lock();
        let (entry, at) = live.iter_mut().find_map(|entry| {
            let at = entry.exchanges.iter().position(|(id, _)| id == exchange)?;
            Some((entry, at))
        })?;
        let (_, agreement) = entry.exchanges.remove(at);
        agreement.verify_device(proof).ok()?;
        Some((
            agreement.host_proof(),
            Invitation {
                pairing_id: entry.pairing_id.clone(),
                invite_code: entry.invite_code.clone(),
            },
        ))
    }

    /// The invitation was claimed or cancelled.
    pub fn forget(&self, pairing_id: &str) {
        self.lock().retain(|entry| entry.pairing_id != pairing_id);
        self.changed.notify_one();
    }

    pub fn forget_all(&self) {
        self.lock().clear();
        self.changed.notify_one();
    }

    /// When the last code that can still be tried expires.
    fn waiting_until(&self) -> Option<u64> {
        self.lock()
            .iter()
            .filter(|entry| entry.attempts < MAX_ATTEMPTS)
            .map(|entry| entry.expires_at)
            .max()
    }
}

/// Keeps the local-network advertisement in step with the listener. Hosts that
/// serve only this computer never touch the network.
pub fn spawn_advertiser(state: crate::AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut advertiser: Option<Advertiser> = None;
        let mut failed = false;
        loop {
            let waiting = state.pairing_codes.waiting_until();
            let advert = match (
                state.pairing_codes.served().await,
                state.db.daemon_identity(None).await,
            ) {
                (Some((port, _)), Ok(identity)) => Some(Advert {
                    instance_id: identity.instance_id,
                    port,
                    pairing_name: waiting.map(|_| identity.display_name),
                }),
                _ => None,
            };
            let result = match (&mut advertiser, advert) {
                (_, None) => {
                    advertiser = None;
                    Ok(())
                }
                (Some(advertiser), advert) => advertiser.set(advert),
                (slot, advert) => Advertiser::new()
                    .and_then(|mut new| new.set(advert).map(|()| new))
                    .map(|new| *slot = Some(new)),
            };
            if let Err(error) = &result
                && !failed
            {
                tracing::warn!(%error, "could not announce this host on the local network; devices can still pair by address");
            }
            failed = result.is_err();
            let wait = waiting.map_or(REFRESH, |until| {
                Duration::from_secs(until.saturating_sub(now()) + 1).min(REFRESH)
            });
            tokio::select! {
                () = state.pairing_codes.changed.notified() => {}
                () = crate::remote_access::LISTENER_CHANGED.notified() => {}
                () = tokio::time::sleep(wait) => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use brazier_protocol::pairing_code::Device;

    const CERTIFICATE: &str = "aa";

    fn typed(codes: &PairingCodes, code: &Code, seen: &str) -> Option<Invitation> {
        let (device, message) = Device::start(code);
        let (exchange, reply) = codes.begin(code.slot(), &message, CERTIFICATE)?;
        let agreement = device.finish(&reply, seen).ok()?;
        let (proof, invitation) = codes.finish(&exchange, &agreement.device_proof())?;
        agreement.verify_host(&proof).ok()?;
        assert!(
            codes.finish(&exchange, &agreement.device_proof()).is_none(),
            "an exchange finishes once"
        );
        Some(invitation)
    }

    #[test]
    fn only_nearby_and_tailnet_peers_may_try_a_code() {
        for near in [
            "127.0.0.1",
            "192.168.1.9",
            "10.0.0.2",
            "172.31.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "::1",
            "fe80::1",
            "fd7a:115c:a1e0::1",
            "::ffff:192.168.1.9",
        ] {
            assert!(may_try(near.parse().unwrap()), "{near}");
        }
        for far in [
            "8.8.8.8",
            "172.32.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "0.0.0.0",
            "2001:4860:4860::8888",
            "::ffff:8.8.8.8",
        ] {
            assert!(!may_try(far.parse().unwrap()), "{far}");
        }
    }

    #[test]
    fn the_shown_code_fetches_its_own_invitation() {
        let codes = PairingCodes::default();
        let first = codes.issue("one", "secret-one", now() + 60).unwrap();
        let second = codes.issue("two", "secret-two", now() + 60).unwrap();
        assert_ne!(first.slot(), second.slot());
        assert_eq!(
            typed(&codes, &second, CERTIFICATE).unwrap(),
            Invitation {
                pairing_id: "two".into(),
                invite_code: "secret-two".into()
            }
        );
        codes.forget("two");
        assert!(typed(&codes, &second, CERTIFICATE).is_none());
        assert!(typed(&codes, &first, CERTIFICATE).is_some());
    }

    #[test]
    fn guesses_run_out_even_when_exchanges_are_abandoned() {
        let codes = PairingCodes::default();
        let code = codes.issue("one", "secret", now() + 60).unwrap();
        assert!(typed(&codes, &code, "a relay's certificate").is_none());
        for _ in 1..MAX_ATTEMPTS {
            let (_, message) = Device::start(&code);
            assert!(codes.begin(code.slot(), &message, CERTIFICATE).is_some());
        }
        assert!(codes.waiting_until().is_none(), "no longer advertised");
        assert!(typed(&codes, &code, CERTIFICATE).is_none());
    }

    #[test]
    fn expired_codes_free_their_slots() {
        let codes = PairingCodes::default();
        for _ in 0..MAX_SLOTS {
            assert!(codes.issue("old", "secret", now()).is_some());
        }
        for _ in 0..MAX_SLOTS {
            assert!(codes.issue("new", "secret", now() + 60).is_some());
        }
        assert!(codes.issue("extra", "secret", now() + 60).is_none());
    }
}

//! Short pairing codes a person can read off one computer and type on another.
//!
//! A code is nine digits: one that picks the invitation and eight that prove
//! the typist can see the host's screen. Eight digits are far too few to send
//! or hash, so the two sides run SPAKE2: a guess costs one online attempt, and
//! a recorded exchange says nothing about the code.
//!
//! The receiving device does not know the host's certificate yet. Both sides
//! therefore confirm the key over the certificate they see on the connection.
//! A relay presenting its own certificate makes the confirmations differ, and
//! the host releases the invitation only after checking the device's.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use uuid::Uuid;

const DEVICE: &[u8] = b"brazier-pairing-device";
const HOST: &[u8] = b"brazier-pairing-host";
const CONTEXT: &[u8] = b"brazier-pairing-code-v1";
const SECRET_DIGITS: usize = 8;
pub const MAX_SLOTS: u8 = 10;

/// Wrong code, or someone between the two devices. The two look the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mismatch;

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the pairing code does not match")
    }
}

impl std::error::Error for Mismatch {}

#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    slot: u8,
    secret: String,
}

impl Code {
    pub fn generate(slot: u8) -> Self {
        // 62 random bits, so the bias toward low codes is below 2^-35.
        let random = Uuid::new_v4().as_u128() as u64 & ((1 << 62) - 1);
        Self {
            slot: slot % MAX_SLOTS,
            secret: format!("{:08}", random % 10_u64.pow(SECRET_DIGITS as u32)),
        }
    }

    /// Accepts the code however it was typed: spaces and dashes are ignored.
    pub fn parse(input: &str) -> Option<Self> {
        let mut digits = String::new();
        for c in input.trim().chars() {
            match c {
                '0'..='9' => digits.push(c),
                ' ' | '-' | '\u{a0}' | '\u{2010}'..='\u{2015}' => {}
                _ => return None,
            }
        }
        (digits.len() == SECRET_DIGITS + 1).then(|| Self {
            slot: digits.as_bytes()[0] - b'0',
            secret: digits[1..].to_owned(),
        })
    }

    pub fn slot(&self) -> u8 {
        self.slot
    }

    fn password(&self) -> Password {
        Password::new(self.secret.as_bytes())
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let digits = format!("{}{}", self.slot, self.secret);
        write!(f, "{}-{}-{}", &digits[..3], &digits[3..6], &digits[6..])
    }
}

/// The agreed key and everything both sides must have seen alike.
pub struct Agreement {
    key: Vec<u8>,
    transcript: Vec<u8>,
}

impl Agreement {
    fn new(key: Vec<u8>, certificate_sha256: &str, device: &[u8], host: &[u8]) -> Self {
        let mut transcript = Vec::new();
        for part in [
            CONTEXT,
            certificate_sha256.to_ascii_lowercase().as_bytes(),
            device,
            host,
        ] {
            transcript.extend((part.len() as u64).to_be_bytes());
            transcript.extend(part);
        }
        Self { key, transcript }
    }

    fn mac(&self, role: &[u8]) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(role);
        mac.update(&self.transcript);
        mac
    }

    fn verify(&self, role: &[u8], proof: &str) -> Result<(), Mismatch> {
        let proof = hex::decode(proof).map_err(|_| Mismatch)?;
        self.mac(role).verify_slice(&proof).map_err(|_| Mismatch)
    }

    pub fn device_proof(&self) -> String {
        hex::encode(self.mac(DEVICE).finalize().into_bytes())
    }

    pub fn host_proof(&self) -> String {
        hex::encode(self.mac(HOST).finalize().into_bytes())
    }

    pub fn verify_device(&self, proof: &str) -> Result<(), Mismatch> {
        self.verify(DEVICE, proof)
    }

    pub fn verify_host(&self, proof: &str) -> Result<(), Mismatch> {
        self.verify(HOST, proof)
    }
}

/// The receiving device's half, kept between its message and the host's.
pub struct Device {
    state: Spake2<Ed25519Group>,
    message: Vec<u8>,
}

impl Device {
    pub fn start(code: &Code) -> (Self, String) {
        let (state, message) = Spake2::<Ed25519Group>::start_a(
            &code.password(),
            &Identity::new(DEVICE),
            &Identity::new(HOST),
        );
        let encoded = hex::encode(&message);
        (Self { state, message }, encoded)
    }

    /// `certificate_sha256` is the certificate this device sees the host serve.
    pub fn finish(
        self,
        host_message: &str,
        certificate_sha256: &str,
    ) -> Result<Agreement, Mismatch> {
        let host = hex::decode(host_message).map_err(|_| Mismatch)?;
        let key = self.state.finish(&host).map_err(|_| Mismatch)?;
        Ok(Agreement::new(
            key,
            certificate_sha256,
            &self.message,
            &host,
        ))
    }
}

/// The host's half: answers a device's message with its own.
/// `certificate_sha256` is the certificate this host serves.
pub fn answer(
    code: &Code,
    device_message: &str,
    certificate_sha256: &str,
) -> Result<(Agreement, String), Mismatch> {
    let device = hex::decode(device_message).map_err(|_| Mismatch)?;
    let (state, message) = Spake2::<Ed25519Group>::start_b(
        &code.password(),
        &Identity::new(DEVICE),
        &Identity::new(HOST),
    );
    let key = state.finish(&device).map_err(|_| Mismatch)?;
    Ok((
        Agreement::new(key, certificate_sha256, &device, &message),
        hex::encode(message),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(typed: &Code, shown: &Code, seen: &str, served: &str) -> (Agreement, Agreement) {
        let (device, message) = Device::start(typed);
        let (host, reply) = answer(shown, &message, served).unwrap();
        (device.finish(&reply, seen).unwrap(), host)
    }

    #[test]
    fn a_code_survives_being_read_aloud_and_typed() {
        for slot in 0..MAX_SLOTS {
            let code = Code::generate(slot);
            let shown = code.to_string();
            assert_eq!(shown.len(), 11);
            assert_eq!(code.slot(), slot);
            for typed in [shown.replace('-', " "), shown.replace('-', ""), shown] {
                assert!(Code::parse(&format!(" {typed} ")).unwrap() == code);
            }
        }
        for bad in [
            "",
            "12345678",
            "1234567890",
            "12345678a",
            "brazier-pairing:{}",
        ] {
            assert!(Code::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_right_code_on_the_right_certificate_agrees_both_ways() {
        let code = Code::generate(3);
        let (device, host) = exchange(&code, &code, &"AB".repeat(32), &"ab".repeat(32));
        assert!(host.verify_device(&device.device_proof()).is_ok());
        assert!(device.verify_host(&host.host_proof()).is_ok());
        // One side's proof cannot be echoed back as the other's.
        assert!(device.verify_host(&device.device_proof()).is_err());
    }

    #[test]
    fn a_wrong_code_or_a_relayed_certificate_is_refused() {
        let code = Code::parse("300000001").unwrap();
        let wrong = Code::parse("300000002").unwrap();
        for (typed, seen) in [(&wrong, "aa"), (&code, "bb")] {
            let (device, host) = exchange(typed, &code, seen, "aa");
            assert!(host.verify_device(&device.device_proof()).is_err());
            assert!(device.verify_host(&host.host_proof()).is_err());
        }
        assert!(answer(&code, "zz", "aa").is_err());
        assert!(answer(&code, "00", "aa").is_err());
    }
}

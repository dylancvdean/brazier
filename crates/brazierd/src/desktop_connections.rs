//! Local desktop profile storage shared by the two macOS clients. The CLI uses
//! private pipes, so credentials never appear in arguments or network APIs.

use std::{
    fs::{self, OpenOptions},
    io,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_sha256: Option<String>,
    #[serde(default)]
    pub agent_on_this_computer: bool,
    #[serde(default)]
    pub follows_host_name: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential_id: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct Store {
    profiles: Vec<Profile>,
    #[serde(default)]
    imports: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    profiles: Vec<Profile>,
    imported_sources: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "kebab-case")]
pub enum Request {
    List,
    Upsert {
        profile: Profile,
    },
    Delete {
        id: String,
    },
    Import {
        source: String,
        profiles: Vec<Profile>,
    },
}

trait Credentials {
    fn read(&self, id: &str) -> anyhow::Result<String>;
    fn write(&self, id: &str, key: &str) -> anyhow::Result<()>;
    fn remove(&self, id: &str);
}

#[cfg(target_os = "macos")]
struct Keychain;
#[cfg(target_os = "macos")]
impl Credentials for Keychain {
    fn read(&self, id: &str) -> anyhow::Result<String> {
        let bytes =
            security_framework::passwords::get_generic_password("com.brazier.desktop.remote", id)
                .context("unlock Keychain to read shared remote credentials")?;
        String::from_utf8(bytes).context("decode shared remote credential")
    }
    fn write(&self, id: &str, key: &str) -> anyhow::Result<()> {
        security_framework::passwords::set_generic_password(
            "com.brazier.desktop.remote",
            id,
            key.as_bytes(),
        )
        .context("unlock Keychain to save shared remote credentials")
    }
    fn remove(&self, id: &str) {
        let _ = security_framework::passwords::delete_generic_password(
            "com.brazier.desktop.remote",
            id,
        );
    }
}

#[cfg(not(target_os = "macos"))]
struct PrivateFileCredentials {
    path: std::path::PathBuf,
}

#[cfg(not(target_os = "macos"))]
impl PrivateFileCredentials {
    fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("desktop-credentials.json"),
        }
    }

    fn load(&self) -> anyhow::Result<std::collections::HashMap<String, String>> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .context("read saved desktop credentials; original file preserved"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
            Err(error) => Err(error).context("read saved desktop credentials"),
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl Credentials for PrivateFileCredentials {
    fn read(&self, id: &str) -> anyhow::Result<String> {
        self.load()?
            .remove(id)
            .context("saved remote credential not found")
    }

    fn write(&self, id: &str, key: &str) -> anyhow::Result<()> {
        let mut map = self.load()?;
        map.insert(id.to_owned(), key.to_owned());
        crate::service::publish_private_json(&self.path, &map)
    }

    fn remove(&self, id: &str) {
        if let Ok(mut map) = self.load()
            && map.remove(id).is_some()
        {
            let _ = crate::service::publish_private_json(&self.path, &map);
        }
    }
}

pub fn command(directory: &Path) -> anyhow::Result<()> {
    use std::io::Read;
    let mut input = Vec::new();
    io::stdin().take(1_048_577).read_to_end(&mut input)?;
    ensure!(
        input.len() <= 1_048_576,
        "desktop connection request is too large"
    );
    let request = serde_json::from_slice(&input).context("decode desktop connection request")?;
    #[cfg(target_os = "macos")]
    let profiles = execute(directory, request, &Keychain)?;
    #[cfg(not(target_os = "macos"))]
    let profiles = execute(directory, request, &PrivateFileCredentials::new(directory))?;
    serde_json::to_writer(io::stdout(), &profiles)?;
    Ok(())
}

fn validate(profile: &Profile) -> anyhow::Result<()> {
    ensure!(
        profile.id != "local"
            && !profile.id.is_empty()
            && profile.id.len() <= 128
            && profile
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
        "invalid remote profile ID"
    );
    ensure!(
        !profile.name.trim().is_empty() && profile.name.chars().count() <= 80,
        "invalid remote profile name"
    );
    let url = reqwest::Url::parse(&profile.base_url).context("invalid remote origin")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && matches!(url.path(), "" | "/"),
        "invalid remote origin"
    );
    if let Some(pin) = &profile.certificate_sha256 {
        ensure!(
            url.scheme() == "https"
                && pin.len() == 64
                && pin.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid remote certificate pin"
        );
    }
    ensure!(
        profile
            .api_key
            .as_ref()
            .is_none_or(|key| key.len() <= 16_384),
        "remote credential is too large"
    );
    Ok(())
}

fn execute(
    directory: &Path,
    request: Request,
    credentials: &impl Credentials,
) -> anyhow::Result<Response> {
    fs::create_dir_all(directory)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(directory.join("desktop-connections.lock"))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => bail!("could not lock desktop connections: {error}"),
        }
    }
    let path = directory.join("desktop-connections.json");
    let mut store: Store = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .context("read shared desktop connections; original file preserved")?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Store::default(),
        Err(error) => return Err(error).context("read shared desktop connections"),
    };
    let mut obsolete = Vec::new();
    let mut fresh = Vec::new();
    let changed = match request {
        Request::List => false,
        Request::Delete { id } => {
            store.profiles.retain(|profile| {
                if profile.id != id {
                    return true;
                }
                obsolete.extend(profile.credential_id.clone());
                false
            });
            true
        }
        Request::Upsert { mut profile } => {
            validate(&profile)?;
            // Credential references come only from our locked store, never the caller.
            profile.credential_id = None;
            if let Some(previous) = store
                .profiles
                .iter()
                .find(|previous| previous.id == profile.id)
            {
                if profile.api_key.is_none() {
                    ensure!(
                        reqwest::Url::parse(&previous.base_url)?.origin()
                            == reqwest::Url::parse(&profile.base_url)?.origin()
                            || previous.credential_id.is_none(),
                        "enter the credential again when changing the remote origin"
                    );
                    profile.credential_id = previous.credential_id.clone();
                } else {
                    obsolete.extend(previous.credential_id.clone());
                }
            }
            prepare_credential(&mut profile, credentials, &mut fresh)?;
            store.profiles.retain(|previous| previous.id != profile.id);
            store.profiles.push(profile);
            true
        }
        Request::Import { source, profiles } => {
            ensure!(
                matches!(source.as_str(), "electron-v1" | "native-v1"),
                "invalid desktop migration source"
            );
            if store.imports.contains(&source) {
                false
            } else {
                for profile in &profiles {
                    validate(profile)?;
                }
                for mut profile in profiles {
                    if store
                        .profiles
                        .iter()
                        .any(|previous| previous.id == profile.id)
                    {
                        continue;
                    }
                    profile.credential_id = None;
                    if let Err(error) = prepare_credential(&mut profile, credentials, &mut fresh) {
                        for id in &fresh {
                            credentials.remove(id);
                        }
                        return Err(error);
                    }
                    store.profiles.push(profile);
                }
                store.imports.push(source);
                true
            }
        }
    };
    if changed {
        if let Err(error) = crate::service::publish_private_json(&path, &store) {
            for id in &fresh {
                credentials.remove(id);
            }
            return Err(error);
        }
        for id in obsolete {
            credentials.remove(&id);
        }
    }
    let profiles = store
        .profiles
        .into_iter()
        .map(|mut profile| {
            profile.api_key = profile
                .credential_id
                .as_ref()
                .map(|id| credentials.read(id))
                .transpose()?;
            profile.credential_id = None;
            Ok(profile)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(Response {
        profiles,
        imported_sources: store.imports,
    })
}

fn prepare_credential(
    profile: &mut Profile,
    credentials: &impl Credentials,
    fresh: &mut Vec<String>,
) -> anyhow::Result<()> {
    if let Some(key) = profile.api_key.take().filter(|key| !key.is_empty()) {
        let id = Uuid::new_v4().to_string();
        credentials.write(&id, &key)?;
        profile.credential_id = Some(id.clone());
        fresh.push(id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, sync::Mutex};

    #[derive(Default)]
    struct MemoryCredentials(Mutex<HashMap<String, String>>);
    impl Credentials for MemoryCredentials {
        fn read(&self, id: &str) -> anyhow::Result<String> {
            self.0
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .context("missing credential")
        }
        fn write(&self, id: &str, key: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().insert(id.to_owned(), key.to_owned());
            Ok(())
        }
        fn remove(&self, id: &str) {
            self.0.lock().unwrap().remove(id);
        }
    }

    fn profile(id: &str) -> Profile {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": "Studio", "baseUrl": "https://100.64.0.2:7614",
            "apiKey": "private-paired-key", "certificateSha256": "a".repeat(64),
            "daemonInstanceId": "host-1", "agentOnThisComputer": true
        }))
        .unwrap()
    }

    #[test]
    fn independent_clients_share_profiles_and_credentials_without_plaintext_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryCredentials::default();
        execute(
            dir.path(),
            Request::Upsert {
                profile: profile("first"),
            },
            &keys,
        )
        .unwrap();
        execute(
            dir.path(),
            Request::Upsert {
                profile: profile("second"),
            },
            &keys,
        )
        .unwrap();
        let saved = execute(dir.path(), Request::List, &keys).unwrap().profiles;
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].api_key.as_deref(), Some("private-paired-key"));
        assert!(saved[0].agent_on_this_computer);
        assert_eq!(
            saved[0].certificate_sha256.as_deref(),
            Some("a".repeat(64).as_str())
        );
        let disk = fs::read_to_string(dir.path().join("desktop-connections.json")).unwrap();
        assert!(!disk.contains("private-paired-key"));
        assert!(!disk.contains("apiKey"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(dir.path().join("desktop-connections.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn repeated_migration_cannot_resurrect_deleted_profiles_or_overwrite_shared_edits() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryCredentials::default();
        let import = || Request::Import {
            source: "electron-v1".into(),
            profiles: vec![profile("first")],
        };
        execute(dir.path(), import(), &keys).unwrap();
        let mut edit = profile("first");
        edit.name = "Renamed in native".into();
        edit.api_key = None;
        execute(dir.path(), Request::Upsert { profile: edit }, &keys).unwrap();
        assert_eq!(
            execute(dir.path(), import(), &keys).unwrap().profiles[0].name,
            "Renamed in native"
        );
        execute(dir.path(), Request::Delete { id: "first".into() }, &keys).unwrap();
        assert!(
            execute(dir.path(), import(), &keys)
                .unwrap()
                .profiles
                .is_empty()
        );
        assert!(keys.0.lock().unwrap().is_empty());
    }

    #[test]
    fn changing_origin_requires_replacing_the_old_credential() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryCredentials::default();
        execute(
            dir.path(),
            Request::Upsert {
                profile: profile("first"),
            },
            &keys,
        )
        .unwrap();
        let mut changed = profile("first");
        changed.base_url = "https://100.64.0.3:7614".into();
        changed.api_key = None;
        assert!(execute(dir.path(), Request::Upsert { profile: changed }, &keys).is_err());
        assert_eq!(
            execute(dir.path(), Request::List, &keys).unwrap().profiles[0].base_url,
            "https://100.64.0.2:7614"
        );
        let mut cleared = profile("first");
        cleared.api_key = Some(String::new());
        assert!(
            execute(dir.path(), Request::Upsert { profile: cleared }, &keys)
                .unwrap()
                .profiles[0]
                .api_key
                .is_none()
        );
        assert!(keys.0.lock().unwrap().is_empty());
    }

    #[test]
    fn corrupt_metadata_is_preserved_instead_of_replaced_with_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop-connections.json");
        fs::write(&path, b"broken").unwrap();
        assert!(
            execute(
                dir.path(),
                Request::Upsert {
                    profile: profile("first")
                },
                &MemoryCredentials::default()
            )
            .is_err()
        );
        assert_eq!(fs::read(path).unwrap(), b"broken");
    }

    #[test]
    fn concurrent_app_updates_do_not_lose_unrelated_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryCredentials::default();
        std::thread::scope(|scope| {
            for index in 0..8 {
                let keys = &keys;
                let directory = dir.path();
                scope.spawn(move || {
                    execute(
                        directory,
                        Request::Upsert {
                            profile: profile(&format!("host-{index}")),
                        },
                        keys,
                    )
                    .unwrap();
                });
            }
        });
        assert_eq!(
            execute(dir.path(), Request::List, &keys)
                .unwrap()
                .profiles
                .len(),
            8
        );
    }

    #[test]
    fn locked_keychain_does_not_commit_a_migration_or_discard_saved_profiles() {
        struct Locked;
        impl Credentials for Locked {
            fn read(&self, _: &str) -> anyhow::Result<String> {
                bail!("locked")
            }
            fn write(&self, _: &str, _: &str) -> anyhow::Result<()> {
                bail!("locked")
            }
            fn remove(&self, _: &str) {}
        }
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryCredentials::default();
        execute(
            dir.path(),
            Request::Upsert {
                profile: profile("existing"),
            },
            &keys,
        )
        .unwrap();
        let before = fs::read(dir.path().join("desktop-connections.json")).unwrap();
        let import = || Request::Import {
            source: "native-v1".into(),
            profiles: vec![profile("imported")],
        };
        assert!(execute(dir.path(), import(), &Locked).is_err());
        assert_eq!(
            fs::read(dir.path().join("desktop-connections.json")).unwrap(),
            before
        );
        let retried = execute(dir.path(), import(), &keys).unwrap();
        assert_eq!(retried.profiles.len(), 2);
        assert!(retried.imported_sources.contains(&"native-v1".to_owned()));
    }
}

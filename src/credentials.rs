use std::fs::{self, File};

use anyhow::{Context, Result, ensure};
use keyring::{Entry, Error as KeyringError};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const SERVICE: &str = "dev.octolab.app";
const ACTIVE: &str = "active-profile";
const LEGACY: [&str; 3] = ["github-app-id", "github-app-private-key", "webhook-secret"];
// Leave room below the Windows Credential Manager blob limit, including for 4096-bit PEMs.
const CHUNK: usize = 2048;
const MAX_PARTS: usize = 8;

pub struct AppCredentials {
    pub app_id: String,
    pub private_key_pem: Zeroizing<Vec<u8>>,
}

pub fn configure(app_id: &str, key: &[u8], replacement: Option<&str>) -> Result<()> {
    locked()?.configure(app_id, key, replacement)
}

pub fn load_app() -> Result<AppCredentials> {
    locked()?.load_app()
}

pub fn load_webhook_secret() -> Result<(String, Zeroizing<String>)> {
    locked()?.load_webhook_secret()
}

pub fn configured() -> Result<(bool, bool, bool)> {
    locked()?.configured()
}

pub fn clear() -> Result<()> {
    locked()?.clear()
}

trait Keyring {
    fn password(&self, account: &str) -> Result<Option<Zeroizing<String>>>;
    fn read_secret(&self, account: &str) -> Result<Zeroizing<Vec<u8>>>;
    fn set_password(&mut self, account: &str, value: &str) -> Result<()>;
    fn set_secret(&mut self, account: &str, value: &[u8]) -> Result<()>;
    fn delete(&mut self, account: &str) -> Result<()>;
}

struct SystemKeyring {
    _lock: File,
}

fn locked() -> Result<Store<SystemKeyring>> {
    ensure!(!cfg!(test), "system credentials are disabled in unit tests");
    // All archives share the OS account's keyring. The lock file stores no credentials.
    let path = crate::storage::default_database_path()?.with_file_name("keyring.lock");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock()
        .context("another OctoLab process is updating credentials")?;
    Ok(Store {
        ring: SystemKeyring { _lock: file },
    })
}

impl SystemKeyring {
    fn entry(&self, account: &str) -> Result<Entry> {
        Entry::new(SERVICE, account).context("cannot open the system keyring")
    }
}

impl Keyring for SystemKeyring {
    fn password(&self, account: &str) -> Result<Option<Zeroizing<String>>> {
        match self.entry(account)?.get_password() {
            Ok(value) => Ok(Some(Zeroizing::new(value))),
            Err(KeyringError::NoEntry) => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("failed to read {account} from keyring"))
            }
        }
    }

    fn read_secret(&self, account: &str) -> Result<Zeroizing<Vec<u8>>> {
        let bytes = self
            .entry(account)?
            .get_secret()
            .context("incomplete keyring profile; run `octolab auth set`")?;
        Ok(Zeroizing::new(bytes))
    }

    fn set_password(&mut self, account: &str, value: &str) -> Result<()> {
        Ok(self.entry(account)?.set_password(value)?)
    }

    fn set_secret(&mut self, account: &str, value: &[u8]) -> Result<()> {
        Ok(self.entry(account)?.set_secret(value)?)
    }

    fn delete(&mut self, account: &str) -> Result<()> {
        match self.entry(account)?.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Profile {
    app_id: String,
    slot: u8,
    parts: usize,
    has_secret: bool,
}

impl Profile {
    fn parse(value: &str) -> Result<Self> {
        let profile: Self = serde_json::from_str(value).context("invalid keyring profile")?;
        ensure!(
            (1..=MAX_PARTS).contains(&profile.parts),
            "invalid private key length"
        );
        ensure!(matches!(profile.slot, 1 | 2), "invalid keyring slot");
        Ok(profile)
    }

    fn key(&self, ring: &impl Keyring) -> Result<Zeroizing<Vec<u8>>> {
        if self.slot == 0 {
            let pem = ring
                .password(LEGACY[1])?
                .context("missing legacy private key")?;
            return Ok(Zeroizing::new(pem.as_bytes().to_vec()));
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(CHUNK * self.parts));
        for i in 0..self.parts {
            let part = ring.read_secret(&format!("pem-{}-{i}", self.slot))?;
            ensure!(part.len() <= CHUNK, "invalid private key length");
            bytes.extend_from_slice(&part);
        }
        Ok(bytes)
    }

    fn secret(&self, ring: &impl Keyring) -> Result<Option<Zeroizing<String>>> {
        if self.slot == 0 {
            return ring.password(LEGACY[2]);
        }
        if !self.has_secret {
            return Ok(None);
        }
        let bytes = ring.read_secret(&format!("hook-{}", self.slot))?;
        Ok(Some(Zeroizing::new(
            std::str::from_utf8(&bytes)?.to_owned(),
        )))
    }

    fn stage(&self, ring: &mut impl Keyring, key: &[u8], secret: Option<&str>) -> Result<()> {
        for (i, part) in key.chunks(CHUNK).enumerate() {
            ring.set_secret(&format!("pem-{}-{i}", self.slot), part)?;
        }
        if let Some(secret) = secret {
            ring.set_secret(&format!("hook-{}", self.slot), secret.as_bytes())?;
        }
        Ok(())
    }
}

struct Store<K> {
    ring: K,
}

impl<K: Keyring> Store<K> {
    fn resolve(&self, published: Option<&str>) -> Result<Option<Profile>> {
        if let Some(value) = published {
            return Profile::parse(value).map(Some);
        }
        Ok(self.ring.password(LEGACY[0])?.map(|id| Profile {
            app_id: id.to_string(),
            slot: 0,
            parts: 1,
            has_secret: false,
        }))
    }

    fn active(&self) -> Result<Option<Profile>> {
        let value = self.ring.password(ACTIVE)?;
        self.resolve(value.as_ref().map(|s| s.as_str()))
    }

    fn required(&self) -> Result<Profile> {
        self.active()?
            .context("configure an App with `octolab auth set`")
    }

    fn load_app(&self) -> Result<AppCredentials> {
        let profile = self.required()?;
        Ok(AppCredentials {
            private_key_pem: profile.key(&self.ring)?,
            app_id: profile.app_id,
        })
    }

    fn load_webhook_secret(&self) -> Result<(String, Zeroizing<String>)> {
        let profile = self.required()?;
        let secret = profile
            .secret(&self.ring)?
            .context("configure a webhook secret with `octolab auth set`")?;
        Ok((profile.app_id, secret))
    }

    fn configured(&self) -> Result<(bool, bool, bool)> {
        let Some(profile) = self.active()? else {
            return Ok((false, false, false));
        };
        Ok((
            true,
            !profile.key(&self.ring)?.is_empty(),
            profile.secret(&self.ring)?.is_some(),
        ))
    }

    fn configure(&mut self, app_id: &str, key: &[u8], replacement: Option<&str>) -> Result<()> {
        let parts = key.len().div_ceil(CHUNK);
        ensure!(
            (1..=MAX_PARTS).contains(&parts),
            "expected a PEM of at most 16 KiB"
        );
        ensure!(!app_id.trim().is_empty(), "GitHub App ID is required");
        let original = self.ring.password(ACTIVE)?;
        let published = original.as_ref().map(|s| s.as_str());
        let previous = self.resolve(published)?;
        let same = previous.as_ref().filter(|p| p.app_id == app_id);
        let kept = match (replacement, same) {
            (None, Some(old)) => old.secret(&self.ring)?,
            _ => None,
        };
        let secret = replacement.or_else(|| kept.as_ref().map(|s| s.as_str()));
        ensure!(
            secret.is_none_or(|s| (1..=CHUNK).contains(&s.len())),
            "expected a 1–2048 byte webhook secret"
        );
        let next = Profile {
            app_id: app_id.to_owned(),
            slot: if previous.is_some_and(|p| p.slot == 1) {
                2
            } else {
                1
            },
            parts,
            has_secret: secret.is_some(),
        };
        self.install(&next, key, secret, published)
    }

    fn install(
        &mut self,
        next: &Profile,
        key: &[u8],
        secret: Option<&str>,
        published: Option<&str>,
    ) -> Result<()> {
        let json = serde_json::to_string(next)?;
        self.clear_slot(next.slot)?;
        if let Err(error) = next.stage(&mut self.ring, key, secret) {
            return self.abort(next.slot, error);
        }
        // A failed publication may already have changed ACTIVE. Never erase a referenced slot.
        if let Err(error) = self.ring.set_password(ACTIVE, &json) {
            self.restore(published)
                .context("failed to restore the previous keyring profile")?;
            return self.abort(next.slot, error);
        }
        self.clear_slot(3 - next.slot)
            .and_then(|_| self.clear_legacy())
            .context("new profile active, but failed to remove old credentials")
    }

    fn restore(&mut self, published: Option<&str>) -> Result<()> {
        let current = self.ring.password(ACTIVE)?;
        if current.as_ref().map(|s| s.as_str()) == published {
            return Ok(());
        }
        match published {
            Some(value) => self.ring.set_password(ACTIVE, value),
            None => self.ring.delete(ACTIVE),
        }
    }

    fn abort(&mut self, slot: u8, error: anyhow::Error) -> Result<()> {
        self.clear_slot(slot)
            .context("failed to remove an incomplete keyring update")?;
        Err(error).context("failed to store credentials; previous profile retained")
    }

    fn clear(&mut self) -> Result<()> {
        self.clear_legacy()?;
        self.ring.delete(ACTIVE)?;
        self.clear_slot(1)?;
        self.clear_slot(2)
    }

    fn clear_legacy(&mut self) -> Result<()> {
        LEGACY
            .into_iter()
            .try_for_each(|name| self.ring.delete(name))
    }

    fn clear_slot(&mut self, slot: u8) -> Result<()> {
        self.ring.delete(&format!("hook-{slot}"))?;
        for i in 0..MAX_PARTS {
            self.ring.delete(&format!("pem-{slot}-{i}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

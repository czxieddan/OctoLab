use std::collections::HashMap;

use super::*;

#[derive(Default)]
struct MemoryKeyring {
    entries: HashMap<String, Vec<u8>>,
    fail_after_write: Option<&'static str>,
}

impl Keyring for MemoryKeyring {
    fn password(&self, account: &str) -> Result<Option<Zeroizing<String>>> {
        self.entries
            .get(account)
            .map(|bytes| Ok(Zeroizing::new(String::from_utf8(bytes.clone())?)))
            .transpose()
    }

    fn read_secret(&self, account: &str) -> Result<Zeroizing<Vec<u8>>> {
        let bytes = self.entries.get(account).context("missing test secret")?;
        Ok(Zeroizing::new(bytes.clone()))
    }

    fn set_password(&mut self, account: &str, value: &str) -> Result<()> {
        self.set_secret(account, value.as_bytes())
    }

    fn set_secret(&mut self, account: &str, value: &[u8]) -> Result<()> {
        self.entries.insert(account.into(), value.to_vec());
        if self.fail_after_write == Some(account) {
            self.fail_after_write = None;
            anyhow::bail!("simulated write failure");
        }
        Ok(())
    }

    fn delete(&mut self, account: &str) -> Result<()> {
        self.entries.remove(account);
        Ok(())
    }
}

fn store() -> Store<MemoryKeyring> {
    Store {
        ring: MemoryKeyring::default(),
    }
}

#[test]
fn rotates_chunked_keys_and_only_retains_the_same_apps_secret() -> Result<()> {
    let mut store = store();
    let key = vec![42; CHUNK * 2 + 1];
    store.configure("1", &key, Some("first"))?;
    assert_eq!(*store.load_app()?.private_key_pem, key);
    store.configure("1", b"second", None)?;
    assert_eq!(*store.load_app()?.private_key_pem, b"second");
    assert_eq!(*store.load_webhook_secret()?.1, "first");
    assert!(!store.ring.entries.contains_key("pem-1-2"));
    store.configure("2", b"third", None)?;
    assert_eq!(store.configured()?, (true, true, false));
    assert!(store.load_webhook_secret().is_err());
    store.clear()?;
    assert!(store.ring.entries.is_empty());
    Ok(())
}

#[test]
fn restores_previous_profile_even_if_publication_wrote_before_failing() -> Result<()> {
    let mut store = store();
    store.configure("1", b"original", Some("original hook"))?;
    let original = store.ring.entries.clone();
    for account in ["pem-2-1", "hook-2", ACTIVE] {
        store.ring.fail_after_write = Some(account);
        assert!(
            store
                .configure("2", &vec![0; CHUNK + 1], Some("new"))
                .is_err()
        );
        assert_eq!(store.ring.entries, original);
        assert_eq!(store.load_app()?.app_id, "1");
        assert_eq!(*store.load_webhook_secret()?.1, "original hook");
    }
    Ok(())
}

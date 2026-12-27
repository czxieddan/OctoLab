use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use crate::model::Delivery;

pub fn export(
    delivery: &Delivery,
    path: &Path,
    force: bool,
    case: bool,
    redact: &[String],
    include_sensitive: bool,
) -> Result<()> {
    ensure!(
        !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("redb")),
        "refusing to overwrite a database"
    );
    let contents = fixture(delivery, case, redact, include_sensitive)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create fixture directory {}", parent.display()))?;
    let mut file = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, &contents)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    let result = if force {
        file.persist(path)
    } else {
        file.persist_noclobber(path)
    };
    match result {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!(
                "fixture {} already exists; pass --force to replace it",
                path.display()
            );
        }
        Err(error) => {
            Err(error.error).with_context(|| format!("failed to save {}", path.display()))
        }
    }
}

fn fixture(
    delivery: &Delivery,
    case: bool,
    redact: &[String],
    include_sensitive: bool,
) -> Result<Value> {
    let mut payload = delivery.payload()?.clone();
    for pointer in redact {
        let value = payload.pointer_mut(pointer).with_context(|| {
            format!("redaction pointer {pointer:?} not found; no fixture written")
        })?;
        *value = Value::String("[REDACTED]".into());
    }
    if !include_sensitive {
        redact_sensitive(&mut payload);
    }
    if !case {
        return Ok(payload);
    }
    let summary = &delivery.summary;
    Ok(json!({
        "headers": {
            "Content-Type": "application/json",
            "X-GitHub-Delivery": summary.guid,
            "X-GitHub-Event": summary.event
        },
        "payload": payload,
        "recorded_status": summary.status_code
    }))
}

fn redact_sensitive(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for (key, field) in object.iter_mut() {
                if [
                    "secret",
                    "password",
                    "token",
                    "authorization",
                    "private_key",
                    "credential",
                ]
                .iter()
                .any(|word| key.to_ascii_lowercase().contains(word))
                {
                    *field = Value::String("[REDACTED]".into());
                } else {
                    redact_sensitive(field);
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(redact_sensitive),
        _ => {}
    }
}

pub fn default_path(id: u64) -> PathBuf {
    PathBuf::from(format!("fixture-{id}.json"))
}

#[cfg(test)]
mod tests {
    use super::export;
    use crate::model::sample;
    use serde_json::json;
    use std::fs;

    #[test]
    fn creates_parent_and_refuses_to_overwrite_without_force() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixtures/issue-opened.json");
        let delivery = sample(12, json!({"ok": true, "access_token": "sensitive"}));
        export(&delivery, &path, false, false, &[], false).unwrap();
        assert!(export(&delivery, &path, false, false, &[], false).is_err());
        assert!(export(&delivery, &path, true, true, &["/missing".into()], false).is_err());
        let original: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(original["access_token"], "[REDACTED]");
        export(&delivery, &path, true, true, &["/ok".into()], false).unwrap();
        let case: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(case["payload"]["ok"], "[REDACTED]");
        assert_eq!(case["payload"]["access_token"], "[REDACTED]");
        assert_eq!(case["headers"]["X-GitHub-Event"], "issues");
    }
}

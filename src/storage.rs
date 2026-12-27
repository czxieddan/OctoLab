use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use redb::{
    Database, MultimapTableDefinition, ReadableDatabase, ReadableMultimapTable, ReadableTable,
    ReadableTableMetadata, TableDefinition,
};

use crate::model::{Delivery, DeliverySummary, ReplayRecord};

const DELIVERIES: TableDefinition<&str, &[u8]> = TableDefinition::new("deliveries");
const SUMMARIES: TableDefinition<u64, &[u8]> = TableDefinition::new("summaries");
const SOURCE: TableDefinition<&str, &str> = TableDefinition::new("source");
const REPLAYS: TableDefinition<u64, &[u8]> = TableDefinition::new("replays");
const BY_DELIVERY: MultimapTableDefinition<u64, u64> =
    MultimapTableDefinition::new("replays_by_delivery");

pub struct Store {
    database: Database,
    #[cfg(feature = "desktop")]
    path: PathBuf,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create data directory {}", parent.display()))?;
        }
        let database = Database::create(path).with_context(|| {
            format!(
                "failed to open local store {}; close other OctoLab windows using it",
                path.display()
            )
        })?;
        let write = database.begin_write()?;
        {
            let records = write.open_table(DELIVERIES)?;
            let mut index = write.open_table(SUMMARIES)?;
            if index.len()? != records.len()? {
                for row in records.iter()? {
                    let (_, bytes) = row?;
                    let record: Delivery = serde_json::from_slice(bytes.value())?;
                    let summary = serde_json::to_vec(&record.metadata())?;
                    index.insert(record.summary.id, summary.as_slice())?;
                }
            }
            write.open_table(SOURCE)?;
            migrate_replays(&write)?;
        }
        write
            .commit()
            .context("failed to initialize local archive")?;
        Ok(Self {
            database,
            #[cfg(feature = "desktop")]
            path: path.to_path_buf(),
        })
    }

    #[cfg(feature = "desktop")]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn replay_history_recent(
        &self,
        delivery_id: Option<u64>,
        limit: usize,
    ) -> Result<Vec<ReplayRecord>> {
        let read = self.database.begin_read()?;
        let table = read.open_table(REPLAYS)?;
        if let Some(id) = delivery_id {
            let index = read.open_multimap_table(BY_DELIVERY)?;
            index
                .get(id)?
                .rev()
                .take(limit)
                .map(|key| {
                    let bytes = table.get(key?.value())?.context("invalid replay index")?;
                    Ok(serde_json::from_slice(bytes.value())?)
                })
                .collect()
        } else {
            table
                .iter()?
                .rev()
                .take(limit)
                .map(|entry| {
                    let (_, bytes) = entry?;
                    Ok(serde_json::from_slice(bytes.value())?)
                })
                .collect()
        }
    }

    /// An archive belongs to one GitHub instance and App, even after an auth change.
    pub fn bind_source(&self, app_id: &str, api_root: &str) -> Result<()> {
        let write = self.database.begin_write()?;
        {
            let mut source = write.open_table(SOURCE)?;
            for (key, value) in [("app", app_id), ("api", api_root.trim_end_matches('/'))] {
                if let Some(previous) = source.get(key)? {
                    ensure!(
                        previous.value() == value,
                        "archive belongs to another GitHub App or host; use a different --data-dir"
                    );
                }
                source.insert(key, value)?;
            }
        }
        write.commit()?;
        Ok(())
    }

    pub fn check_app(&self, app_id: &str) -> Result<()> {
        let read = self.database.begin_read()?;
        let source = read.open_table(SOURCE)?;
        let expected = source
            .get("app")?
            .context("archive has no App identity; sync before replay")?;
        ensure!(
            expected.value() == app_id,
            "configured webhook secret belongs to another GitHub App"
        );
        Ok(())
    }

    /// Write the immutable capture and its search metadata in the same transaction.
    pub fn save(&self, delivery: &Delivery) -> Result<bool> {
        let id = delivery.summary.id;
        let write = self.database.begin_write()?;
        {
            let mut records = write.open_table(DELIVERIES)?;
            let key = id.to_string();
            if records.get(key.as_str())?.is_some() {
                return Ok(false);
            }
            let bytes = serde_json::to_vec(delivery)?;
            let metadata = serde_json::to_vec(&delivery.metadata())?;
            records.insert(key.as_str(), bytes.as_slice())?;
            write
                .open_table(SUMMARIES)?
                .insert(id, metadata.as_slice())?;
        }
        write.commit().context("failed to commit delivery")?;
        Ok(true)
    }

    pub fn contains(&self, id: u64) -> Result<bool> {
        let read = self.database.begin_read()?;
        Ok(read.open_table(SUMMARIES)?.get(id)?.is_some())
    }

    pub fn require(&self, id: u64) -> Result<Delivery> {
        let read = self.database.begin_read()?;
        let table = read.open_table(DELIVERIES)?;
        let value = table
            .get(id.to_string().as_str())?
            .with_context(|| format!("delivery {id} is not saved locally; run `octolab sync`"))?;
        serde_json::from_slice(value.value()).context("stored delivery is invalid")
    }

    pub fn list_summaries(&self) -> Result<Vec<DeliverySummary>> {
        let read = self.database.begin_read()?;
        let table = read.open_table(SUMMARIES)?;
        let mut summaries: Vec<DeliverySummary> = Vec::new();
        for entry in table.iter()? {
            let (_, value) = entry?;
            summaries
                .push(serde_json::from_slice(value.value()).context("invalid delivery metadata")?);
        }
        summaries
            .sort_unstable_by(|a, b| b.delivered_at.cmp(&a.delivered_at).then(b.id.cmp(&a.id)));
        Ok(summaries)
    }

    pub fn record_replay(&self, row: &ReplayRecord) -> Result<()> {
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(REPLAYS)?;
            let id = table
                .last()?
                .map_or(Some(1), |(key, _)| key.value().checked_add(1))
                .context("replay history ID exhausted")?;
            let mut saved = row.clone();
            saved.id = id;
            let bytes = serde_json::to_vec(&saved)?;
            table.insert(id, bytes.as_slice())?;
            write
                .open_multimap_table(BY_DELIVERY)?
                .insert(row.delivery_id, id)?;
        }
        write.commit().context("failed to record replay attempt")?;
        Ok(())
    }

    pub fn replay_history(&self, delivery_id: Option<u64>) -> Result<Vec<ReplayRecord>> {
        self.replay_history_recent(delivery_id, usize::MAX)
    }
}

// Rebuild the index and strip replay data written by early builds once per upgrade.
fn migrate_replays(write: &redb::WriteTransaction) -> Result<()> {
    let mut history = write.open_table(REPLAYS)?;
    let mut index = write.open_multimap_table(BY_DELIVERY)?;
    if index.len()? == history.len()? {
        return Ok(());
    }
    for entry in history.iter()? {
        let (id, bytes) = entry?;
        let row: ReplayRecord = serde_json::from_slice(bytes.value())?;
        index.insert(row.delivery_id, id.value())?;
    }
    let ids = history
        .iter()?
        .map(|entry| entry.map(|(id, _)| id.value()).map_err(Into::into))
        .collect::<Result<Vec<_>>>()?;
    for id in ids {
        let safe = {
            let bytes = history.get(id)?.context("missing replay history row")?;
            let row: ReplayRecord = serde_json::from_slice(bytes.value())?;
            serde_json::to_vec(&row)?
        };
        history.insert(id, safe.as_slice())?;
    }
    Ok(())
}

pub fn default_database_path() -> Result<PathBuf> {
    let directories = directories::ProjectDirs::from("dev", "OctoLab", "OctoLab")
        .context("the operating system did not provide an application data directory")?;
    Ok(directories.data_local_dir().join("deliveries.redb"))
}

#[cfg(test)]
mod tests {
    use super::{REPLAYS, Store};
    use crate::model::{ReplayFailure, ReplayRecord, sample};
    use redb::{ReadableDatabase, ReadableTable};
    use serde_json::json;

    #[test]
    fn opening_an_archive_removes_legacy_replay_secrets() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("deliveries.redb");
        let legacy = br#"{"id":1,"delivery_id":77,"target":"http://bob:pw@127.0.0.1/hook?token=private","created_at":1,"status_code":500,"response_body":"private body","elapsed_ms":4,"invalid_signature":false,"error":"failed for private"}"#;
        let database = redb::Database::create(&path).unwrap();
        let write = database.begin_write().unwrap();
        write
            .open_table(REPLAYS)
            .unwrap()
            .insert(1, legacy.as_slice())
            .unwrap();
        write.commit().unwrap();
        drop(database);

        let store = Store::open(&path).unwrap();
        let history = store.replay_history(Some(77)).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].target, "http://127.0.0.1/hook");
        assert!(matches!(history[0].error, Some(ReplayFailure::Request)));
        assert!(!history[0].diagnostic().contains("private"));
        let read = store.database.begin_read().unwrap();
        let table = read.open_table(REPLAYS).unwrap();
        let bytes = table.get(1).unwrap().unwrap();
        let serialized = std::str::from_utf8(bytes.value()).unwrap();
        assert!(!serialized.contains("private"));
        assert!(!serialized.contains("bob:pw"));
        assert!(!serialized.contains("response_body"));
    }

    #[test]
    fn new_database_is_empty_and_first_sync_keeps_delivery_immutable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("deliveries.redb");
        {
            let store = Store::open(&path).unwrap();
            assert!(store.list_summaries().unwrap().is_empty());
            assert!(store.require(99).is_err());
            assert!(!store.contains(99).unwrap());
            store.bind_source("12", "https://api.github.com").unwrap();
            assert!(store.bind_source("13", "https://api.github.com").is_err());
            assert!(store.check_app("13").is_err());
            store.check_app("12").unwrap();
            assert!(
                store
                    .save(&sample(
                        77,
                        json!({"action": "opened", "repository": {"full_name": "Org/Repo"}})
                    ))
                    .unwrap()
            );
            assert!(
                !store
                    .save(&sample(77, json!({"action": "changed"})))
                    .unwrap()
            );
            assert_eq!(
                store.require(77).unwrap().request.payload["action"],
                "opened"
            );
        }
        let reopened = Store::open(path).unwrap();
        let rows = reopened.list_summaries().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(crate::model::matches_query(
            &rows[0].search_text(),
            "org/repo 200 opened"
        ));
        assert!(reopened.replay_history(None).unwrap().is_empty());
    }

    #[test]
    fn replay_history_is_persisted_newest_first_and_filtered_by_delivery() {
        use crate::replay::ReplayAttempt;
        use reqwest::StatusCode;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("deliveries.redb");
        {
            let store = Store::open(&path).unwrap();
            for (delivery_id, elapsed_ms) in [(7, 10), (8, 20), (7, 30)] {
                let attempt = ReplayAttempt {
                    status: Some(StatusCode::OK),
                    response_body: "receiver ok".into(),
                    elapsed_ms,
                    error: None,
                };
                let row = ReplayRecord::new(delivery_id, "http://127.0.0.1/hook", false, &attempt);
                store.record_replay(&row).unwrap();
            }
        }
        let store = Store::open(path).unwrap();
        let all = store.replay_history(None).unwrap();
        assert_eq!(all.iter().map(|row| row.id).collect::<Vec<_>>(), [3, 2, 1]);
        let filtered = store.replay_history_recent(Some(7), 1).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, 3);
        assert_eq!(filtered[0].elapsed_ms, 30);
        assert_eq!(store.replay_history(Some(7)).unwrap().len(), 2);
        assert!(store.replay_history_recent(None, 0).unwrap().is_empty());
        assert_eq!(store.replay_history_recent(Some(8), 1).unwrap()[0].id, 2);
    }
}

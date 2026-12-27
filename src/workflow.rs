use std::collections::HashSet;

use anyhow::{Context, Result, ensure};
use octolab_github::sign_app_jwt;

use crate::{credentials, github::GithubClient, storage::Store};

pub async fn sync(store: &Store, limit: u16, api_url: &str) -> Result<usize> {
    let app = credentials::load_app()?;
    let app_id = app.app_id.clone();
    let mut github = GithubClient::new(api_url, move || {
        sign_app_jwt(&app.app_id, &app.private_key_pem)
    })?;
    sync_pages(&mut github, store, limit, &app_id, api_url).await
}

async fn sync_pages(
    github: &mut GithubClient,
    store: &Store,
    limit: u16,
    app_id: &str,
    api_url: &str,
) -> Result<usize> {
    let mut cursor = None;
    let mut seen = HashSet::new();
    let mut saved = 0;
    loop {
        let (page, next) = github.list_deliveries(cursor.as_deref()).await?;
        if cursor.is_none() {
            store.bind_source(app_id, api_url)?;
        }
        for summary in page {
            saved += usize::from(capture(github, store, summary.id).await?);
            if saved >= usize::from(limit) {
                return Ok(saved);
            }
        }
        let Some(next) = next else { break };
        ensure!(
            seen.insert(next.clone()),
            "GitHub returned a repeated delivery cursor"
        );
        cursor = Some(next);
    }
    Ok(saved)
}

async fn capture(github: &mut GithubClient, store: &Store, id: u64) -> Result<bool> {
    if store.contains(id)? {
        return Ok(false);
    }
    let delivery = github
        .fetch_delivery(id)
        .await
        .with_context(|| format!("failed to fetch delivery {id}; rerun sync to resume"))?;
    ensure!(
        delivery.summary.id == id,
        "GitHub returned a different delivery for ID {id}"
    );
    store.save(&delivery)
}

#[cfg(test)]
mod tests;

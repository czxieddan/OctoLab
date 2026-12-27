use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use octolab_github::sign_app_jwt;
use zeroize::Zeroizing;

use crate::{
    compare, credentials, fixture,
    github::GithubClient,
    model::{DeliverySummary, ReplayRecord, matches_query},
    replay,
    storage::Store,
    workflow,
};

const DEFAULT_API_URL: &str = "https://api.github.com/";

#[derive(Parser)]
#[command(
    name = "octolab",
    version,
    about = "Local-first GitHub App webhook workbench"
)]
struct Cli {
    #[arg(
        long,
        global = true,
        env = "OCTOLAB_DATA_DIR",
        value_name = "DIRECTORY"
    )]
    data_dir: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        env = "OCTOLAB_GITHUB_API_URL",
        value_name = "URL"
    )]
    api_url: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the current user's GitHub App credentials.
    Auth(AuthArgs),
    /// Capture new deliveries, skipping IDs already in the archive.
    Sync {
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(1..=1000))]
        limit: u16,
    },
    /// Search local delivery summaries (all filter words must match).
    List {
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u16).range(1..=1000))]
        limit: u16,
        #[arg(long, default_value = "", value_name = "WORDS")]
        filter: String,
    },
    /// Print a saved delivery, including unredacted request and response data.
    Show { id: u64 },
    /// Compare the JSON structure of two saved payloads.
    Diff { left: u64, right: u64 },
    /// Export a redacted JSON payload or a test case.
    Fixture(FixtureArgs),
    /// Send signed payloads to a loopback receiver by default.
    Replay {
        #[arg(required = true, num_args = 1..)]
        ids: Vec<u64>,
        #[arg(long, value_name = "URL")]
        target: String,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=20))]
        repeat: u8,
        #[arg(long)]
        reverse_order: bool,
        #[arg(long)]
        invalid_signature: bool,
        #[arg(long)]
        allow_remote: bool,
    },
    /// Show replay metadata newest first, optionally for one delivery.
    History { id: Option<u64> },
    /// Open the desktop workbench (default).
    Open,
}

#[derive(Args)]
struct FixtureArgs {
    id: u64,
    #[arg(long, value_name = "FILE")]
    output: Option<PathBuf>,
    #[arg(long)]
    case: bool,
    #[arg(long, value_name = "JSON_POINTER")]
    redact: Vec<String>,
    /// Disable automatic field redaction, but still apply --redact.
    #[arg(long)]
    include_sensitive: bool,
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
struct AuthArgs {
    #[command(subcommand)]
    command: AuthCommand,
}

#[derive(Subcommand)]
enum AuthCommand {
    Set {
        #[arg(long)]
        app_id: String,
        #[arg(long, value_name = "PEM_FILE")]
        private_key_file: PathBuf,
        #[arg(long, value_name = "SECRET_FILE")]
        webhook_secret_file: Option<PathBuf>,
    },
    Status,
    Clear,
}

struct ReplayOptions {
    target: String,
    repeat: u8,
    invalid_signature: bool,
    allow_remote: bool,
}

pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    let database = database_path(cli.data_dir.as_deref())?;
    let api = cli.api_url.as_deref().unwrap_or(DEFAULT_API_URL);
    match cli.command.unwrap_or(Command::Open) {
        Command::Auth(args) => handle_auth(args.command, api),
        Command::Sync { limit } => handle_sync(&database, limit, api).await,
        Command::Replay {
            ids,
            target,
            repeat,
            reverse_order,
            invalid_signature,
            allow_remote,
        } => {
            let options = ReplayOptions {
                target,
                repeat,
                invalid_signature,
                allow_remote,
            };
            handle_replay(&database, ids, reverse_order, &options).await
        }
        local => handle_local(local, &database, api),
    }
}

fn handle_local(command: Command, path: &std::path::Path, api: &str) -> Result<()> {
    match command {
        Command::List { limit, filter } => handle_list(path, limit, &filter),
        Command::Show { id } => handle_show(path, id),
        Command::Diff { left, right } => handle_diff(path, left, right),
        Command::Fixture(args) => handle_fixture(path, args),
        Command::History { id } => handle_history(path, id),
        Command::Open => handle_open(path, api),
        _ => unreachable!("non-local commands are dispatched by run"),
    }
}

fn handle_auth(command: AuthCommand, api: &str) -> Result<()> {
    match command {
        AuthCommand::Set {
            app_id,
            private_key_file,
            webhook_secret_file,
        } => set_credentials(
            &app_id,
            &private_key_file,
            webhook_secret_file.as_deref(),
            api,
        ),
        AuthCommand::Status => print_auth_status(),
        AuthCommand::Clear => {
            credentials::clear()?;
            println!("GitHub App credentials cleared from the system keyring.");
            Ok(())
        }
    }
}

fn set_credentials(
    app_id: &str,
    key_file: &std::path::Path,
    secret_file: Option<&std::path::Path>,
    api: &str,
) -> Result<()> {
    let key = Zeroizing::new(
        std::fs::read(key_file)
            .with_context(|| format!("failed to read private key file {}", key_file.display()))?,
    );
    sign_app_jwt(app_id, &key)?;
    GithubClient::new(api, || Ok(String::new()))?;
    let secret = secret_file
        .map(std::fs::read_to_string)
        .transpose()
        .context("failed to read webhook secret file")?
        .map(|value| Zeroizing::new(value.trim_end_matches(['\r', '\n']).to_owned()));
    if secret.as_ref().is_some_and(|value| value.is_empty()) {
        bail!("webhook secret file is empty");
    }
    credentials::configure(app_id, &key, secret.as_deref().map(String::as_str))?;
    println!("GitHub App credentials stored in the system keyring.");
    Ok(())
}

fn print_auth_status() -> Result<()> {
    let (app, key, secret) = credentials::configured()?;
    println!("GitHub App ID: {}", configured_label(app));
    println!("Private key: {}", configured_label(key));
    println!("Webhook secret: {}", configured_label(secret));
    Ok(())
}

fn configured_label(configured: bool) -> &'static str {
    if configured {
        "configured"
    } else {
        "not configured"
    }
}

async fn handle_sync(path: &std::path::Path, limit: u16, api: &str) -> Result<()> {
    let store = Store::open(path)?;
    let count = workflow::sync(&store, limit, api).await?;
    println!("Captured {count} new deliveries locally.");
    Ok(())
}

fn handle_list(path: &std::path::Path, limit: u16, filter: &str) -> Result<()> {
    let rows = Store::open(path)?.list_summaries()?;
    println!(
        "{:>12}  {:<22}  {:<18}  {:<22}  {:<7}  {:<6}  REPOSITORY",
        "ID", "DELIVERED AT", "EVENT", "ACTION", "RESULT", "HTTP"
    );
    let mut shown = 0;
    let filter = filter.to_lowercase();
    for row in rows
        .iter()
        .filter(|row| matches_query(&row.search_text(), &filter))
    {
        if shown >= usize::from(limit) {
            break;
        }
        print_summary_row(row);
        shown += 1;
    }
    println!("{shown} deliveries shown.");
    Ok(())
}

fn print_summary_row(row: &DeliverySummary) {
    let action = row.action.as_deref().unwrap_or("-");
    let result = if row.successful() {
        "success"
    } else {
        "failed"
    };
    let code = row
        .status_code
        .map_or("-".to_owned(), |code| code.to_string());
    println!(
        "{:>12}  {:<22}  {:<18}  {:<22}  {:<7}  {:<6}  {}",
        row.id,
        row.delivered_at,
        row.event,
        action,
        result,
        code,
        row.repository.as_deref().unwrap_or("-")
    );
}

fn handle_show(path: &std::path::Path, id: u64) -> Result<()> {
    let delivery = Store::open(path)?.require(id)?;
    println!("{}", serde_json::to_string_pretty(&delivery)?);
    Ok(())
}

fn handle_diff(path: &std::path::Path, left: u64, right: u64) -> Result<()> {
    println!("{}", compare::describe(&Store::open(path)?, left, right)?);
    Ok(())
}

fn handle_fixture(path: &std::path::Path, args: FixtureArgs) -> Result<()> {
    let delivery = Store::open(path)?.require(args.id)?;
    let output = args
        .output
        .unwrap_or_else(|| fixture::default_path(args.id));
    fixture::export(
        &delivery,
        &output,
        args.force,
        args.case,
        &args.redact,
        args.include_sensitive,
    )?;
    println!("Fixture written atomically to {}", output.display());
    if !args.include_sensitive {
        println!("Sensitive-looking fields were redacted. Review before sharing the fixture.");
    }
    Ok(())
}

async fn handle_replay(
    path: &std::path::Path,
    mut ids: Vec<u64>,
    reverse_order: bool,
    options: &ReplayOptions,
) -> Result<()> {
    if reverse_order {
        ids.reverse();
    }
    let store = Store::open(path)?;
    let (app_id, secret) = credentials::load_webhook_secret()?;
    store.check_app(&app_id)?;
    let mut failures = Vec::new();
    for id in ids {
        if let Err(error) = replay_delivery(&store, id, &secret, options).await {
            eprintln!("delivery {id}: {error:#}");
            failures.push(id);
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        bail!("replay failed for deliveries: {failures:?}; see `octolab history`")
    }
}

async fn replay_delivery(
    store: &Store,
    id: u64,
    secret: &str,
    options: &ReplayOptions,
) -> Result<()> {
    let delivery = store.require(id)?;
    let attempts = replay::replay(
        &delivery,
        &options.target,
        secret,
        options.invalid_signature,
        options.repeat,
        options.allow_remote,
    )
    .await?;
    let mut failed = false;
    for (index, attempt) in attempts.into_iter().enumerate() {
        let record = ReplayRecord::new(id, &options.target, options.invalid_signature, &attempt);
        println!("Attempt {}: {}", index + 1, record.diagnostic());
        if !attempt.response_body.is_empty() {
            println!("  {:?}", attempt.response_body);
        }
        failed |= record.error.is_some();
        store.record_replay(&record)?;
    }
    if failed {
        bail!("one or more HTTP requests failed");
    }
    Ok(())
}

fn handle_history(path: &std::path::Path, id: Option<u64>) -> Result<()> {
    let rows = Store::open(path)?.replay_history(id)?;
    if rows.is_empty() {
        println!("No replay attempts recorded.");
        return Ok(());
    }
    for row in rows {
        println!("{} · {}", row.created_at, row.diagnostic());
    }
    Ok(())
}

fn handle_open(path: &std::path::Path, api: &str) -> Result<()> {
    #[cfg(feature = "desktop")]
    {
        let store = std::sync::Arc::new(Store::open(path)?);
        let deliveries = store.list_summaries()?;
        crate::ui::run(
            store,
            deliveries,
            api.to_owned(),
            tokio::runtime::Handle::current(),
        );
        Ok(())
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = (path, api);
        bail!("desktop UI is disabled; rebuild with the `desktop` feature")
    }
}

fn database_path(data_dir: Option<&std::path::Path>) -> Result<PathBuf> {
    if let Some(directory) = data_dir {
        Ok(directory.join("deliveries.redb"))
    } else {
        crate::storage::default_database_path()
    }
}

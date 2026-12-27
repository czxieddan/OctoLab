# OctoLab

A local-first workbench for developing and testing GitHub Apps and webhook integrations. OctoLab combines a Rust CLI with a GPUI desktop interface. Delivery payloads stay in a local redb database; credentials are stored in the operating system keyring.

## Requirements

- Rust stable (1.90 or newer)
- A GitHub App with permission to read app webhook deliveries
- A local webhook endpoint for replay tests

## Configure a GitHub App

Keep the downloaded private key and webhook secret outside the repository. Pass file paths so secret values are not placed in shell history:

```sh
cargo run -- auth set --app-id 123456 --private-key-file ./private-key.pem --webhook-secret-file ./webhook-secret.txt
cargo run -- auth status
```

## Capture and inspect deliveries

```sh
cargo run -- sync --limit 100
cargo run -- list
cargo run -- show 12345
cargo run -- diff 12345 12346
cargo run -- fixture 12345 --output tests/fixtures/issue-opened.json
```

`fixture` refuses to overwrite an existing file unless `--force` is supplied. The first run fetches delivery metadata and payloads from GitHub; subsequent inspection and comparison are local.

## Replay against a local endpoint

```sh
cargo run -- replay 12345 --target http://127.0.0.1:3000/webhooks/github
cargo run -- replay 12345 --target http://localhost:3000/webhooks/github --repeat 2
cargo run -- replay 12346 12345 --target http://127.0.0.1:3000/webhooks/github --invalid-signature
cargo run -- history
cargo run -- history 12345
```

Replay sends GitHub-compatible event headers and signs the exact outgoing JSON body with HMAC-SHA256. Targets are restricted to loopback names or addresses by default. `--allow-remote` explicitly opts out of that safeguard. `--repeat` resends the same delivery identifier; multiple IDs are sent in the supplied order, or reversed with `--reverse-order`.

Replay history is stored as redacted metadata and shown newest first. Each record keeps the sanitized target, status, timing, signature flag, and a classified error, but not the receiver response body or raw transport error text. The CLI prints a response body only for the current replay command. `history` and the desktop Replay history panel read the persisted metadata.

## Desktop interface

Run `cargo run` to open the GPUI desktop workbench. It filters the local delivery archive, shows payload, headers, response, compare, and Replay history panels, and provides local replay and fixture export actions. The default replay target is a loopback URL.

## Local data and enterprise API

OctoLab uses the platform's standard application data directory. Override it with `--data-dir` or `OCTOLAB_DATA_DIR`. GitHub Enterprise Server users can set `OCTOLAB_GITHUB_API_URL` to the API root, for example `https://github.example.com/api/v3/`.

## Workspace crates

`octolab-github` provides a reusable authenticated GitHub API client for GitHub.com and GitHub Enterprise Server, plus GitHub App RS256 JWT signing. It accepts caller-defined API endpoints and JSON types; OctoLab's webhook Delivery model is not part of the crate.

`octolab-jsd` provides deterministic JSON structure comparison. It reports added and removed paths and JSON type changes while ignoring scalar value changes, which differs from general JSON value-patch libraries.

## Development

```sh
cargo fmt-check
cargo check-all
cargo lint
cargo test-all
cargo run -- --help
```

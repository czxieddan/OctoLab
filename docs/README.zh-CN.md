# OctoLab

OctoLab 是面向 GitHub App 与 Webhook 集成开发的本地优先工作台，提供 Rust CLI 和 GPUI 桌面界面。Delivery Payload 保存在本机 redb 数据库中，凭证存入操作系统密钥库。

## 环境要求

- Rust stable 1.90 或更新版本
- 具有读取 App Webhook Delivery 权限的 GitHub App
- 用于 Replay 的本地 Webhook 接收端

## 配置 GitHub App

把下载的私钥和 Webhook Secret 放在仓库之外，通过文件路径传入，避免密钥出现在 Shell 历史中：

```sh
cargo run -- auth set --app-id 123456 --private-key-file ./private-key.pem --webhook-secret-file ./webhook-secret.txt
cargo run -- auth status
```

## 获取和查看 Delivery

```sh
cargo run -- sync --limit 100
cargo run -- list
cargo run -- show 12345
cargo run -- diff 12345 12346
cargo run -- fixture 12345 --output tests/fixtures/issue-opened.json
```

`fixture` 默认不会覆盖已有文件，确需覆盖时显式传入 `--force`。首次同步会从 GitHub 获取 Delivery 元数据和 Payload；之后的查看与对比都在本地完成。

## 重放到本地端点

```sh
cargo run -- replay 12345 --target http://127.0.0.1:3000/webhooks/github
cargo run -- replay 12345 --target http://localhost:3000/webhooks/github --repeat 2
cargo run -- replay 12346 12345 --target http://127.0.0.1:3000/webhooks/github --invalid-signature
cargo run -- history
cargo run -- history 12345
```

Replay 会发送 GitHub 兼容的事件请求头，并用 HMAC-SHA256 签署实际发出的 JSON Body。默认只允许回环地址；只有明确添加 `--allow-remote` 才会解除限制。`--repeat` 会重复发送同一个 Delivery 标识；多个 ID 按输入顺序发送，也可用 `--reverse-order` 反转。

Replay 历史以脱敏元数据持久化，并按最新记录优先显示。每条记录只保留已清理的目标地址、状态、耗时、签名标记和分类错误，不保存接收端响应正文或原始传输错误文本。CLI 只在当前 Replay 命令中打印响应正文；`history` 和桌面端的 Replay history 面板读取持久化元数据。

## 桌面界面

运行 `cargo run` 打开 GPUI 桌面工作台。界面可筛选本地 Delivery 归档，并提供 Payload、Headers、Response、Compare 和 Replay history 面板，以及本地 Replay 和 Fixture 导出操作。Replay 目标默认是回环地址。

## 本地数据与企业版 API

OctoLab 默认使用操作系统标准应用数据目录。可通过 `--data-dir` 或 `OCTOLAB_DATA_DIR` 指定目录。GitHub Enterprise Server 用户可将 `OCTOLAB_GITHUB_API_URL` 设为 API 根地址，例如 `https://github.example.com/api/v3/`。

## 工作区 crates

`octolab-github` 是可独立复用的 GitHub API 客户端，支持 GitHub.com、GitHub Enterprise Server、调用方自定义的 API endpoint 和 JSON 类型，以及 GitHub App RS256 JWT 签名。crate 不包含 OctoLab 的 Webhook Delivery 领域类型。

`octolab-jsd` 提供确定性的 JSON 结构比较，报告新增/删除路径和 JSON 类型变化，并忽略标量值变化；这与通用 JSON 值补丁库的用途不同。

## 开发

```sh
cargo fmt-check
cargo check-all
cargo lint
cargo test-all
cargo run -- --help
```

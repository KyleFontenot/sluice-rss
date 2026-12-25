//! `sluice`: the feed server binary.
//!
//! `sluice` (or `sluice serve`) runs the server. `sluice healthcheck` asks a
//! running server for `/healthz` and exits non-zero if it is unhealthy; the
//! container's health check uses it, since the image has no curl.
//!
//! `sluice user ...` and `sluice token ...` manage accounts against the same
//! database, e.g. `podman exec -it sluice /sluice user create kyle --admin`.

use std::io::{BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};
use sluice_api::AppState;
use sluice_core::Config;
use sluice_sources::Engine;
use sluice_store::Store;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "sluice", version, about = "Self-hosted feed server")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server (the default).
    Serve,
    /// Check a running server's /healthz and exit 0 if it is healthy.
    Healthcheck,
    /// Manage user accounts.
    #[command(subcommand)]
    User(UserCommand),
    /// Manage API tokens (for clients that take an API key).
    #[command(subcommand)]
    Token(TokenCommand),
}

#[derive(Subcommand)]
enum UserCommand {
    /// Create a user. The password is read from standard input.
    Create {
        username: String,
        #[arg(long)]
        admin: bool,
    },
    /// Set a user's password (read from standard input) and sign out all their devices.
    Password { username: String },
}

#[derive(Subcommand)]
enum TokenCommand {
    /// Create a token and print it once.
    Create { username: String, name: String },
    /// List a user's tokens.
    List { username: String },
    /// Revoke a token by id.
    Revoke { username: String, id: i64 },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => serve().await,
        Command::Healthcheck => healthcheck().await,
        Command::User(cmd) => user_command(cmd).await,
        Command::Token(cmd) => token_command(cmd).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("sluice: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn open_store(config: &Config) -> anyhow::Result<Store> {
    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("creating data directory {}", config.data_dir.display()))?;
    let db_path = config.database_path();
    Store::open(&db_path)
        .await
        .with_context(|| format!("opening database {}", db_path.display()))
}

async fn serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("SLUICE_LOG")
                .unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn,html5ever=error")),
        )
        .init();

    let config = Config::from_env()?;
    let store = open_store(&config).await?;
    tracing::info!(path = %config.database_path().display(), "database ready");

    if let Some((username, password)) = &config.bootstrap_admin
        && store.user_count().await? == 0
    {
        if password == "change-me" {
            anyhow::bail!(
                "SLUICE_ADMIN_PASSWORD is still the example placeholder: set a real password in sluice.env"
            );
        }
        create_user(&store, username, password, true).await?;
        tracing::info!(username, "created admin user from SLUICE_ADMIN_USERNAME");
    }
    if store.user_count().await? == 0 {
        tracing::warn!(
            "no users yet: set SLUICE_ADMIN_USERNAME and SLUICE_ADMIN_PASSWORD, or run `sluice user create <name> --admin`"
        );
    }

    let fetch_policy = sluice_net::FetchPolicy::from_env()?;
    if fetch_policy.allows_private_network() {
        tracing::warn!(
            "SLUICE_ALLOW_PRIVATE_FETCH is on: any account can make Sluice fetch addresses inside its own network"
        );
    }
    let (private_fetch, fetch_allowlist) = (
        fetch_policy.allows_private_network(),
        fetch_policy.has_allowlist(),
    );
    let ai = sluice_ai::Ai::new(store.clone(), config.ai.clone(), &fetch_policy);
    let engine = Engine::new(
        store,
        config.poll_interval_minutes,
        config.fetch_concurrency,
        fetch_policy,
    )?;
    // Discover polls its candidate pool while someone uses it; this turns
    // that network use off altogether.
    if std::env::var("SLUICE_DISCOVER_POLL")
        .is_ok_and(|v| matches!(v.trim(), "off" | "0" | "false"))
    {
        engine.set_discover_polling(false);
        tracing::info!("SLUICE_DISCOVER_POLL is off: Discover's pool isn't polled");
    }
    // Data providers (bring-your-own-key brokers) and copies of their media.
    engine.set_brokers(sluice_brokers::Registry::from_lookup(|k| {
        std::env::var(k).ok()
    }));
    let media_limits = sluice_sources::media::MediaLimits::from_lookup(|k| std::env::var(k).ok());
    match sluice_sources::media::MediaStore::new(config.data_dir.join("media"), media_limits) {
        Ok(media) => engine.set_media(media),
        Err(e) => {
            tracing::warn!(error = %e, "no media folder: data-provider posts keep their providers' (expiring) media addresses")
        }
    }
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    engine.set_story_ai(std::sync::Arc::new(sluice_ai::worldnews::StoryHelper(
        std::sync::Arc::clone(&ai),
    )));
    let scheduler = tokio::spawn(std::sync::Arc::clone(&engine).run(stop_rx.clone()));
    let ai_worker = tokio::spawn(std::sync::Arc::clone(&ai).run(stop_rx));

    let mut app = sluice_api::router(
        AppState::new(engine, ai, config.trust_proxy).with_base_url(config.base_url.clone()),
    );
    if let Some(dir) = &config.web_dir {
        if dir.join("index.html").is_file() {
            tracing::info!(dir = %dir.display(), "serving web app at /");
            app = sluice_api::with_web_app(app, dir);
        } else {
            tracing::warn!(
                dir = %dir.display(),
                "SLUICE_WEB_DIR has no index.html: not serving a web app"
            );
        }
    }
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("binding {}", config.listen))?;
    tracing::info!(
        version = sluice_core::VERSION,
        listen = %config.listen,
        base_url = config.base_url.as_deref().unwrap_or("(unset)"),
        trust_proxy = config.trust_proxy,
        ai_endpoint = config.ai.base_url.as_deref().unwrap_or("(per user)"),
        private_fetch,
        fetch_allowlist,
        "sluice listening"
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(10), scheduler).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), ai_worker).await;
    tracing::info!("shut down cleanly");
    Ok(())
}

async fn create_user(
    store: &Store,
    username: &str,
    password: &str,
    admin: bool,
) -> anyhow::Result<()> {
    let username = username.trim();
    anyhow::ensure!(!username.is_empty(), "username must not be empty");
    anyhow::ensure!(
        password.chars().count() >= 8,
        "password must be at least 8 characters"
    );
    let password = password.to_owned();
    let hash =
        tokio::task::spawn_blocking(move || sluice_core::auth::hash_password(&password)).await??;
    store.create_user(username, &hash, admin).await?;
    Ok(())
}

/// Reads a password from standard input (one line). Prompts when interactive;
/// note the input is not hidden.
fn read_password() -> anyhow::Result<String> {
    if std::io::stdin().is_terminal() {
        eprint!("Password (input is visible): ");
        std::io::stderr().flush()?;
    }
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

async fn user_command(cmd: UserCommand) -> anyhow::Result<()> {
    let store = open_store(&Config::from_env()?).await?;
    match cmd {
        UserCommand::Create { username, admin } => {
            create_user(&store, &username, &read_password()?, admin).await?;
            println!("Created user {username}.");
        }
        UserCommand::Password { username } => {
            let user = store
                .user_by_username(&username)
                .await?
                .with_context(|| format!("no user named {username}"))?;
            let password = read_password()?;
            anyhow::ensure!(
                password.chars().count() >= 8,
                "password must be at least 8 characters"
            );
            let hash =
                tokio::task::spawn_blocking(move || sluice_core::auth::hash_password(&password))
                    .await??;
            store.set_password_hash(user.id, &hash).await?;
            let revoked = store.revoke_all_tokens(user.id).await?;
            println!("Password changed; {revoked} device token(s) revoked.");
        }
    }
    Ok(())
}

async fn token_command(cmd: TokenCommand) -> anyhow::Result<()> {
    let store = open_store(&Config::from_env()?).await?;
    let find = |username: String| {
        let store = store.clone();
        async move {
            store
                .user_by_username(&username)
                .await?
                .with_context(|| format!("no user named {username}"))
        }
    };
    match cmd {
        TokenCommand::Create { username, name } => {
            let user = find(username).await?;
            let token = sluice_core::auth::new_token()?;
            store.create_token(user.id, &name, &token.hash).await?;
            println!("{}", token.plaintext);
            eprintln!("Store this token now; it can't be shown again.");
        }
        TokenCommand::List { username } => {
            let user = find(username).await?;
            for t in store.tokens(user.id).await? {
                println!(
                    "{}\t{}\tcreated {}\tlast used {}",
                    t.id,
                    t.name,
                    t.created_at,
                    t.last_used_at.as_deref().unwrap_or("never")
                );
            }
        }
        TokenCommand::Revoke { username, id } => {
            let user = find(username).await?;
            store.revoke_token(user.id, id).await?;
            println!("Revoked token {id}.");
        }
    }
    Ok(())
}

/// Resolves on Ctrl-C or SIGTERM (what `podman stop` sends).
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
    tracing::info!("shutdown requested");
}

/// Minimal HTTP/1.0 GET against the local server, so the image needs no curl.
async fn healthcheck() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let port = config.listen.port();
    let addr = if config.listen.ip().is_unspecified() {
        format!("127.0.0.1:{port}")
    } else {
        config.listen.to_string()
    };

    let response = tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(&addr).await?;
        stream
            .write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await?;
        anyhow::Ok(buf)
    })
    .await
    .context("timed out")?
    .with_context(|| format!("connecting to {addr}"))?;

    let text = String::from_utf8_lossy(&response);
    let status_line = text.lines().next().unwrap_or_default();
    anyhow::ensure!(
        status_line.split_whitespace().nth(1) == Some("200"),
        "unhealthy: {status_line}"
    );
    Ok(())
}

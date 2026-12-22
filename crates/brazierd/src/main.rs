#![cfg_attr(windows, windows_subsystem = "windows")]
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

use anyhow::Context;
use brazierd::{
    AppState, active_downloads::ActiveDownloads, api, builds, db::Database,
    download_queue::DownloadQueue, engine::Runtime,
};
use clap::Parser;
use tokio::sync::Mutex;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[derive(Debug, Parser)]
#[command(
    name = "brazierd",
    about = "Brazier local model and conversation daemon"
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST))]
    host: IpAddr,
    /// TCP port. Service mode defaults to 7614; the desktop-oriented default
    /// remains an ephemeral loopback port.
    #[arg(long)]
    port: Option<u16>,
    /// Run as a persistent daemon: retain a generated bearer credential and
    /// publish a stable, non-secret readiness descriptor.
    #[arg(long)]
    service: bool,
    /// Publish owner-only readiness for local desktop launchers.
    #[arg(long, conflicts_with = "service")]
    desktop: bool,
    /// Shut down when the launching desktop closes its private stdin pipe.
    #[arg(long, requires = "desktop", conflicts_with = "api_keys_stdin")]
    shutdown_on_stdin_close: bool,
    /// Override where service readiness metadata is written. It contains no
    /// credential and is owner-only on Unix.
    #[arg(long, requires = "service")]
    ready_file: Option<PathBuf>,
    /// Bearer credential accepted by the API. Repeatable: any listed key
    /// authenticates, so distinct clients can each be revoked independently.
    /// A single key is still the common case.
    #[arg(long, env = "BRAZIER_API_KEY")]
    api_key: Vec<String>,
    /// Read newline-delimited owner credentials from stdin. Desktop uses this
    /// protected pipe so full-power keys never appear in process arguments.
    #[arg(long, conflicts_with_all = ["api_key", "no_auth"])]
    api_keys_stdin: bool,
    /// Whether API requests may load a non-resident local model on demand.
    #[arg(long)]
    jit_loading: Option<bool>,
    #[arg(long, conflicts_with_all = ["api_key", "api_keys_stdin"])]
    no_auth: bool,
    /// Also accept plaintext HTTP from other devices on a non-loopback
    /// listener. Without it, other devices must use the daemon's self-signed
    /// HTTPS certificate. Authentication does not encrypt bearer credentials.
    #[arg(long)]
    allow_insecure_remote: bool,
    /// Do not announce this host on the local network. Devices then pair and
    /// reconnect by address only. A loopback-only daemon never announces.
    #[arg(
        long,
        env = "BRAZIER_NO_DISCOVERY",
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    no_discovery: bool,
    #[arg(long, env = "BRAZIER_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Human-readable name shown to paired clients and in remote execution
    /// context. The stable instance UUID remains tied to the data directory.
    #[arg(long, env = "BRAZIER_DAEMON_NAME")]
    daemon_name: Option<String>,
    /// Extra browser origin allowed to call the API. Repeatable, or
    /// comma-separated in `BRAZIER_ALLOWED_ORIGINS`. The packaged UI and the dev
    /// server are always allowed; a wildcard is not accepted.
    #[arg(long = "allowed-origin", env = "BRAZIER_ALLOWED_ORIGINS")]
    allowed_origins: Vec<String>,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Read or update shared desktop profiles over private stdin/stdout pipes.
    DesktopConnections,
    /// Invite another device to this running host and print a code to type there.
    Pair {
        /// What to call the device. It names itself when this is left out.
        #[arg(long, default_value = "")]
        name: String,
        /// Also let the device manage models, runtimes and settings.
        #[arg(long)]
        management: bool,
        /// Also let the device run Agent, which can act as this computer's user.
        #[arg(long)]
        agent: bool,
    },
    /// Validate or exercise a local engine package.
    Engine {
        #[command(subcommand)]
        action: EngineCommand,
    },
}

#[derive(Debug, clap::Subcommand)]
enum EngineCommand {
    /// Validate engine.json without launching or installing anything.
    Validate { directory: PathBuf },
    /// Load local weights in a throwaway registration and run a chat prompt.
    Run {
        directory: PathBuf,
        #[arg(long)]
        executable: Option<PathBuf>,
        #[arg(long)]
        engine_dir: Option<PathBuf>,
        #[arg(long)]
        native_executable: Option<PathBuf>,
        #[arg(long)]
        model: PathBuf,
        #[arg(long)]
        model_ref: String,
        #[arg(long, default_value = "Hello")]
        prompt: String,
    },
}

fn engine_command(action: EngineCommand) -> anyhow::Result<()> {
    use brazier_runtime::extensions::{self, InstallRequest, LocalModel, Manifest};
    use brazierd::engine::Engine;
    let directory = match &action {
        EngineCommand::Validate { directory } | EngineCommand::Run { directory, .. } => directory,
    };
    let manifest: Manifest = serde_json::from_slice(
        &std::fs::read(directory.join("engine.json")).context("read engine.json")?,
    )
    .context("decode engine.json")?;
    manifest.validate()?;
    let EngineCommand::Run {
        executable,
        engine_dir,
        native_executable,
        model,
        model_ref,
        prompt,
        ..
    } = action
    else {
        println!("{} {} is valid", manifest.id, manifest.version);
        return Ok(());
    };
    let data = tempfile::tempdir()?;
    let request = InstallRequest {
        manifest,
        executable: executable
            .map(std::path::absolute)
            .transpose()?
            .unwrap_or_default(),
        native_executable: native_executable.map(std::path::absolute).transpose()?,
        assets: Default::default(),
        engine_dir: engine_dir.map(std::path::absolute).transpose()?,
        models: vec![LocalModel {
            model_ref,
            path: model.canonicalize()?,
        }],
    };
    let plan = extensions::plan(data.path(), request.clone())?;
    brazier_runtime::runtime_process::contain_children()?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let package = extensions::confirm(data.path().into(), request, plan.plan_hash).await?;
        let id = package.descriptor(&package.request.models[0]).id;
        let runtime = Runtime::new(data.path().into(), reqwest::Client::new());
        let request = serde_json::from_value(
            serde_json::json!({"model":id,"messages":[{"role":"user","content":prompt}]}),
        )?;
        let result = runtime.generate(&request).await;
        runtime.shutdown().await;
        println!("{}", result?.text);
        Ok(())
    })
}

use brazier_protocol::desktop::default_data_dir;

fn validate_remote_transport(args: &Args) -> anyhow::Result<()> {
    anyhow::ensure!(
        !args.no_auth || args.host.is_loopback(),
        "--no-auth is only permitted on a loopback listener"
    );
    anyhow::ensure!(
        !args.desktop
            || args.host.is_unspecified()
            || matches!(args.host, IpAddr::V4(ip) if ip == Ipv4Addr::LOCALHOST)
            || args.host == IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        "--desktop needs a listener reachable at 127.0.0.1 or ::1"
    );
    Ok(())
}

fn resolve_api_keys(args: &Args, data_dir: &std::path::Path) -> anyhow::Result<Vec<String>> {
    if args.no_auth {
        return Ok(Vec::new());
    }
    if args.api_keys_stdin {
        use std::io::Read as _;
        let mut contents = String::new();
        std::io::stdin().read_to_string(&mut contents)?;
        return parse_stdin_api_keys(&contents);
    }
    if args.service && args.api_key.is_empty() {
        // With no deployment-supplied owner credentials, service mode keeps
        // one durable bootstrap key tied to this data directory.
        return Ok(vec![brazierd::service::service_api_key(data_dir, None)?]);
    }
    let mut keys = args.api_key.clone();
    if keys.is_empty() {
        keys.push(format!("brazier_{}", Uuid::new_v4().simple()));
    }
    Ok(keys)
}

fn parse_stdin_api_keys(contents: &str) -> anyhow::Result<Vec<String>> {
    let keys: Vec<_> = contents
        .lines()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect();
    anyhow::ensure!(!keys.is_empty(), "--api-keys-stdin received no credentials");
    Ok(keys)
}

fn main() -> anyhow::Result<()> {
    #[cfg(unix)]
    if let Some(result) = brazier_runtime::runtime_process::run_helper() {
        if let Err(error) = result {
            eprintln!("runtime launch failed: {error:#}");
            std::process::exit(brazier_runtime::runtime_process::LAUNCH_FAILED);
        }
        return Ok(());
    }
    #[cfg(windows)]
    if let Some(code) = brazier_agent::agent_sandbox::maybe_run_windows_helper() {
        std::process::exit(code);
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("brazierd=info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut args = Args::parse();
    if let Some(command) = args.command.take() {
        return match command {
            Command::Engine { action } => engine_command(action),
            Command::Pair {
                name,
                management,
                agent,
            } => {
                use brazierd::client_auth::ClientScope;
                let mut scopes = vec![ClientScope::Inference];
                scopes.extend(management.then_some(ClientScope::Management));
                scopes.extend(agent.then_some(ClientScope::Agent));
                let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
                tokio::runtime::Runtime::new()?.block_on(brazierd::pair_command::run(
                    &data_dir,
                    args.api_key.into_iter().next(),
                    brazierd::pair_command::Invite { name, scopes },
                ))
            }
            Command::DesktopConnections => {
                #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                {
                    brazierd::desktop_connections::command(
                        &args.data_dir.unwrap_or_else(default_data_dir),
                    )
                }
                #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
                {
                    anyhow::bail!("no OS credential store is supported on this platform")
                }
            }
        };
    }
    validate_remote_transport(&args)?;

    // Parsed before anything is opened: a typo in an origin should fail at the
    // command line, not after a database and a model cache are warm.
    let allowed_origins = api::parse_origins(&args.allowed_origins)?;
    if !args.allowed_origins.is_empty() {
        tracing::info!(
            origins = ?args.allowed_origins,
            "allowing extra browser origins to call the API"
        );
    }

    let data_dir = args.data_dir.clone().unwrap_or_else(default_data_dir);
    std::fs::create_dir_all(&data_dir).context("create data directory")?;
    let Some(data_lock) = brazierd::local_daemon::DataDirLock::try_acquire(&data_dir)? else {
        eprintln!(
            "Another brazierd already owns the data directory: {}",
            data_dir.display()
        );
        std::process::exit(brazierd::local_daemon::DATA_DIR_BUSY_EXIT_CODE);
    };
    brazier_runtime::runtime_process::contain_children()?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve(args, data_dir, allowed_origins, &data_lock))
}

async fn serve(
    args: Args,
    data_dir: PathBuf,
    allowed_origins: Vec<axum::http::HeaderValue>,
    data_lock: &brazierd::local_daemon::DataDirLock,
) -> anyhow::Result<()> {
    // Release lookups persist across restarts so Manage → Runtimes never waits
    // on GitHub just to show what is installed.
    brazierd::github_releases::set_cache_dir(data_dir.join("state"));
    let db = Database::open(&data_dir.join("brazier.sqlite")).await?;
    let identity = db.daemon_identity(args.daemon_name.as_deref()).await?;
    tracing::info!(
        instance_id = %identity.instance_id,
        display_name = %identity.display_name,
        "loaded daemon identity"
    );
    if let Some(jit_loading) = args.jit_loading {
        let mut settings = brazierd::runtime_settings::load(&data_dir);
        settings.jit_loading = jit_loading;
        brazierd::runtime_settings::save(&data_dir, &settings).await?;
    }
    // Downloads do not survive a restart, but their partial files do; transfers
    // that were mid-flight are put back in line once the queue is up.
    let interrupted_downloads = db.interrupt_running_download_jobs().await?;
    db.interrupt_running_agent_sessions().await?;
    let api_keys = resolve_api_keys(&args, &data_dir)?;
    let port = args.port.unwrap_or(if args.service {
        brazierd::service::DEFAULT_SERVICE_PORT
    } else {
        0
    });
    let (listen_address, certificate) = listener_identity(&args, port, &data_dir)?;
    let identity_damaged = !args.host.is_loopback() && certificate.is_none();
    let desktop_api_key =
        (args.desktop && !args.no_auth).then(|| format!("brazier_{}", Uuid::new_v4().simple()));
    // Local-control routes also require a loopback peer, so a LAN listener can
    // still hand this proof to the desktop that spawned it.
    let local_control_key = (!args.service || identity_damaged)
        .then(|| format!("brazier_local_{}", Uuid::new_v4().simple()));
    let http = reqwest::Client::builder()
        .user_agent(format!("brazier/{}", env!("CARGO_PKG_VERSION")))
        .build()?;
    let runtime = Runtime::new(data_dir.clone(), http.clone());
    runtime.attach_database(db.clone());
    let active_downloads = Arc::new(ActiveDownloads::new());
    let download_queue = DownloadQueue::spawn(
        http.clone(),
        data_dir.clone(),
        db.clone(),
        Arc::clone(&active_downloads),
        Arc::clone(&runtime),
    );
    for job_id in interrupted_downloads {
        if let Err(error) = download_queue.resume_job(&db, &job_id).await {
            tracing::warn!(%job_id, %error, "left interrupted download paused");
        }
    }
    // Generated media is stored without an attachment row. Its history says
    // whose it is, so record that before anyone can name the blob.
    for entry in brazierd::generation_log::list_all(&data_dir) {
        if let Err(error) = db.user(&entry.user_id).grant_blob(&entry.blob.sha256).await {
            tracing::warn!(%error, "could not record the owner of a generated blob");
        }
    }
    let computer_broker = brazierd::computer_exec::ComputerBroker::open_at(
        data_dir.join("computer_sessions.json"),
        identity.execution_location(),
    )
    .await?;
    let computer_preference = db
        .application_preference(brazierd::api::COMPUTER_PREFERENCE_KEY)
        .await?;
    let action_settle_delay_ms = computer_preference
        .as_ref()
        .and_then(|value| value["action_settle_delay_ms"].as_u64())
        .unwrap_or(brazierd::computer_exec::DEFAULT_ACTION_SETTLE_DELAY_MS);
    computer_broker.set_action_settle_delay_ms(action_settle_delay_ms);
    db.recover_agent_runs().await?;
    db.interrupt_running_automation_tasks().await?;
    let state = AppState {
        db,
        runtime: Arc::clone(&runtime),
        api_keys: api_keys.clone(),
        desktop_api_key: desktop_api_key.clone(),
        local_control_key: local_control_key.clone(),
        http,
        data_dir: data_dir.clone(),
        active_builds: Arc::new(builds::ActiveBuilds::new()),
        build_slots: Arc::new(tokio::sync::Semaphore::new(1)),
        active_downloads,
        download_queue,
        runtimes_cache: Arc::new(Mutex::new(None)),
        agent_broker: Arc::new(brazierd::agent_exec::AgentBroker::new()),
        agent_runs: Arc::default(),
        computer_broker: Arc::new(computer_broker),
        gpu_queue: Arc::default(),
        video_requests: Arc::default(),
        automations: Arc::default(),
        client_requests: Arc::default(),
        pairing_codes: Arc::default(),
        model_loads: Arc::default(),
    };
    api::recover_delegations(&state).await?;
    let pruning = state.db.clone();
    tokio::spawn(async move {
        match pruning.prune_completed_run_streams().await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "pruned finished agent stream fragments"),
            Err(error) => tracing::warn!(%error, "could not prune finished agent streams"),
        }
    });
    // Gated-model access is watched on a daemon timer (every five minutes, up
    // to twenty-four checks) rather than on the settings page poll, so a grant
    // is noticed even when nobody is looking at the queue.
    let hf_access_shutdown = Arc::new(tokio::sync::Notify::new());
    let hf_access_checker =
        brazierd::api::spawn_hf_access_checker(state.clone(), Arc::clone(&hf_access_shutdown));
    // Detached: it holds nothing of its own, so it simply ends with the process.
    brazierd::api::spawn_recommendation_setup_advancer(state.clone());
    let automations_scheduler = brazierd::automations::spawn_scheduler(state.clone());

    let listener = tokio::net::TcpListener::bind(listen_address)
        .await
        .context("bind daemon listener")?;
    let address = listener.local_addr()?;
    let address_url = format!("http://{address}");
    let desktop_address = if address.ip().is_unspecified() {
        let loopback = if address.is_ipv4() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        };
        format!("http://{}", SocketAddr::new(loopback, address.port()))
    } else {
        address_url.clone()
    };
    // Checked on every start, not only when serving HTTPS: the daemon may now
    // sit on loopback behind a proxy that still forwards the old credentials.
    if brazierd::tls::classical_remains(&data_dir) {
        let revoked = state.db.revoke_all_api_clients().await?;
        brazierd::tls::forget_classical(&data_dir)?;
        tracing::warn!(
            revoked,
            "the host certificate was replaced for post-quantum key exchange; paired devices must pair again"
        );
    }
    let tls_certificate_sha256 = certificate.as_ref().map(|value| value.sha256.clone());
    if let Some(sha256) = &tls_certificate_sha256 {
        tracing::info!(%sha256, "serving HTTPS to other devices");
    }
    let listener = brazierd::tls::DaemonListener::new(
        listener,
        certificate.map(|value| value.acceptor),
        args.allow_insecure_remote,
    )?;
    let service_ready = args.service.then(|| {
        args.ready_file
            .unwrap_or_else(|| brazierd::service::ready_path(&data_dir))
    });
    if let Some(ready_path) = service_ready.as_deref() {
        if identity_damaged {
            brazierd::service::publish_repair_endpoint(
                ready_path,
                &address_url,
                local_control_key
                    .as_deref()
                    .expect("proof for local repair"),
            )?;
        } else {
            brazierd::service::write_ready_descriptor(ready_path, &address_url)?;
        }
        tracing::info!(ready_file = %ready_path.display(), "wrote service readiness descriptor");
    }
    if let Some(sha256) = &tls_certificate_sha256 {
        state
            .pairing_codes
            .set_launch_listener(address.port(), sha256.clone());
    }
    let app = api::router_with_origins(state.clone(), allowed_origins);
    let mut tls_certificate_sha256 = tls_certificate_sha256;
    if (args.desktop || identity_damaged) && !args.no_auth {
        // Pairing opens HTTPS for other devices on demand, whichever app
        // launched this daemon, so neither app has to restart it.
        let primary = tls_certificate_sha256
            .clone()
            .map(|sha256| (address.port(), sha256));
        let mut controller = brazierd::remote_access::RemoteAccess::new(
            data_dir.clone(),
            app.clone(),
            primary,
            args.desktop.then(|| {
                data_lock.publisher(
                    &desktop_address,
                    desktop_api_key.as_deref(),
                    local_control_key.as_deref(),
                )
            }),
        );
        if identity_damaged {
            controller = controller.with_recovery_listener(
                SocketAddr::new(args.host, port),
                args.allow_insecure_remote,
                service_ready,
            );
        }
        let controller = brazierd::remote_access::install(controller);
        controller.restore(&state.db).await;
        tls_certificate_sha256 = controller.certificate().await;
    }
    if !args.no_discovery {
        // Detached: it holds nothing of its own, so it ends with the process.
        brazierd::pairing_codes::spawn_advertiser(state.clone());
    }
    if args.desktop {
        data_lock.publish(
            &desktop_address,
            desktop_api_key.as_deref(),
            local_control_key.as_deref(),
            tls_certificate_sha256.as_deref(),
        )?;
    }
    if args.service {
        // Service mode never emits the bearer to stdout: the readiness
        // descriptor on disk deliberately omits it, and the daemon's stdout is
        // often captured by a journal or pipe that should not see credentials.
        eprintln!(
            "BRAZIER_READY {}",
            serde_json::to_string(&serde_json::json!({
                "address": address_url,
                "tls_certificate_sha256": tls_certificate_sha256,
                "identity_damaged": identity_damaged
            }))?
        );
    } else {
        // The launcher reads its credential from the protected stdout pipe.
        println!(
            "BRAZIER_READY {}",
            serde_json::to_string(&serde_json::json!({
                "address": if args.desktop { &desktop_address } else { &address_url },
                "pid": std::process::id(),
                "api_key": if args.desktop { desktop_api_key.as_ref() } else { api_keys.first() },
                "local_control_key": local_control_key,
                "tls_certificate_sha256": tls_certificate_sha256,
                "identity_damaged": identity_damaged
            }))?
        );
    }
    tracing::info!(%address, data_dir = %data_dir.display(), "brazier daemon ready");
    let agent_runs = state.agent_runs.clone();
    let automations = state.automations.clone();
    let result = axum::serve(
        brazierd::tls::TrackedListener::new(listener),
        app.into_make_service_with_connect_info::<brazierd::tls::Connection>(),
    )
    .with_graceful_shutdown(shutdown_signal(
        runtime,
        agent_runs,
        automations,
        automations_scheduler,
        hf_access_shutdown,
        hf_access_checker,
        args.shutdown_on_stdin_close,
    ))
    .await;
    state.computer_broker.close_browsers().await;
    result.context("serve daemon")
}

fn listener_identity(
    args: &Args,
    port: u16,
    data_dir: &std::path::Path,
) -> anyhow::Result<(SocketAddr, Option<brazierd::tls::DaemonCertificate>)> {
    let address = SocketAddr::new(args.host, port);
    if args.host.is_loopback() {
        return Ok((address, None));
    }
    match brazierd::tls::load_or_create(data_dir) {
        Ok(certificate) => Ok((address, Some(certificate))),
        Err(error) if brazierd::tls::repair_available(data_dir) => {
            tracing::warn!(error = %format!("{error:#}"), "pairing TLS identity is damaged; serving only on loopback");
            let loopback = if args.host.is_ipv4() {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            } else {
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
            };
            Ok((SocketAddr::new(loopback, 0), None))
        }
        Err(error) => Err(error),
    }
}

async fn shutdown_signal(
    runtime: Arc<Runtime>,
    agent_runs: Arc<api::AgentRuns>,
    automations: Arc<brazierd::automations::AutomationsRuntime>,
    automations_scheduler: tokio::task::JoinHandle<()>,
    hf_access_shutdown: Arc<tokio::sync::Notify>,
    hf_access_checker: tokio::task::JoinHandle<()>,
    shutdown_on_stdin_close: bool,
) {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("install Ctrl+C handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install signal handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    let stdin_closed = async {
        if !shutdown_on_stdin_close {
            return std::future::pending::<()>().await;
        }
        let (closed, receiver) = tokio::sync::oneshot::channel();
        // A blocking stdin read must not keep the Tokio runtime alive if another signal wins.
        std::thread::spawn(move || {
            if std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink()).is_ok() {
                let _ = closed.send(());
            }
        });
        if receiver.await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
        () = stdin_closed => {},
    }
    #[cfg(unix)]
    {
        runtime.flush_prompt_cache().await;
        brazier_runtime::runtime_process::stop_children();
    }
    hf_access_shutdown.notify_one();
    hf_access_checker.abort();
    if let Err(error) = hf_access_checker.await
        && error.is_panic()
    {
        tracing::warn!(%error, "HF access checker task panicked during shutdown");
    }
    automations_scheduler.abort();
    automations.shutdown().await;
    agent_runs.shutdown().await;
    runtime.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_mode_has_a_stable_default_but_normal_launches_do_not() {
        let service = Args::try_parse_from(["brazierd", "--service"]).unwrap();
        assert!(service.service);
        assert_eq!(service.port, None);
        let normal = Args::try_parse_from(["brazierd"]).unwrap();
        assert!(!normal.service);
        assert_eq!(normal.port, None);
    }

    #[test]
    fn custom_ready_file_requires_service_mode() {
        assert!(Args::try_parse_from(["brazierd", "--ready-file", "/tmp/ready.json"]).is_err());
        let service =
            Args::try_parse_from(["brazierd", "--service", "--ready-file", "/tmp/ready.json"])
                .unwrap();
        assert_eq!(
            service.ready_file.unwrap(),
            PathBuf::from("/tmp/ready.json")
        );
    }

    #[test]
    fn non_loopback_listeners_are_allowed_because_they_serve_https() {
        let authenticated =
            Args::try_parse_from(["brazierd", "--host", "0.0.0.0", "--api-key", "secret"]).unwrap();
        assert!(validate_remote_transport(&authenticated).is_ok());

        let acknowledged = Args::try_parse_from([
            "brazierd",
            "--host",
            "0.0.0.0",
            "--api-key",
            "secret",
            "--allow-insecure-remote",
        ])
        .unwrap();
        assert!(validate_remote_transport(&acknowledged).is_ok());
    }

    #[test]
    fn loopback_plaintext_remains_the_safe_default() {
        let args = Args::try_parse_from(["brazierd"]).unwrap();
        assert!(validate_remote_transport(&args).is_ok());
    }

    #[tokio::test]
    async fn damaged_network_identity_falls_back_to_a_private_desktop_listener() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("tls")).unwrap();
        let key = dir.path().join("tls/daemon-key-v3.der");
        std::fs::write(&key, b"damaged").unwrap();
        let args = Args::try_parse_from([
            "brazierd",
            "--desktop",
            "--host",
            "0.0.0.0",
            "--allow-insecure-remote",
        ])
        .unwrap();
        let (address, certificate) = listener_identity(&args, 7614, dir.path()).unwrap();
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        assert!(listener.local_addr().unwrap().ip().is_loopback());
        assert_eq!(
            address.port(),
            0,
            "leave the configured port free for repair"
        );
        assert!(certificate.is_none());
        assert_eq!(std::fs::read(&key).unwrap(), b"damaged");
    }

    #[test]
    fn authentication_cannot_be_disabled_on_a_remote_listener() {
        let args = Args::try_parse_from([
            "brazierd",
            "--host",
            "0.0.0.0",
            "--no-auth",
            "--allow-insecure-remote",
        ])
        .unwrap();
        assert!(validate_remote_transport(&args).is_err());

        let loopback = Args::try_parse_from(["brazierd", "--no-auth"]).unwrap();
        assert!(validate_remote_transport(&loopback).is_ok());
    }

    #[test]
    fn service_preserves_every_explicit_owner_key() {
        let args = Args::try_parse_from([
            "brazierd",
            "--service",
            "--api-key",
            "owner-one",
            "--api-key",
            "owner-two",
        ])
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_api_keys(&args, dir.path()).unwrap(),
            vec!["owner-one", "owner-two"]
        );
        assert!(!brazierd::service::api_key_path(dir.path()).exists());
    }

    #[test]
    fn stdin_owner_keys_are_trimmed_and_never_mixed_with_argv_keys() {
        assert_eq!(
            parse_stdin_api_keys(" owner-one \n\nowner-two\r\n").unwrap(),
            vec!["owner-one", "owner-two"]
        );
        assert!(parse_stdin_api_keys(" \n").is_err());
        assert!(
            Args::try_parse_from([
                "brazierd",
                "--api-keys-stdin",
                "--api-key",
                "visible-secret"
            ])
            .is_err()
        );
    }
}

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::StatusCode,
    middleware::from_fn_with_state,
    routing::{delete, get, post},
};
use core_core::shard_manager::ShardManager;
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::{timeout::TimeoutLayer, trace::TraceLayer};

use core_auth::{AuthService, MIN_PASSWORD_LEN, SUPERUSER, UserDatabase, generate_password};
use core_index::{
    analyzer::text_analyzer::Analyzer,
    lsm::{LsmIndex, config::IndexRuntimeConfig},
};

use core_logs::logger;
use core_protocol::{errors::CorelamoError, format::Format};
use core_storage::binary_store::BinaryDocumentStore;
use slog::{debug, error, info, warn};
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{self, Seek, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{self, ExitCode},
    sync::{Arc, RwLock},
    time::Duration,
};

use tokio::{
    signal,
    sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, watch},
};

use crate::{
    database_helpers::{normalize_db_name, sweep_trash},
    database_manager::{Databases, DbSlot, SlotState},
    middleware::run_to_completion,
};

mod corelamo_settings;
mod database_helpers;
mod database_manager;
mod doc_parser;
mod handlers;
mod http_response;
mod middleware;
mod setup;
mod web_ui;
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// How long open HTTP connections get to finish after a shutdown signal before they are cut.
const HTTP_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the databases get to shut down. Writes are in the WAL before they are applied,
/// so giving up here loses no acknowledged write; it only means more WAL replay at start.
const DB_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the runtime waits for leftover blocking tasks (embedding, backups) at exit.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Exit code for a forced exit on a second shutdown signal (128 + SIGINT).
const FORCED_EXIT_CODE: i32 = 130;

/// Takes an exclusive OS lock on `<root>/corelamo.lock` for the life of the process, so a
/// second server on the same data cannot start
fn lock_root(root: &Path) -> io::Result<File> {
    std::fs::create_dir_all(root)?;
    let path = root.join("corelamo.lock");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            // the pid is only for the message; a failed read must not hide the real error
            let holder = std::fs::read_to_string(&path).unwrap_or_default();
            let holder = holder.trim();
            let holder = if holder.is_empty() { "unknown" } else { holder };
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!(
                    "{} is locked by another corelamo process (pid {holder}); stop it first",
                    path.display()
                ),
            ));
        }
        Err(TryLockError::Error(e)) => {
            return Err(io::Error::new(
                e.kind(),
                format!("locking {}: {e}", path.display()),
            ));
        }
    }
    file.set_len(0)?;
    file.rewind()?;
    write!(file, "{}", process::id())?;
    file.sync_all()?;
    Ok(file)
}
fn prompt_new_password() -> io::Result<String> {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--reset-password interactive needs a terminal; use random",
        ));
    }
    loop {
        let first = rpassword::prompt_password(format!("New password for '{SUPERUSER}': "))?;
        if first.chars().count() < MIN_PASSWORD_LEN {
            eprintln!("Too short: use at least {MIN_PASSWORD_LEN} characters.");
            continue;
        }
        let second = rpassword::prompt_password("Repeat it: ")?;
        if first == second {
            return Ok(first);
        }
        eprintln!("The passwords do not match, try again.");
    }
}
fn ask_to_set_password() -> io::Result<Option<String>> {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() {
        return Ok(None);
    }
    eprint!("Set your own password now? [y/N]: ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        return Ok(None);
    }
    prompt_new_password().map(Some)
}

fn print_password(password: &str) {
    eprintln!(
        "\n  user:     {SUPERUSER}\n  password: {password}\n  Shown once, keep it safe, the password cannot be recovered\n"
    );
}
/// First start only: prints the generated superuser password and, while someone is at the
/// terminal, offers to replace it with their own.
#[allow(
    clippy::print_stderr,
    reason = "interactive first-start prompt on the terminal"
)]
async fn announce_superuser(auth: &mut AuthService, password: &str, log: &slog::Logger) {
    eprintln!("\n Initial start: superuser created.");
    print_password(password);
    warn!(log, "created the superuser with a generated password (printed on stderr)";
        "user" => SUPERUSER);
    // first start only: offer to replace it while someone is at the terminal
    match tokio::task::spawn_blocking(ask_to_set_password).await {
        Ok(Ok(Some(own))) => match auth.set_initial_password(&own) {
            Ok(()) => {
                eprintln!("Your password for '{SUPERUSER}' has been set.");
                info!(log, "superuser password set at first start"; "user" => SUPERUSER);
            }
            Err(e) => eprintln!("error: {e}; the printed password stays valid"),
        },
        Ok(Ok(None)) => eprintln!("Keeping the generated password shown above."),
        Ok(Err(e)) => eprintln!("error: {e}; the printed password stays valid"),
        Err(e) => eprintln!("error: password prompt failed: {e}; the printed password stays valid"),
    }
}
fn open_users(root_path: &Path) -> io::Result<UserDatabase<BinaryDocumentStore>> {
    let users_directory = root_path.join("users");
    std::fs::create_dir_all(&users_directory)?;
    // 10 MB cache for users
    let store = BinaryDocumentStore::open(&users_directory.join("documents"), 10)?;
    let index = LsmIndex::new(IndexRuntimeConfig::default().flush_threshold);
    UserDatabase::new(store, index, Analyzer::default())
}

/// `--reset-password`: the way back in when nobody can log in as an admin.
#[allow(
    clippy::print_stderr,
    reason = "the operator reads the result on the terminal"
)]
fn reset_superuser_password(root_path: &Path, mode: &str, log: &slog::Logger) -> io::Result<()> {
    let password = if mode == "interactive" {
        prompt_new_password()?
    } else {
        generate_password().map_err(|error| io::Error::other(error.to_string()))?
    };
    let (mut auth, _) = AuthService::bootstrap(open_users(root_path)?)
        .map_err(|error| io::Error::other(error.to_string()))?;
    auth.set_initial_password(&password)
        .map_err(|error| io::Error::other(error.to_string()))?;

    if mode == "interactive" {
        eprintln!("Password for '{SUPERUSER}' updated.");
    } else {
        print_password(&password);
    }
    warn!(log, "superuser password reset from the command line"; "user" => SUPERUSER);
    Ok(())
}
#[derive(Clone)]
pub struct AppState {
    pub(crate) databases: Arc<Databases>,
    pub default_format: Format,
    pub default_pretty: bool,
    pub auth: Arc<RwLock<AuthService>>,
}

impl AppState {
    //all others
    pub async fn db_read(
        &self,
        db_name: &str,
    ) -> Result<(Arc<ShardManager>, OwnedRwLockReadGuard<()>), CorelamoError> {
        let slot = self.databases.get(db_name)?;
        let gate = slot.read().await;
        Ok((slot.manager()?, gate))
    }

    //for if/how documents are inserted start, stop, restart, clear, reindex, abort-reindex, set-policy, set-config, set-dictionary, reset-dictionary, restore
    pub async fn db_write(
        &self,
        db_name: &str,
    ) -> Result<(Arc<ShardManager>, OwnedRwLockWriteGuard<()>), CorelamoError> {
        let slot = self.databases.get(db_name)?;
        // waiting for the lock would also hold up every new search until the backup ends
        if slot.manager()?.backup_running() {
            return Err(CorelamoError::Busy(format!(
                "a backup of '{db_name}' is running; try again when it has finished"
            )));
        }
        let gate = slot.write().await;
        Ok((slot.manager()?, gate))
    }
}

/// Waits for `kind`. When its handler cannot be installed this logs why and never completes, so
/// the other signals still shut the server down.
#[cfg(unix)]
async fn unix_signal(kind: signal::unix::SignalKind, name: &str, log: &slog::Logger) {
    match signal::unix::signal(kind) {
        Ok(mut stream) => {
            stream.recv().await;
        }
        Err(e) => {
            warn!(log, "signal handler not installed"; "signal" => name, "error" => %e);
            std::future::pending::<()>().await;
        }
    }
}
//TODO: maybe check if there are more possible signals
async fn shutdown_signal() {
    let log = slog_scope::logger();
    let ctrl_c = async {
        if let Err(e) = signal::ctrl_c().await {
            warn!(log, "Ctrl+C handler not installed"; "error" => %e);
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = unix_signal(signal::unix::SignalKind::terminate(), "SIGTERM", &log);
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    #[cfg(unix)]
    let hangup = unix_signal(signal::unix::SignalKind::hangup(), "SIGHUP", &log);
    #[cfg(not(unix))]
    let hangup = std::future::pending::<()>();

    #[cfg(unix)]
    let quit = unix_signal(signal::unix::SignalKind::quit(), "SIGQUIT", &log);
    #[cfg(not(unix))]
    let quit = std::future::pending::<()>();

    let reason = tokio::select! {
        () = ctrl_c => "SIGINT (Ctrl+C)",
        () = terminate => "SIGTERM",
        () = hangup => "SIGHUP",
        () = quit => "SIGQUIT",
    };

    warn!(log, "Shutting down gracefully..."; "shutdown_signal" => %reason);
}

/// Raises this process's open-file limit (`ulimit -n`) as far as the system allows. macOS starts
/// processes at 256, far too few for a database: index segments, WALs, backups and document
/// reads all hold files. Returns the limit in force afterwards.
#[cfg(unix)]
fn raise_open_file_limit() -> io::Result<u64> {
    let mut limits = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit only writes into the struct it is given, which lives on this stack
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limits) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // macOS refuses a soft limit above kern.maxfilesperproc even when the hard limit is
    // "unlimited", so try the hard limit first, then smaller common values
    for wanted_limit in [limits.rlim_max, 1_048_576, 65_536, 10_240] {
        if wanted_limit <= limits.rlim_cur || wanted_limit > limits.rlim_max {
            continue;
        }
        let raised = libc::rlimit {
            rlim_cur: wanted_limit,
            rlim_max: limits.rlim_max,
        };
        // SAFETY: setrlimit only reads the struct it is given
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const raised) } == 0 {
            return Ok(wanted_limit);
        }
    }
    Ok(limits.rlim_cur)
}

#[cfg(not(unix))]
fn raise_open_file_limit() -> std::io::Result<u64> {
    Ok(0)
}

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fatal(&e),
    };
    let result = runtime.block_on(run());
    // dropping the runtime would wait without limit for every spawn_blocking task still
    // running (model load, embedding, backup), which kept the process alive after shutdown
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fatal(&e),
    }
}

/// The one place the process reports a fatal error itself: before the logger exists, stderr is
/// all there is, and after it the operator still sees why the server did not start.
#[allow(clippy::print_stderr, reason = "fatal errors go to the terminal")]
fn fatal(e: &io::Error) -> ExitCode {
    eprintln!("error: {e}");
    ExitCode::FAILURE
}

/// A second shutdown signal: exit at once, without waiting for databases or connections.
#[allow(
    clippy::exit,
    reason = "the operator asked twice; skipping the orderly shutdown is the point"
)]
fn force_exit() -> ! {
    process::exit(FORCED_EXIT_CODE)
}

async fn run() -> io::Result<()> {
    //logging izmantojot slog lib
    let cli_overrides = corelamo_settings::parse_args()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let after_setup = setup::run_if_needed(&cli_overrides)?;
    if matches!(after_setup, setup::AfterSetup::Exit) {
        return Ok(());
    }
    let settings = corelamo_settings::load_or_init_settings(&cli_overrides)?;
    corelamo_settings::validate_settings(&settings)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    corelamo_settings::remember_running_settings(&settings, &cli_overrides)
        .map_err(io::Error::other)?;
    let root_path = PathBuf::from(corelamo_settings::get(&settings, "root-path"));
    let (log, _guard) = logger::program_logger(&root_path);
    let _slog_guard = slog_scope::set_global_logger(log.clone());
    info!(log, "Riets activated");
    match raise_open_file_limit() {
        Ok(open_file_limit) => info!(log, "open file limit"; "limit" => open_file_limit),
        Err(e) => warn!(log, "could not raise the open file limit"; "error" => %e),
    }

    //held until the process exits; must be taken before any database file is touched
    let _root_lock = lock_root(&root_path).inspect_err(|e| {
        error!(log, "cannot start: data directory is in use"; "error" => %e);
    })?;
    if let Some(mode) = cli_overrides.get("reset-password") {
        return reset_superuser_password(&root_path, mode, &log);
    }

    let name = corelamo_settings::get(&settings, "name");
    let host = corelamo_settings::get(&settings, "host");
    let port = corelamo_settings::get(&settings, "port");
    let max_payload_size = corelamo_settings::get_usize(&settings, "max_payload_size");
    let max_request_timeout = corelamo_settings::get_usize(&settings, "max_request_timeout");
    let default_format_str = corelamo_settings::get(&settings, "format");
    let default_pretty = corelamo_settings::get_bool(&settings, "pretty");
    let enable_auth = corelamo_settings::get(&settings, "auth") != "false";
    info!(log, "auth setting resolved";"info" => %enable_auth);
    let default_format = Format::JSON;
    // Format::try_from(default_format_str.as_str()).unwrap_or_else(|e| {
    //     eprintln!("error: invalid 'format' in config/cli: {e}");
    //     process::exit(1);
    // });

    info!(log,
        "Server configuration";
        "root"=>%&root_path.display(),
        "name" =>%name,
        "host" =>%host,
        "port"=>%port,
        "default_format" =>%default_format_str
    );

    let databases_dir = root_path.join("databases");
    info!(log, "databases_dir:";"databases_dir" => %databases_dir.display());

    corelamo_settings::init_synonyms(&settings).map_err(|e| {
        error!(log, "error loading the synonym dictionary"; "error" => %e);
        io::Error::other(e)
    })?;
    corelamo_settings::init_models(&settings).map_err(|e| {
        error!(log, "error setting up embedding models"; "error" => %e);
        io::Error::other(e)
    })?;

    //clear all directories that somehow didnt get deleted before restart
    sweep_trash(&databases_dir);

    let loaded_databases = database_helpers::load_saved_shard_managers(&databases_dir)
        .inspect_err(|e| {
            error!(log, "error loading databases"; "error" => %e);
        })?;

    info!(log, "loaded databases";
    "live" => loaded_databases.live.len(),
    "needs_repair" => loaded_databases.needs_repair.len());

    let databases_registry = Databases::new(databases_dir.clone());

    for (database_name, manager) in loaded_databases.live {
        let database_name = normalize_db_name(&database_name);
        let database_directory = manager.root().to_path_buf();
        let manager = Arc::new(manager);
        manager.start_backup_scheduler();
        let slot = DbSlot::live(database_name.clone(), database_directory, manager);
        if let Err(e) = databases_registry.insert(Arc::new(slot)) {
            error!(log, "database not registered at boot"; "db" => %database_name, "error" => %e);
        }
    }

    for (database_name, database_directory, load_error) in loaded_databases.needs_repair {
        let database_name = normalize_db_name(&database_name);
        warn!(log, "database needs repair"; "db" => %database_name, "error" => %load_error);
        let slot = DbSlot::needs_repair(database_name.clone(), database_directory, load_error);
        if let Err(e) = databases_registry.insert(Arc::new(slot)) {
            error!(log, "database not registered at boot"; "db" => %database_name, "error" => %e);
        }
    }
    for (folder, reason) in &loaded_databases.not_loaded {
        error!(log, "database folder not loaded"; "folder" => %folder.display(), "reason" => %reason);
    }
    let user_db = open_users(&root_path)?;
    let auth = match AuthService::bootstrap(user_db) {
        Ok((mut auth, created)) => {
            if let Some(password) = created {
                announce_superuser(&mut auth, &password, &log).await;
            }
            Arc::new(RwLock::new(auth))
        }
        Err(e) => {
            error!(log, "cannot start: user bootstrap failed"; "error" => %e);
            return Err(io::Error::other(e.to_string()));
        }
    };

    let state = AppState {
        databases: Arc::new(databases_registry),
        default_pretty,
        default_format,
        auth,
    };

    //this clone is ok since it just += 1 for Arc
    let state_for_shutdown = state.clone();
    let trusted_proxies = corelamo_settings::trusted_proxies(&settings)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    //login
    let public_routes = Router::new()
        .route("/api/login", post(handlers::login_handler))
        // anyone can reach these without an account, and a login is only a name and a password
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(from_fn_with_state(
            middleware::LoginLimits {
                limiter: middleware::new_login_limiter(),
                trusted_proxies: Arc::new(trusted_proxies),
            },
            middleware::login_rate_limit_middleware,
        ));
    //pec login
    let write_routes = Router::new()
        .route(
            "/api/databases/{db_name}/insert",
            post(handlers::insert_handler),
        )
        .route(
            "/api/databases/{db_name}/replace",
            post(handlers::replace_document_handler),
        )
        .route(
            "/api/databases/{db_name}/partial-replace",
            post(handlers::partial_replace_handler),
        )
        .route(
            "/api/databases/{db_name}/upsert",
            post(handlers::upsert_document_handler),
        )
        .route(
            "/api/databases/{db_name}/delete",
            delete(handlers::delete_document_handler),
        )
        .route(
            "/api/databases/{db_name}/set-dictionary",
            post(handlers::set_dictionary_handler),
        )
        .route(
            "/api/databases/{db_name}/reload-dictionary",
            post(handlers::reset_dictionary_handler),
        )
        .route(
            "/api/databases/{db_name}/set-config",
            post(handlers::set_config_handler),
        )
        .route(
            "/api/databases/{db_name}/clear-logs",
            delete(handlers::clear_logs_handler),
        )
        // .route("/api/databases/[db_name}/cleanup", post(handlers::cleanup_handler))
        .route(
            "/api/databases/{db_name}/create-database",
            post(handlers::create_database_handler),
        )
        .route(
            "/api/databases/{db_name}/clear-database",
            delete(handlers::clear_database_handler),
        )
        .route(
            "/api/databases/{db_name}/delete-database",
            delete(handlers::delete_database_handler),
        )
        .route(
            "/api/databases/{db_name}/rename-database",
            post(handlers::rename_database_handler),
        )
        .route(
            "/api/databases/{db_name}/start-database",
            post(handlers::start_database_handler),
        )
        .route(
            "/api/databases/{db_name}/stop-database",
            post(handlers::stop_database_handler),
        )
        .route(
            "/api/databases/{db_name}/reindex",
            post(handlers::reindex_handler),
        )
        .route(
            "/api/databases/{db_name}/reindex/abort",
            post(handlers::abort_reindex_handler),
        )
        .route(
            "/api/databases/{db_name}/repair-database",
            post(handlers::repair_database_handler),
        )
        .route(
            "/api/databases/{db_name}/graph/link",
            post(handlers::link_handler),
        )
        .route(
            "/api/databases/{db_name}/graph/unlink",
            post(handlers::unlink_handler),
        )
        .route(
            "/api/databases/{db_name}/restart-database",
            post(handlers::restart_database_handler),
        )
        .route(
            "/api/databases/{db_name}/restore-backup/{backup_id}",
            post(handlers::backup_restore_handler),
        )
        .route(
            "/api/databases/{db_name}/set-policy",
            post(handlers::set_policy_handler),
        )
        .route(
            "/api/databases/{db_name}/graph/verify",
            post(handlers::graph_verify_handler),
        )
        .route(
            "/api/databases/{db_name}/delete-backup/{backup_id}",
            delete(handlers::backup_delete_handler),
        )
        .layer(axum::middleware::from_fn(run_to_completion));
    //god forbid someone breaks this

    let protected_routes = Router::new()
        .route(
            "/api/databases/{db_name}/search",
            post(handlers::search_handler),
        )
        .route(
            "/api/databases/{db_name}/lookup",
            post(handlers::lookup_handler),
        )
        .route(
            "/api/databases/{db_name}/retrieve",
            post(handlers::retrieve_handler),
        )
        .route(
            "/api/databases/{db_name}/analyze",
            post(handlers::analyze_handler),
        )
        .route(
            "/api/databases/{db_name}/did-you-mean",
            post(handlers::did_you_mean_handler),
        )
        .route(
            "/api/databases/{db_name}/get-logs",
            get(handlers::get_logs_handler),
        )
        .route("/api/list-databases", get(handlers::list_databases_handler))
        .route("/api/list-models", get(handlers::list_models_handler))
        .route(
            "/api/settings",
            get(handlers::get_server_settings_handler).post(handlers::set_server_settings_handler),
        )
        .route(
            "/api/databases/{db_name}/status",
            get(handlers::stats_handler),
        )
        .route(
            "/api/databases/{db_name}/get-policy",
            get(handlers::get_policy_handler),
        )
        .route(
            "/api/databases/{db_name}/info-words",
            post(handlers::info_words_handler),
        )
        .route("/api/users", post(handlers::create_user_handler))
        .route(
            "/api/users/{username}",
            delete(handlers::delete_user_handler),
        )
        .route("/api/logout", post(handlers::logout_handler))
        .route("/api/users/list-users", get(handlers::list_users_handler))
        .route(
            "/api/users/{username}/password",
            post(handlers::update_user_password_handler),
        )
        .route(
            "/api/users/{username}/roles",
            post(handlers::update_user_roles_handler),
        )
        .route(
            "/api/databases/{db_name}/get-config",
            get(handlers::get_config_handler),
        )
        .route(
            "/api/databases/{db_name}/dictionary",
            get(handlers::get_dictionary_handler),
        )
        .route(
            "/api/databases/{db_name}/all-fields",
            get(handlers::get_all_fields_handler),
        )
        .route(
            "/api/databases/{db_name}/backup",
            post(handlers::backup_handler),
        )
        .route(
            "/api/databases/{db_name}/backup/incremental",
            post(handlers::backup_incremental_handler),
        )
        .route(
            "/api/databases/{db_name}/list-backups",
            get(handlers::list_backups_handler),
        )
        .route("/api/timings", post(handlers::timings_handler))
        .route("/api/metrics", get(handlers::prometheus_metrics_handler))
        .route(
            "/api/databases/{db_name}/disk-usage",
            get(handlers::disk_usage_handler),
        )
        .route(
            "/api/databases/{db_name}/aggregate",
            post(handlers::aggregate_handler),
        )
        .route(
            "/api/databases/{db_name}/graph/edges",
            post(handlers::graph_edges_handler),
        )
        .route(
            "/api/databases/{db_name}/graph/traverse",
            post(handlers::graph_traverse_handler),
        )
        .route(
            "/api/databases/{db_name}/graph/shortest_path",
            post(handlers::graph_shortest_path_handler),
        )
        .route(
            "/api/databases/{db_name}/check-database",
            get(handlers::check_database_handler),
        )
        .merge(write_routes);

    let protected_routes = if enable_auth {
        protected_routes.layer(from_fn_with_state(
            state.clone(),
            middleware::auth_middleware,
        ))
    } else {
        warn!(log, "AUTH DISABLED — You're on your own!");

        protected_routes.layer(axum::middleware::from_fn(
            middleware::disabled_auth_middleware,
        ))
    };
    //TODO: HTTTPS + tas CorsLayer vajag uztaisit more secure jo Allow-Origin: * is a big no-no
    let mut routes = Router::new().merge(public_routes).merge(protected_routes);
    if corelamo_settings::get_bool(&settings, "web-interface") {
        routes = routes.fallback(web_ui::serve);
    }
    let app = routes
        .layer(RequestDecompressionLayer::new())
        .fallback(web_ui::serve)
        .layer(RequestDecompressionLayer::new())
        .layer(DefaultBodyLimit::max(
            max_payload_size.saturating_mul(1024 * 1024),
        ))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(u64::try_from(max_request_timeout).unwrap_or(u64::MAX)),
        ))
        //to and from gzip n shit
        // .layer(CompressionLayer::new())
        ////////////////////////////
        .layer(from_fn_with_state(
            state.clone(),
            middleware::request_context_middleware,
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let addr = format!("{host}:{port}");
    let port_number: u16 = port.parse().map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid port '{port}': {error}"),
        )
    })?;
    debug!(log,"starting http server on";"address"=>%addr);
    let listener = tokio::net::TcpListener::bind((host.as_str(), port_number))
        .await
        .map_err(|error| {
            io::Error::new(error.kind(), format!("cannot listen on {addr}: {error}"))
        })?;
    if matches!(after_setup, setup::AfterSetup::StartServerAndOpenInterface) {
        setup::open_interface(&host, &port);
    }
    // first signal: graceful shutdown; a second signal: exit at once
    let (stop_tx, stop_rx) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        // fails only when nothing is listening any more, which is fine at shutdown
        let _unheard = stop_tx.send(true);
        shutdown_signal().await;
        error!(
            slog_scope::logger(),
            "second shutdown signal, exiting without waiting"
        );
        force_exit();
    });

    let mut graceful_rx = stop_rx.clone();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        drop(graceful_rx.wait_for(|stop| *stop).await);
    })
    .into_future();
    tokio::pin!(server);

    // graceful shutdown alone waits for every open connection, so one idle keep-alive client
    // kept the process alive forever; after the drain timeout the remaining ones are cut
    let mut deadline_rx = stop_rx;
    tokio::select! {
        served_server = &mut server => served_server?,
        () = async {
            drop(deadline_rx.wait_for(|stop| *stop).await);
            tokio::time::sleep(HTTP_DRAIN_TIMEOUT).await;
        } => {
            warn!(log, "connections still open after the drain timeout, closing them";
                "timeout_secs" => HTTP_DRAIN_TIMEOUT.as_secs());
        }
    }

    //something or someone killed our beloved programm
    info!(log, "Server stopped, shutting down databases..");

    // ShardManager::shutdown blocks (it waits for shard threads); run it off the runtime
    // threads and stop waiting after a limit, so a stuck shard cannot keep the process alive
    let shutdown_log = log.clone();
    let shutdown_databases = Arc::clone(&state_for_shutdown.databases);
    let shutdown = tokio::task::spawn_blocking(move || {
        for slot in shutdown_databases.list() {
            let Ok(manager) = slot.manager() else {
                if slot.state() == SlotState::NeedsRepair {
                    info!(shutdown_log, "database needs repair, nothing to shut down"; "db" => %slot.0);
                } else {
                    info!(shutdown_log, "skipping transient database at shutdown"; "db" => %slot.0);
                }
                continue;
            };
            info!(shutdown_log, "shutting down database ..."; "database" => %slot.0);
            if let Err(e) = manager.shutdown() {
                error!(shutdown_log, "error shutting down database";
                "db" => %slot.0, "error" => %e);
            }
        }
    });
    match tokio::time::timeout(DB_SHUTDOWN_TIMEOUT, shutdown).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            error!(log, "database shutdown task failed"; "error" => %e);
        }
        Err(_) => {
            error!(log, "databases did not shut down in time, exiting anyway";
                "timeout_secs" => DB_SHUTDOWN_TIMEOUT.as_secs());
        }
    }

    //TODO: we might have extra stuff to do here later, for now i cant think of anything else
    info!(log, "Goodbye");
    Ok(())
}

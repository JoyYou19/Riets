use core_embed::{ModelConfig, ModelRegistry};
use core_protocol::errors::CorelamoError;
use core_query::dictionary::SynonymRegistry;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    io,
    net::{IpAddr, TcpListener},
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex, OnceLock},
};

use slog::info;
//helper file to manage and easilly add corelamo settings
const SETTINGS_FILE_NAME: &str = "CorelamoSettings.toml";
pub(crate) const DEFAULT_SETTINGS: &[(&str, &str)] = &[
    ("root-path", ""),
    ("name", "corelamo"),
    ("host", "127.0.0.1"),
    ("port", "6006"),
    ("format", "json"),
    ("pretty", "true"),
    ("auth", "true"),
    ("max_payload_size", "100"),
    ("max_request_timeout", "240"),
    ("embedding-model", "bge-m3"),
    ("embedding-device", "auto"),
    ("embedding-instances", "1"),
    ("embedding-batch-size", "64"),
    ("embedding-max-tokens", "512"),
    ("embedding-max-chars", "4096"),
    ("trusted-proxies", ""),
    ("web-interface", "true"),
];

pub(crate) const HELP: &str = "\
corelamo
USAGE:
    corelamo [OPTIONS]
    corelamo setup        Choose the main settings and download the embedding model
OPTIONS:
    --root-path <path>    Root directory for all databases and config
                          [default: macOS ~/Library/Application Support/corelamo,
                          Linux ~/.local/share/corelamo,
                          Windows %LOCALAPPDATA%\\corelamo]

    --name <name>         Name of this corelamo instance
                          [default: corelamo]

    --host <host>         Host address to bind the HTTP server to
                          [default: 127.0.0.1]
                          

    --port <port>         Port to bind the HTTP server to
                          [default: 6006]

    --format <format>     Default format for requests, responses and documents (json)
                          [default: json]

    --auth <true|false>   Enable/disable any form of auth  
                          [default: true]

    --max_payload_size <MB>      
                          Maximum payload size for a single requests  
                          [default: 100MB]

    --max_request_timeout <s>      
                          Maximum time to wait before responding back to the user 
                          [default: 240s]

     --overwrite_config <true|false>
                          If true, the options given here are also saved to the
                          settings file.
                          [default: false]
    --embedding-model <id>
                          (bge-m3, mxbai-embed-large-v1, multilingual-e5-large)
                          [default: bge-m3]
    --reset-password <random|interactive>
                          Set a new password for the superuser, give it back the
                          admin role, and exit. Stop the server first.
    --trusted-proxies <ip,ip>
                          Proxies whose X-Forwarded-For header is trusted for the
                          login limit [default: none]
    --web-interface <true|false>
                          Serve the web interface on the same port as the API
                          [default: true]
    NOTE: options given here win over the settings file, but only for this run
          (unless --overwrite_config true)

    -h, --h, -help, --help            Print this help message and exit

";

pub(crate) fn default_value(key: &str) -> &'static str {
    DEFAULT_SETTINGS
        .iter()
        .find(|(k, _)| *k == key)
        .map_or("", |(_, v)| *v)
}

pub(crate) fn valid_keys() -> Vec<&'static str> {
    DEFAULT_SETTINGS.iter().map(|(k, _)| *k).collect()
}

pub(crate) fn resolve_root(path: PathBuf) -> PathBuf {
    if path.ends_with("corelamo") {
        path
    } else {
        path.join("corelamo")
    }
}

pub(crate) fn parse_args() -> Result<HashMap<String, String>, String> {
    let mut overrides = HashMap::new();
    let mut args = std::env::args().skip(1).peekable();
    let keys = valid_keys();
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" || arg == "--h" || arg == "-help" {
            println!("{HELP}");
            process::exit(0);
        }
        if arg == "setup" {
            overrides.insert(arg, "true".to_owned());
            continue;
        }

        let key = arg
            .strip_prefix("--")
            .ok_or_else(|| format!("unknown argument: {arg}"))?;

        // Allow overwrite_config as CLI-only option
        if key == "overwrite_config" {
            let val = args
                .next()
                .ok_or_else(|| format!("--{key} requires a value (true/false)"))?;
            if val != "true" && val != "false" {
                return Err(format!(
                    "--overwrite_config must be 'true' or 'false', got '{val}'"
                ));
            }
            overrides.insert(key.to_owned(), val);
            continue;
        }
        if key == "reset-password" {
            let mode = args.next().ok_or_else(|| {
                "--reset-password requires a value (random/interactive)".to_owned()
            })?;
            if mode != "random" && mode != "interactive" {
                return Err(format!(
                    "--reset-password must be 'random' or 'interactive', got '{mode}'"
                ));
            }
            overrides.insert(key.to_owned(), mode);
            continue;
        }
        if !keys.contains(&key) {
            return Err(format!("unknown argument: --{key}"));
        }

        let val = args
            .next()
            .ok_or_else(|| format!("--{key} requires a value"))?;

        overrides.insert(key.to_owned(), val);
    }

    Ok(overrides)
}

/// The saved settings, or `None` when this data folder has none yet.
pub(crate) fn read_settings(root_path: &Path) -> io::Result<Option<HashMap<String, String>>> {
    match std::fs::read_to_string(root_path.join(SETTINGS_FILE_NAME)) {
        Ok(text) => toml::from_str(&text)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn save_settings(
    root_path: &Path,
    settings: &HashMap<String, String>,
) -> io::Result<()> {
    std::fs::create_dir_all(root_path)?;
    let text = toml::to_string_pretty(settings).map_err(io::Error::other)?;
    core_index::write_atomically(&root_path.join(SETTINGS_FILE_NAME), text.as_bytes())
}
/// The data folder: from `--root-path`, or the default one.
pub(crate) fn root_path_from(cli_overrides: &HashMap<String, String>) -> PathBuf {
    cli_overrides
        .get("root-path")
        .map_or_else(default_root_path, |root_path| {
            resolve_root(PathBuf::from(root_path))
        })
}

/// Fixed, so it doesn't matter where Corelamo is started, and out of the way, so nobody
/// deletes it by accident.
fn default_root_path() -> PathBuf {
    let home = std::env::home_dir();
    let app_data = if cfg!(target_os = "macos") {
        home.map(|home| home.join("Library/Application Support"))
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| home.map(|home| home.join(".local/share")))
    };
    // a service without a home folder: use the folder it was started in
    app_data
        .unwrap_or_else(|| PathBuf::from("corelamo-data"))
        .join("corelamo")
}

/// The settings file wins over the command line, which wins over the defaults.
/// With `--overwrite_config true` the command line wins, and is saved to the file.
pub(crate) fn load_or_init_settings(
    cli_overrides: &HashMap<String, String>,
) -> io::Result<HashMap<String, String>> {
    let log = slog_scope::logger();
    let root_path = root_path_from(cli_overrides);
    let overwrite_config = cli_overrides
        .get("overwrite_config")
        .is_some_and(|value| value == "true");

    let saved_settings = read_settings(&root_path)?;
    let must_save = saved_settings.is_none() || overwrite_config;
    let mut settings = saved_settings.unwrap_or_default();

    for (key, default) in DEFAULT_SETTINGS {
        settings
            .entry((*key).to_owned())
            .or_insert_with(|| (*default).to_owned());
    }
    settings.insert(
        "root-path".to_owned(),
        root_path.to_string_lossy().into_owned(),
    );
    settings.remove("overwrite_config");

    let mut settings_for_this_run = settings.clone();
    for (key, _) in DEFAULT_SETTINGS {
        if *key == "root-path" {
            continue; // already resolved above
        }
        if let Some(cli_value) = cli_overrides.get(*key) {
            settings_for_this_run.insert((*key).to_owned(), cli_value.clone());
        }
    }

    if must_save {
        // the first start and `--overwrite_config true` also save the command line
        save_settings(&root_path, &settings_for_this_run)?;
        info!(log, "settings saved"; "root_path" => %root_path.display());
    } else {
        info!(log, "settings loaded"; "root_path" => %root_path.display());
    }
    Ok(settings_for_this_run)
}

pub(crate) fn get_bool(settings: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        get(settings, key).to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

pub(crate) fn get(settings: &HashMap<String, String>, key: &str) -> String {
    settings
        .get(key)
        .cloned()
        .unwrap_or_else(|| default_value(key).to_owned())
}

// Maybe useful later
pub(crate) fn get_usize(settings: &HashMap<String, String>, key: &str) -> usize {
    get(settings, key)
        .parse()
        .unwrap_or_else(|_| default_value(key).parse().unwrap_or(0))
}

pub(crate) fn validate_settings(settings: &HashMap<String, String>) -> Result<(), String> {
    for key in ["auth", "pretty", "web-interface"] {
        let value = get(settings, key);
        if value != "true" && value != "false" {
            return Err(format!("invalid {key} '{value}': must be true or false"));
        }
    }
    let number_ranges = [
        ("port", 1, 65_535),
        ("max_payload_size", 1, 100_000),
        ("max_request_timeout", 1, 86_400),
        ("embedding-instances", 1, 64),
        ("embedding-batch-size", 1, 4096),
        ("embedding-max-tokens", 16, 4096),
        ("embedding-max-chars", 64, 1_000_000),
    ];
    for (key, smallest, largest) in number_ranges {
        let value = get(settings, key);
        if !value
            .parse::<usize>()
            .is_ok_and(|number| (smallest..=largest).contains(&number))
        {
            return Err(format!(
                "invalid {key} '{value}': must be a number from {smallest} to {largest}"
            ));
        }
    }
    if get(settings, "host").trim().is_empty() {
        return Err("invalid host: it must not be empty".to_owned());
    }
    trusted_proxies(settings)?;
    model_config(settings)?;
    Ok(())
}

pub(crate) fn trusted_proxies(settings: &HashMap<String, String>) -> Result<Vec<IpAddr>, String> {
    get(settings, "trusted-proxies")
        .split(',')
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .map(|address| {
            address
                .parse::<IpAddr>()
                .map_err(|error| format!("invalid trusted-proxies address '{address}': {error}"))
        })
        .collect()
}

fn model_config(settings: &HashMap<String, String>) -> Result<ModelConfig, String> {
    let device = core_embed::DevicePreference::parse(&get(settings, "embedding-device"))
        .map_err(|error| format!("invalid embedding settings: {error}"))?;
    let config = ModelConfig {
        model_id: get(settings, "embedding-model"),
        instances: get_usize(settings, "embedding-instances"),
        batch_size: get_usize(settings, "embedding-batch-size"),
        max_tokens: get_usize(settings, "embedding-max-tokens"),
        max_chars: get_usize(settings, "embedding-max-chars"),
        device,
    };
    config
        .validate()
        .map_err(|error| format!("invalid embedding settings: {error}"))?;
    Ok(config)
}

static SYNONYM_REGISTRY: OnceLock<SynonymRegistry> = OnceLock::new();

/// Opens CorelamoDictionary.toml next to CorelamoSettings.toml (written from the built-in copy on
/// first start); every database copies it when it is created.
pub(crate) fn init_synonyms(settings: &HashMap<String, String>) -> Result<(), String> {
    let root_path = PathBuf::from(get(settings, "root-path"));
    let registry = SynonymRegistry::open(&root_path)
        .map_err(|e| format!("failed to load the synonym dictionary: {e}"))?;
    let log = slog_scope::logger();
    info!(log, "synonym dictionary loaded"; "template_path" => %registry.template_path().display());
    SYNONYM_REGISTRY
        .set(registry)
        .map_err(|_error| "synonym registry initialised twice".to_owned())
}

pub(crate) fn synonym_registry() -> &'static SynonymRegistry {
    SYNONYM_REGISTRY
        .get()
        .expect("synonym registry used before corelamo_settings::init_synonyms in main")
}

static MODEL_REGISTRY: OnceLock<Arc<ModelRegistry>> = OnceLock::new();

/// Sets up the server-wide model registry. Models live in `<root>/models` and are loaded on
/// first use, so a server whose databases have no vector fields never loads one.
pub(crate) fn init_models(settings: &HashMap<String, String>) -> Result<(), String> {
    let root_path = PathBuf::from(get(settings, "root-path"));

    let config = model_config(settings)?;
    let registry = ModelRegistry::new(root_path.join("models"), config.clone())
        .map_err(|e| format!("invalid embedding settings: {e}"))?;
    let log = slog_scope::logger();
    info!(log, "embedding models configured";
        "config" => ?config,
        "cache_dir" => %registry.cache_dir().display());
    MODEL_REGISTRY
        .set(Arc::new(registry))
        .map_err(|_twice| "model registry initialised twice".to_owned())
}

pub(crate) fn model_registry() -> Arc<ModelRegistry> {
    Arc::clone(
        MODEL_REGISTRY
            .get()
            .expect("model registry used before corelamo_settings::init_models in main"),
    )
}
struct RunningSettings {
    values: HashMap<String, String>,
    from_command_line: HashSet<String>,
}

static RUNNING_SETTINGS: OnceLock<RunningSettings> = OnceLock::new();
/// One change at a time: each one reads the file, changes it and writes it back.
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// Keeps what this run uses, to compare it with the settings file later.
pub(crate) fn remember_running_settings(
    settings: &HashMap<String, String>,
    cli_overrides: &HashMap<String, String>,
) -> Result<(), String> {
    RUNNING_SETTINGS
        .set(RunningSettings {
            values: settings.clone(),
            from_command_line: cli_overrides.keys().cloned().collect(),
        })
        .map_err(|_twice| "running settings initialised twice".to_owned())
}

fn running_settings() -> &'static RunningSettings {
    RUNNING_SETTINGS
        .get()
        .expect("running settings used before remember_running_settings in main")
}

impl RunningSettings {
    fn root_path(&self) -> PathBuf {
        PathBuf::from(get(&self.values, "root-path"))
    }

    /// Why this setting can't be changed through the API.
    fn locked_reason(&self, key: &str) -> Option<&'static str> {
        match key {
            "root-path" => Some("chosen with --root-path when the server starts"),
            "format" => Some("only JSON is supported"),
            "auth" => Some("change it with `corelamo setup` on the server"),
            _ if self.from_command_line.contains(key) => {
                Some("given on the command line, which wins over the settings file")
            }
            _ => None,
        }
    }

    /// The settings file, with defaults for anything it doesn't have.
    fn saved(&self) -> io::Result<HashMap<String, String>> {
        let mut saved = read_settings(&self.root_path())?.unwrap_or_default();
        for (key, default) in DEFAULT_SETTINGS {
            saved
                .entry((*key).to_owned())
                .or_insert_with(|| (*default).to_owned());
        }
        Ok(saved)
    }
}

#[derive(Serialize)]
pub(crate) struct ServerSetting {
    key: &'static str,
    /// In the settings file: used after the next start.
    saved: String,
    /// Used right now.
    running: String,
    default: &'static str,
    /// Why it can't be changed here; `None` when it can.
    locked: Option<&'static str>,
}

#[derive(Serialize)]
pub(crate) struct ServerSettings {
    settings: Vec<ServerSetting>,
    restart_needed: bool,
}

pub(crate) fn server_settings() -> io::Result<ServerSettings> {
    let running = running_settings();
    let saved = running.saved()?;
    let settings: Vec<ServerSetting> = DEFAULT_SETTINGS
        .iter()
        .map(|(key, default)| ServerSetting {
            key: *key,
            saved: get(&saved, key),
            running: get(&running.values, key),
            default: *default,
            locked: running.locked_reason(key),
        })
        .collect();
    let restart_needed = settings
        .iter()
        .any(|setting| setting.locked.is_none() && setting.saved != setting.running);
    Ok(ServerSettings {
        settings,
        restart_needed,
    })
}

/// Checks the changes together with all other settings, then saves them for the next start.
pub(crate) fn change_server_settings(
    changes: HashMap<String, String>,
) -> Result<(), CorelamoError> {
    let internal = |error: io::Error| CorelamoError::Internal(error.to_string());
    let running = running_settings();
    let _one_at_a_time = SAVE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut saved = running.saved().map_err(internal)?;
    let old_address = (get(&saved, "host"), get(&saved, "port"));
    for (key, value) in changes {
        if !valid_keys().contains(&key.as_str()) {
            return Err(CorelamoError::InvalidData(format!(
                "unknown setting '{key}'"
            )));
        }
        let value = value.trim().to_owned();
        if get(&saved, &key) == value {
            continue;
        }
        if let Some(reason) = running.locked_reason(&key) {
            return Err(CorelamoError::InvalidData(format!(
                "'{key}' can't be changed here: {reason}"
            )));
        }
        saved.insert(key, value);
    }

    validate_settings(&saved).map_err(CorelamoError::InvalidData)?;
    let new_address = (get(&saved, "host"), get(&saved, "port"));
    if new_address != old_address {
        check_address(
            &new_address.0,
            &new_address.1,
            &get(&running.values, "port"),
        )
        .map_err(CorelamoError::InvalidData)?;
    }
    save_settings(&running.root_path(), &saved).map_err(internal)
}

/// Finds a wrong address or a used port now, instead of when the server starts again.
fn check_address(host: &str, port: &str, running_port: &str) -> Result<(), String> {
    // this server uses its own port, so then only the host can be tested (0: any free port)
    let port_to_test: u16 = if port == running_port {
        0
    } else {
        port.parse()
            .map_err(|error| format!("invalid port '{port}': {error}"))?
    };
    TcpListener::bind((host, port_to_test))
        .map(drop)
        .map_err(|error| format!("this computer can't listen on {host}:{port}: {error}"))
}

//! `corelamo setup`: asks for the settings most people want to choose, saves them, and can
//! download the embedding model with a progress bar.

#![allow(
    clippy::print_stderr,
    reason = "this module talks to the person at the terminal"
)]

use std::collections::HashMap;
use std::io::{self, IsTerminal};
use std::net::{IpAddr, TcpListener};
use std::ops::RangeInclusive;
use std::path::Path;
use std::process::{Command, Stdio};

use self::hardware::Hardware;
use core_embed::{MODELS, ModelSpec, download_model, find_model, is_downloaded};
use dialoguer::theme::ColorfulTheme;
use dialoguer::{Confirm, Input, MultiSelect, Select};
use indicatif::{ProgressBar, ProgressStyle};
mod hardware;
use crate::corelamo_settings;

const ONLY_THIS_COMPUTER: &str = "127.0.0.1";
const WHOLE_NETWORK: &str = "0.0.0.0";

type Settings = HashMap<String, String>;

/// Asks the questions and saves the answers. `false`: cancelled with Esc, nothing was saved.
fn run_setup(root_path: &Path, cli_overrides: &Settings) -> io::Result<bool> {
    let theme = ColorfulTheme::default();
    let hardware = Hardware::detect();
    let cache_dir = root_path.join("models");
    let saved_settings = corelamo_settings::read_settings(root_path)?;
    let is_first_setup = saved_settings.is_none();

    // offered as the current value: the file, the command line, the recommendation, the default
    let mut settings = saved_settings.unwrap_or_default();
    for (key, default) in corelamo_settings::DEFAULT_SETTINGS {
        let recommended = match *key {
            "embedding-model" => hardware.recommended_model(),
            "embedding-batch-size" => hardware.recommended_batch_size(),
            _ => *default,
        };
        settings.entry((*key).to_owned()).or_insert_with(|| {
            cli_overrides
                .get(*key)
                .cloned()
                .unwrap_or_else(|| recommended.to_owned())
        });
    }
    settings.insert(
        "root-path".to_owned(),
        root_path.to_string_lossy().into_owned(),
    );

    eprintln!("\nCorelamo setup  (Esc in a menu or Ctrl+C cancels)\n");
    eprintln!("Data folder: {}", root_path.display());
    eprintln!("To use another one, start corelamo with --root-path <folder>\n");
    for line in hardware.describe() {
        eprintln!("{line}");
    }
    eprintln!();

    if !ask_host(&theme, &mut settings)? {
        return Ok(false);
    }
    ask_number(&theme, &mut settings, "port", "Port", 1..=65_535)?;
    let web_interface = ask_yes_no(
        &theme,
        "Turn on the web interface? (same address and port)",
        corelamo_settings::get_bool(&settings, "web-interface"),
    )?;
    settings.insert("web-interface".to_owned(), web_interface.to_string());
    let current_model = find_model(&corelamo_settings::get(&settings, "embedding-model"));
    let uses_semantic_search = ask_yes_no(
        &theme,
        "Do you need semantic search (finding by meaning)? It needs an embedding model",
        current_model.is_some_and(|model| is_downloaded(model, &cache_dir)),
    )?;
    let mut chosen_model = None;
    if uses_semantic_search {
        let Some(model) = ask_model(&theme, &settings, &hardware, &cache_dir, is_first_setup)?
        else {
            return Ok(false);
        };
        settings.insert("embedding-model".to_owned(), model.id.to_owned());
        // the new model may read shorter texts than the one before
        let max_tokens = corelamo_settings::get_usize(&settings, "embedding-max-tokens")
            .min(longest_text_in_tokens(model));
        settings.insert("embedding-max-tokens".to_owned(), max_tokens.to_string());
        chosen_model = Some(model);
    }
    if ask_yes_no(&theme, "Change the other settings too?", false)? {
        ask_server_settings(&theme, &mut settings)?;
        if let Some(model) = chosen_model
            && !ask_embedding_settings(&theme, &mut settings, &hardware, model)?
        {
            return Ok(false);
        }
    }

    // saved before the download, so a cancelled download doesn't lose the answers
    corelamo_settings::save_settings(root_path, &settings)?;
    eprintln!("\nSettings saved.");
    if let Some(model) = chosen_model {
        for model_to_download in ask_downloads(&theme, model, &cache_dir)? {
            if let Err(error) = download_with_progress_bar(model_to_download, &cache_dir) {
                eprintln!("Downloading {} failed: {error}", model_to_download.id);
                eprintln!("Run `corelamo setup` to try again.");
            }
        }
    }
    Ok(true)
}

fn ask_server_settings(theme: &ColorfulTheme, settings: &mut Settings) -> io::Result<()> {
    let name: String = Input::with_theme(theme)
        .with_prompt("Name of this server")
        .default(corelamo_settings::get(settings, "name"))
        .interact_text()
        .map_err(io::Error::other)?;
    settings.insert("name".to_owned(), name);

    let auth = ask_yes_no(
        theme,
        "Require login?",
        corelamo_settings::get(settings, "auth") != "false",
    )?;
    if !auth && corelamo_settings::get(settings, "host") != ONLY_THIS_COMPUTER {
        eprintln!("  WARNING: anyone who can reach this computer can read and delete all data.");
    }
    settings.insert("auth".to_owned(), auth.to_string());

    let pretty = ask_yes_no(
        theme,
        "Format JSON answers so they are easy to read? (slightly larger)",
        corelamo_settings::get_bool(settings, "pretty"),
    )?;
    settings.insert("pretty".to_owned(), pretty.to_string());

    ask_number(
        theme,
        settings,
        "max_payload_size",
        "Largest request, in MB",
        1..=100_000,
    )?;
    ask_number(
        theme,
        settings,
        "max_request_timeout",
        "Longest request, in seconds",
        1..=86_400,
    )?;

    let trusted_proxies: String = Input::with_theme(theme)
        .with_prompt("IP addresses of your proxies, separated by commas (empty: none)")
        .with_initial_text(corelamo_settings::get(settings, "trusted-proxies"))
        .allow_empty(true)
        .validate_with(|addresses: &String| {
            addresses
                .split(',')
                .map(str::trim)
                .filter(|address| !address.is_empty())
                .find(|address| address.parse::<IpAddr>().is_err())
                .map_or(Ok(()), |address| {
                    Err(format!("'{address}' is not an IP address"))
                })
        })
        .interact_text()
        .map_err(io::Error::other)?;
    settings.insert("trusted-proxies".to_owned(), trusted_proxies);
    Ok(())
}

/// `false`: cancelled with Esc.
fn ask_embedding_settings(
    theme: &ColorfulTheme,
    settings: &mut Settings,
    hardware: &Hardware,
    model: &ModelSpec,
) -> io::Result<bool> {
    let mut devices = vec![
        (
            "auto".to_owned(),
            format!("Automatic (recommended, now: {})", hardware.device),
        ),
        ("cpu".to_owned(), "CPU only".to_owned()),
    ];
    let detected_device = hardware.device.to_string();
    if detected_device != "cpu" {
        let label = format!("{detected_device} only, fail if it can't start");
        devices.push((detected_device, label));
    }
    if !ask_choice(
        theme,
        settings,
        "embedding-device",
        "Run the model on",
        devices,
    )? {
        return Ok(false);
    }

    ask_number(
        theme,
        settings,
        "embedding-instances",
        "Copies of the model (each one uses its full memory; recommended: 1)",
        1..=64,
    )?;
    let batch_size_question = format!(
        "Texts per model run (recommended here: {})",
        hardware.recommended_batch_size()
    );
    ask_number(
        theme,
        settings,
        "embedding-batch-size",
        &batch_size_question,
        1..=4096,
    )?;
    ask_number(
        theme,
        settings,
        "embedding-max-tokens",
        "Tokens read per text (changing it embeds everything again)",
        16..=longest_text_in_tokens(model),
    )?;
    let fewest_characters = corelamo_settings::get_usize(settings, "embedding-max-tokens") * 4;
    ask_number(
        theme,
        settings,
        "embedding-max-chars",
        "Characters read per text (at least 4 per token)",
        fewest_characters..=1_000_000,
    )?;
    Ok(true)
}
/// Which models to download now. The one in use is already selected; Esc downloads nothing.
fn ask_downloads(
    theme: &ColorfulTheme,
    model_in_use: &ModelSpec,
    cache_dir: &Path,
) -> io::Result<Vec<&'static ModelSpec>> {
    let missing_models: Vec<&'static ModelSpec> = MODELS
        .iter()
        .filter(|model| !is_downloaded(model, cache_dir))
        .collect();
    if missing_models.is_empty() {
        return Ok(Vec::new());
    }
    let labels: Vec<String> = missing_models
        .iter()
        .map(|model| {
            format!(
                "{:<22} {:>4.1} GB  {}",
                model.id,
                model.download_bytes as f64 / 1e9,
                model.description
            )
        })
        .collect();
    let selected_at_start: Vec<bool> = missing_models
        .iter()
        .map(|model| model.id == model_in_use.id)
        .collect();

    let chosen = MultiSelect::with_theme(theme)
        .with_prompt("Models to download (Space selects, Enter confirms)")
        .items(&labels)
        .defaults(&selected_at_start)
        .interact_opt()
        .map_err(io::Error::other)?
        .unwrap_or_default();
    Ok(chosen
        .into_iter()
        .filter_map(|position| missing_models.get(position).copied())
        .collect())
}
/// bge-m3 reads long texts; the other models stop at 512 tokens.
fn longest_text_in_tokens(model: &ModelSpec) -> usize {
    if model.id == "bge-m3" { 4096 } else { 512 }
}

fn ask_yes_no(theme: &ColorfulTheme, question: &str, default: bool) -> io::Result<bool> {
    Confirm::with_theme(theme)
        .with_prompt(question)
        .default(default)
        .interact()
        .map_err(io::Error::other)
}

fn ask_number(
    theme: &ColorfulTheme,
    settings: &mut Settings,
    key: &str,
    question: &str,
    allowed: RangeInclusive<usize>,
) -> io::Result<()> {
    let (smallest, largest) = (*allowed.start(), *allowed.end());
    let current = corelamo_settings::get_usize(settings, key).clamp(smallest, largest);
    let number: usize = Input::with_theme(theme)
        .with_prompt(question)
        .default(current)
        .validate_with(|number: &usize| {
            if allowed.contains(number) {
                Ok(())
            } else {
                Err(format!("must be between {smallest} and {largest}"))
            }
        })
        .interact_text()
        .map_err(io::Error::other)?;
    settings.insert(key.to_owned(), number.to_string());
    Ok(())
}

/// A menu of (value, label). `false`: cancelled with Esc.
fn ask_choice(
    theme: &ColorfulTheme,
    settings: &mut Settings,
    key: &str,
    question: &str,
    mut choices: Vec<(String, String)>,
) -> io::Result<bool> {
    let current = corelamo_settings::get(settings, key);
    if !choices.iter().any(|(value, _)| *value == current) {
        choices.push((current.clone(), format!("Keep {current}")));
    }
    let labels: Vec<&str> = choices.iter().map(|(_, label)| label.as_str()).collect();
    let current_position = choices
        .iter()
        .position(|(value, _)| *value == current)
        .unwrap_or(0);

    let chosen = Select::with_theme(theme)
        .with_prompt(question)
        .items(&labels)
        .default(current_position)
        .interact_opt()
        .map_err(io::Error::other)?;
    let Some((value, _)) = chosen.and_then(|position| choices.get(position)) else {
        return Ok(false);
    };
    settings.insert(key.to_owned(), value.clone());
    Ok(true)
}

/// `false`: cancelled with Esc.
fn ask_host(theme: &ColorfulTheme, settings: &mut Settings) -> io::Result<bool> {
    let current_host = corelamo_settings::get(settings, "host");
    let choices = vec![
        (
            ONLY_THIS_COMPUTER.to_owned(),
            format!("Only this computer ({ONLY_THIS_COMPUTER})"),
        ),
        (
            WHOLE_NETWORK.to_owned(),
            format!("Other computers on the network ({WHOLE_NETWORK})"),
        ),
        (
            String::new(),
            "Only through one address of this computer".to_owned(),
        ),
    ];
    if !ask_choice(theme, settings, "host", "Who can connect", choices)? {
        return Ok(false);
    }

    if corelamo_settings::get(settings, "host").is_empty() {
        let address: IpAddr = Input::with_theme(theme)
            .with_prompt("IP address")
            .with_initial_text(current_host)
            .validate_with(|address: &IpAddr| {
                // port 0 is any free port: this only checks that the address is ours
                TcpListener::bind((*address, 0)).map(drop).map_err(|error| {
                    format!(
                        "this computer can't listen on {address} ({error}). \
                         For a cloud server's public IP, use 0.0.0.0"
                    )
                })
            })
            .interact_text()
            .map_err(io::Error::other)?;
        settings.insert("host".to_owned(), address.to_string());
    }

    if corelamo_settings::get(settings, "host") != ONLY_THIS_COMPUTER {
        eprintln!("  Passwords are sent unencrypted: put an HTTPS proxy in front of it.");
    }
    Ok(true)
}

fn ask_model(
    theme: &ColorfulTheme,
    settings: &Settings,
    hardware: &Hardware,
    cache_dir: &Path,
    is_first_setup: bool,
) -> io::Result<Option<&'static ModelSpec>> {
    let current_model = corelamo_settings::get(settings, "embedding-model");
    let labels: Vec<String> = MODELS
        .iter()
        .map(|model| {
            let mut label = format!(
                "{:<22} {:>4.1} GB  {}",
                model.id,
                model.download_bytes as f64 / 1e9,
                model.description
            );
            if model.id == hardware.recommended_model() {
                label.push_str("  (recommended)");
            }
            if is_downloaded(model, cache_dir) {
                label.push_str("  (downloaded)");
            }
            label
        })
        .collect();
    let current_position = MODELS
        .iter()
        .position(|model| model.id == current_model)
        .unwrap_or(0);

    let chosen = Select::with_theme(theme)
        .with_prompt("Embedding model")
        .items(&labels)
        .default(current_position)
        .interact_opt()
        .map_err(io::Error::other)?;
    let Some(model) = chosen.and_then(|position| MODELS.get(position)) else {
        return Ok(None);
    };

    if !is_first_setup
        && model.id != current_model
        && !ask_yes_no(
            theme,
            "Documents that already have vector fields will be embedded again. Change it?",
            false,
        )?
    {
        return Ok(find_model(&current_model).or(Some(model)));
    }
    Ok(Some(model))
}

fn download_with_progress_bar(model: &ModelSpec, cache_dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(cache_dir)?;
    let style = ProgressStyle::with_template(
        "  {msg}  [{bar:30}]  {decimal_bytes} / {decimal_total_bytes}  \
         {decimal_bytes_per_sec}  {eta} left",
    )
    .map_err(io::Error::other)?
    .progress_chars("##-");
    let progress_bar = ProgressBar::new(model.download_bytes)
        .with_style(style)
        .with_message(model.id);

    let downloaded = download_model(model, cache_dir, &mut |downloaded_bytes| {
        // the listed size is rounded, so the real one can be a little larger
        if downloaded_bytes > model.download_bytes {
            progress_bar.set_length(downloaded_bytes);
        }
        progress_bar.set_position(downloaded_bytes);
    });
    match &downloaded {
        Ok(()) => progress_bar.finish(),
        Err(_) => progress_bar.abandon(),
    }
    downloaded
}
/// What `run` does after the setup had its turn.
pub(crate) enum AfterSetup {
    StartServer,
    /// The first setup just finished: show the interface once the server is up.
    StartServerAndOpenInterface,
    Exit,
}

/// Runs the setup for `corelamo setup`, and on the first start in a terminal.
pub(crate) fn run_if_needed(cli_overrides: &HashMap<String, String>) -> io::Result<AfterSetup> {
    let root_path = corelamo_settings::root_path_from(cli_overrides);
    let has_terminal = io::stdin().is_terminal() && io::stderr().is_terminal();

    if cli_overrides.contains_key("setup") {
        if !has_terminal {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "corelamo setup needs a terminal",
            ));
        }
        if run_setup(&root_path, cli_overrides)? {
            eprintln!("Start corelamo to use them, or restart it if it is running.");
        } else {
            eprintln!("Setup cancelled, nothing was changed.");
        }
        return Ok(AfterSetup::Exit);
    }

    // someone who passes options already knows what they want
    let has_options = cli_overrides.keys().any(|key| key != "root-path");
    if !has_terminal || has_options || corelamo_settings::read_settings(&root_path)?.is_some() {
        return Ok(AfterSetup::StartServer);
    }

    if !run_setup(&root_path, cli_overrides)? {
        eprintln!("Setup cancelled, nothing was saved.");
        return Ok(AfterSetup::Exit);
    }
    let has_interface = corelamo_settings::read_settings(&root_path)?
        .is_some_and(|settings| corelamo_settings::get_bool(&settings, "web-interface"));
    if has_interface {
        Ok(AfterSetup::StartServerAndOpenInterface)
    } else {
        Ok(AfterSetup::StartServer)
    }
}
/// Shows the address of the interface, and opens it when this computer has a screen.
pub(crate) fn open_interface(host: &str, port: &str) {
    let shown_host = if host == ONLY_THIS_COMPUTER || host == WHOLE_NETWORK {
        "localhost".to_owned()
    } else if host.contains(':') {
        format!("[{host}]") // IPv6
    } else {
        host.to_owned()
    };
    let address = format!("http://{shown_host}:{port}");
    eprintln!("\nWeb interface: {address}\n");

    if !has_screen() {
        return;
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    // in its own thread, because some of these only return when the browser closes;
    // if it fails, the address is already on the screen
    drop(std::thread::spawn(move || {
        Command::new(program)
            .arg(address)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    }));
}

/// `false` over SSH, and on Linux without a desktop.
fn has_screen() -> bool {
    let is_set = |name: &str| std::env::var_os(name).is_some();
    if is_set("SSH_CONNECTION") {
        return false;
    }
    cfg!(any(target_os = "macos", windows)) || is_set("DISPLAY") || is_set("WAYLAND_DISPLAY")
}

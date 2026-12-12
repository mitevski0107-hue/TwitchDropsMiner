// The release exe on Windows has no console window: it runs silently in the
// tray. Commands typed in a terminal re-attach to it (see console.rs).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::field_reassign_with_default
    )
)]

mod autostart;
mod console;
mod doctor;
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
mod icon;
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
mod status;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
mod util;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use tdm_protocol::{ClientKind, ProtocolConfig};
use tdm_runtime::miner::Command;
use tdm_runtime::{Endpoints, Miner, Store, Timing, Twitch, config_update, login};

/// An unusual port, so it rarely collides with other local tools.
const DEFAULT_LISTEN: &str = "127.0.0.1:47080";

#[derive(Parser)]
#[command(
    name = "tdm",
    version,
    about = "Twitch Drops Miner: earns drops without watching video. \
             Start it without arguments for the tray app."
)]
struct Cli {
    /// Where settings, login and claim history are kept.
    #[arg(long, env = "TDM_DATA_DIR", global = true)]
    data_dir: Option<PathBuf>,
    /// Twitch client identity to use.
    #[arg(long, value_enum, default_value_t = Client::Smartbox, global = true)]
    client: Client,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Client {
    Android,
    Smartbox,
    Web,
}

impl From<Client> for ClientKind {
    fn from(c: Client) -> Self {
        match c {
            Client::Android => Self::AndroidApp,
            Client::Smartbox => Self::Smartbox,
            Client::Web => Self::Web,
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Run in the system tray, silently (default on Windows and macOS).
    Tray,
    /// Mine and serve the dashboard in this terminal (default elsewhere).
    Run {
        /// Dashboard address. Anything but loopback needs TDM_PASSWORD.
        #[arg(long, default_value = DEFAULT_LISTEN)]
        listen: SocketAddr,
        /// Run without the dashboard.
        #[arg(long)]
        headless: bool,
        /// Open the dashboard in your browser.
        #[arg(long)]
        open: bool,
    },
    /// Log in from the terminal with a device code.
    Login,
    /// Turn "start when I log in to Windows" on or off.
    Autostart {
        #[arg(value_enum)]
        action: AutostartAction,
    },
    /// Check that everything works against your real account.
    Doctor {
        /// Also mine for this many seconds and report progress.
        #[arg(long, default_value_t = 0)]
        live: u64,
        /// Save redacted Twitch responses here, for use as test fixtures.
        #[arg(long)]
        save_fixtures: Option<PathBuf>,
    },
    /// Exit 0 if a running dashboard answers (for Docker health checks).
    Healthcheck {
        #[arg(long, default_value = "http://127.0.0.1:8080/api/health")]
        url: String,
    },
    /// Maintainer tools for signed protocol hotfixes.
    #[command(subcommand)]
    Config(ConfigCmd),
}

#[derive(Clone, Copy, ValueEnum)]
enum AutostartAction {
    On,
    Off,
    Status,
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print the built-in protocol config as JSON.
    Dump,
    /// Create a signing key pair. Keep the secret offline.
    Keygen,
    /// Sign a protocol.json file; writes <file>.sig.
    Sign {
        file: PathBuf,
        /// File holding the base64 secret key from `keygen`.
        #[arg(long)]
        key_file: PathBuf,
    },
    /// Fetch and install the newest signed config now.
    Check,
}

/// Where signed protocol hotfixes are published.
const DEFAULT_CONFIG_URL: &str =
    "https://raw.githubusercontent.com/mitevski0107-hue/TwitchDropsMiner/rust-rewrite/protocol";

/// `--data-dir` wins; otherwise the folder of the exe (see `util::default_data_dir`).
fn data_dir(cli: &Cli) -> PathBuf {
    cli.data_dir.clone().unwrap_or_else(|| {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let per_user = directories::ProjectDirs::from("", "", "twitch-drops-miner")
            .map(|d| d.data_dir().to_path_buf());
        util::default_data_dir(exe_dir, per_user)
    })
}

fn twitch(cli: &Cli) -> Result<Twitch, tdm_runtime::RuntimeError> {
    let config = ProtocolConfig::builtin().with_client(cli.client.into());
    Twitch::new(config, Endpoints::default())
}

/// Tray mode is the default where a tray exists; elsewhere `run`.
fn wants_tray(cli: &Cli) -> bool {
    match cli.command {
        Some(Cmd::Tray) => true,
        None => cfg!(any(windows, target_os = "macos")),
        Some(_) => false,
    }
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse_from(args_with_console());
    let tray_mode = wants_tray(&cli);
    let dir = data_dir(&cli);
    if tray_mode {
        let _ = std::fs::create_dir_all(&dir);
        util::init_file_logging(&dir);
    } else {
        util::init_console_logging();
    }
    let outcome = tokio::runtime::Runtime::new()
        .map_err(|e| e.to_string())
        .and_then(|rt| real_main(&rt, &cli, tray_mode));
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!("{message}");
            if !tray_mode {
                eprintln!("error: {message}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

/// Re-attaches to the terminal before clap prints anything (help, errors).
fn args_with_console() -> Vec<std::ffi::OsString> {
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() > 1 {
        console::attach_to_parent();
    }
    args
}

fn real_main(rt: &tokio::runtime::Runtime, cli: &Cli, tray_mode: bool) -> Result<(), String> {
    let store = Store::open(data_dir(cli)).map_err(|e| e.to_string())?;
    let t = twitch(cli).map_err(|e| e.to_string())?;
    if tray_mode {
        return run_tray(rt, &store, t);
    }
    match &cli.command {
        None => rt.block_on(run(&store, t, parse_listen()?, false, false)),
        Some(Cmd::Run {
            listen,
            headless,
            open,
        }) => rt.block_on(run(&store, t, *listen, *headless, *open)),
        Some(Cmd::Tray) => Err("the tray is not available on this system".into()),
        Some(Cmd::Login) => rt.block_on(terminal_login(&store, &t)),
        Some(Cmd::Autostart { action }) => autostart_cmd(*action),
        Some(Cmd::Config(sub)) => rt.block_on(config_cmd(sub, &store, &t)),
        Some(Cmd::Healthcheck { url }) => rt.block_on(async {
            let ok = t
                .http()
                .get(url)
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if ok {
                Ok(())
            } else {
                Err("dashboard did not answer".into())
            }
        }),
        Some(Cmd::Doctor {
            live,
            save_fixtures,
        }) => rt.block_on(doctor::run(&store, t, *live, save_fixtures.as_deref())),
    }
}

fn parse_listen() -> Result<SocketAddr, String> {
    DEFAULT_LISTEN.parse().map_err(|e| format!("{e}"))
}

fn autostart_cmd(action: AutostartAction) -> Result<(), String> {
    match action {
        AutostartAction::On => autostart::set(true)?,
        AutostartAction::Off => autostart::set(false)?,
        AutostartAction::Status => {}
    }
    println!(
        "start with Windows: {}",
        if autostart::is_enabled() { "on" } else { "off" }
    );
    Ok(())
}

/// A second launch just opens the dashboard of the instance that is running.
#[cfg(any(windows, target_os = "macos"))]
async fn already_running(t: &Twitch, listen: SocketAddr) -> bool {
    t.http()
        .get(format!("http://{listen}/api/health"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

#[cfg(any(windows, target_os = "macos"))]
fn run_tray(rt: &tokio::runtime::Runtime, store: &Store, t: Twitch) -> Result<(), String> {
    let listen = parse_listen()?;
    let url = format!("http://{listen}");
    if rt.block_on(already_running(&t, listen)) {
        util::open_url(&url);
        return Ok(());
    }
    let _guard = rt.enter();
    start_config_updates(&t, store);
    let (miner, handle) = Miner::new(t, store.clone(), Timing::default(), true);
    let miner_task = rt.spawn(miner.run());
    let server_handle = handle.clone();
    rt.spawn(async move {
        let config = tdm_server::Config {
            password: None, // loopback only: the server refuses anything else without one
        };
        if let Err(e) = tdm_server::serve(server_handle, listen, config).await {
            tracing::error!("dashboard could not start: {e}");
        }
    });
    tray::run(
        rt.handle(),
        handle,
        url,
        store.dir().to_path_buf(),
        miner_task,
    )
}

#[cfg(not(any(windows, target_os = "macos")))]
fn run_tray(_rt: &tokio::runtime::Runtime, _store: &Store, _t: Twitch) -> Result<(), String> {
    Err("the tray is not available on this system".into())
}

async fn run(
    store: &Store,
    t: Twitch,
    listen: SocketAddr,
    headless: bool,
    open: bool,
) -> Result<(), String> {
    start_config_updates(&t, store);
    let (miner, handle) = Miner::new(t, store.clone(), Timing::default(), true);
    let miner_task = tokio::spawn(miner.run());
    let commands = handle.commands.clone();

    let server = if headless {
        None
    } else {
        let config = tdm_server::Config {
            password: std::env::var("TDM_PASSWORD").ok().filter(|p| !p.is_empty()),
        };
        let h = handle.clone();
        Some(tokio::spawn(async move {
            tdm_server::serve(h, listen, config).await
        }))
    };
    eprintln!("data folder: {}", store.dir().display());
    if !headless {
        eprintln!("dashboard:   http://{listen}");
        if open {
            util::open_url(&format!("http://{listen}"));
        }
    }

    let server_failed = async {
        match server {
            Some(task) => match task.await {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(e.to_string()),
                Err(e) => Some(e.to_string()),
            },
            None => std::future::pending().await,
        }
    };
    let outcome = tokio::select! {
        _ = tokio::signal::ctrl_c() => None,
        failed = server_failed => failed,
    };
    let _ = commands.send(Command::Shutdown).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), miner_task).await;
    outcome.map_or(Ok(()), Err)
}

async fn terminal_login(store: &Store, t: &Twitch) -> Result<(), String> {
    let device_id = Twitch::new_device_id();
    let code = login::start(t, &device_id)
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "Open {} and enter the code: {}",
        code.verification_uri, code.user_code
    );
    println!("Waiting for you to finish (Ctrl+C to cancel)...");
    let tick = Duration::from_secs(code.interval.max(1));
    let session = login::wait_for_token(t, &device_id, &code, tick)
        .await
        .map_err(|e| e.to_string())?;
    store.save_session(&session).map_err(|e| e.to_string())?;
    println!("Logged in as {}.", session.login);
    Ok(())
}

/// Applies the saved signed config and checks for newer ones every 6 hours.
/// Does nothing until a public key is compiled in (`PINNED_PUBLIC_KEY`) or
/// when `TDM_NO_CONFIG_UPDATES` is set.
fn start_config_updates(t: &Twitch, store: &Store) {
    let Some(key_b64) = config_update::PINNED_PUBLIC_KEY else {
        return;
    };
    if std::env::var_os("TDM_NO_CONFIG_UPDATES").is_some() {
        return;
    }
    let Ok(key) = config_update::public_key(key_b64) else {
        tracing::warn!("pinned config key is invalid; protocol updates are off");
        return;
    };
    if config_update::apply_saved(t, store, &key) {
        tracing::info!(
            "using saved protocol config revision {}",
            t.config().revision
        );
    }
    let (t, store) = (t.clone(), store.clone());
    let url = std::env::var("TDM_CONFIG_URL").unwrap_or_else(|_| DEFAULT_CONFIG_URL.to_owned());
    tokio::spawn(async move {
        loop {
            match config_update::check(&t, &store, &url, &key).await {
                Ok(config_update::Outcome::Updated { from, to }) => {
                    tracing::info!("protocol config updated: revision {from} -> {to}");
                }
                Ok(config_update::Outcome::UpToDate) => {}
                Err(e) => tracing::warn!("protocol config check failed: {e}"),
            }
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
}

async fn config_cmd(sub: &ConfigCmd, store: &Store, t: &Twitch) -> Result<(), String> {
    match sub {
        ConfigCmd::Dump => {
            let text = serde_json::to_string_pretty(&ProtocolConfig::builtin())
                .map_err(|e| e.to_string())?;
            println!("{text}");
        }
        ConfigCmd::Keygen => {
            let (secret, public) = config_update::generate_keypair();
            println!("secret (store offline, never commit): {secret}");
            println!("public (paste into PINNED_PUBLIC_KEY):  {public}");
        }
        ConfigCmd::Sign { file, key_file } => {
            let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
            let secret = std::fs::read_to_string(key_file).map_err(|e| e.to_string())?;
            let sig = config_update::sign(&secret, &bytes).map_err(|e| e.to_string())?;
            let out = PathBuf::from(format!("{}.sig", file.display()));
            std::fs::write(&out, sig).map_err(|e| e.to_string())?;
            println!("wrote {}", out.display());
        }
        ConfigCmd::Check => {
            let key_b64 = config_update::PINNED_PUBLIC_KEY.ok_or(
                "no public key is compiled in; run `tdm config keygen` and set PINNED_PUBLIC_KEY",
            )?;
            let key = config_update::public_key(key_b64).map_err(|e| e.to_string())?;
            let url =
                std::env::var("TDM_CONFIG_URL").unwrap_or_else(|_| DEFAULT_CONFIG_URL.to_owned());
            match config_update::check(t, store, &url, &key)
                .await
                .map_err(|e| e.to_string())?
            {
                config_update::Outcome::UpToDate => println!("already up to date"),
                config_update::Outcome::Updated { from, to } => {
                    println!("updated: revision {from} -> {to}");
                }
            }
        }
    }
    Ok(())
}

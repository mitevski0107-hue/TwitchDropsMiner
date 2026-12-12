//! The tray app: a notification-area icon with a small menu. The miner and
//! the dashboard run on the tokio runtime; this thread owns the icon.

use std::path::PathBuf;
use std::time::Duration;

use std::sync::Arc;
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};

use tdm_runtime::miner::{Command, MinerHandle, Status};
use tdm_runtime::update::{UpdateState, UpdateStatus, Updater};
use tokio::task::JoinHandle;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::status::{IconState, TrayStatus, summarize};
use crate::{autostart, icon, util};

enum UserEvent {
    Menu(MenuEvent),
    Tray(TrayIconEvent),
    Status(TrayStatus),
    Update(UpdateStatus),
}

fn make_icon(state: IconState) -> Result<Icon, String> {
    Icon::from_rgba(icon::render(state), icon::SIZE, icon::SIZE).map_err(|e| e.to_string())
}

/// Watches the miner and tells the tray when something it shows changed.
/// Also does the two things that make first use painless: it starts the login
/// by itself at launch, and opens Twitch's activation page when a code exists.
fn spawn_watcher(
    rt: &tokio::runtime::Handle,
    handle: MinerHandle,
    proxy: EventLoopProxy<UserEvent>,
) {
    rt.spawn(async move {
        let mut snapshot = handle.snapshot.clone();
        let mut last: Option<TrayStatus> = None;
        let mut launch_checked = false;
        let mut opened_code = String::new();
        loop {
            let snap = snapshot.borrow_and_update().clone();
            if !launch_checked && snap.status != Status::Starting {
                launch_checked = true;
                let auto = std::env::var_os("TDM_NO_AUTO_LOGIN").is_none();
                if auto && snap.status == Status::NeedLogin && snap.login.is_none() {
                    let _ = handle.commands.send(Command::StartLogin).await;
                }
            }
            if let Some(prompt) = &snap.login
                && prompt.user_code != opened_code
                && prompt.url.starts_with("https://www.twitch.tv/")
                && std::env::var_os("TDM_NO_AUTO_LOGIN").is_none()
            {
                opened_code.clone_from(&prompt.user_code);
                util::open_url(&format!("{}?device-code={}", prompt.url, prompt.user_code));
            }
            let status = summarize(&snap);
            if last.as_ref() != Some(&status) {
                last = Some(status.clone());
                if proxy.send_event(UserEvent::Status(status)).is_err() {
                    return; // the tray is gone
                }
            }
            if snapshot.changed().await.is_err() {
                return;
            }
            // progress ticks arrive often; the icon does not need every one
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
}

pub fn run(
    rt: &tokio::runtime::Handle,
    handle: MinerHandle,
    dashboard_url: String,
    data_dir: PathBuf,
    miner_task: JoinHandle<()>,
    updater: Arc<Updater>,
) -> Result<(), String> {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    let proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Tray(e));
    }));
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    })));
    spawn_watcher(rt, handle.clone(), event_loop.create_proxy());
    {
        let proxy = event_loop.create_proxy();
        let mut changes = updater.subscribe();
        rt.spawn(async move {
            loop {
                let status = changes.borrow_and_update().clone();
                if proxy.send_event(UserEvent::Update(status)).is_err() {
                    return;
                }
                if changes.changed().await.is_err() {
                    return;
                }
            }
        });
    }

    let status_item = MenuItem::new("Starting...", false, None);
    let open_item = MenuItem::new("Open dashboard", true, None);
    let pause_item = MenuItem::new("Pause mining", true, None);
    let reload_item = MenuItem::new("Reload campaigns", true, None);
    let update_item = MenuItem::new("Check for updates", true, None);
    let mut update_status = updater.status();
    let autostart_item =
        CheckMenuItem::new("Start with Windows", true, autostart::is_enabled(), None);
    let folder_item = MenuItem::new("Open data folder", true, None);
    let quit_item = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append_items(&[
        &status_item,
        &PredefinedMenuItem::separator(),
        &open_item,
        &pause_item,
        &reload_item,
        &PredefinedMenuItem::separator(),
        &update_item,
        &autostart_item,
        &folder_item,
        &PredefinedMenuItem::separator(),
        &quit_item,
    ])
    .map_err(|e| e.to_string())?;

    let rt = rt.clone();
    let mut tray: Option<TrayIcon> = None;
    let mut current = TrayStatus {
        text: "Starting...".into(),
        icon: IconState::Idle,
        paused: false,
        logged_in: false,
    };
    let mut miner_task = Some(miner_task);

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                // the icon is created once the loop runs (tray-icon issue #90)
                match make_icon(IconState::Idle).and_then(|icon| {
                    TrayIconBuilder::new()
                        .with_menu(Box::new(menu.clone()))
                        .with_menu_on_left_click(false)
                        .with_tooltip("Twitch Drops Miner")
                        .with_icon(icon)
                        .build()
                        .map_err(|e| e.to_string())
                }) {
                    Ok(t) => tray = Some(t),
                    Err(e) => {
                        tracing::error!("could not create the tray icon: {e}");
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            Event::UserEvent(UserEvent::Status(status)) => {
                status_item.set_text(&status.text);
                pause_item.set_text(if status.paused {
                    "Resume mining"
                } else {
                    "Pause mining"
                });
                pause_item.set_enabled(status.logged_in);
                reload_item.set_enabled(status.logged_in);
                if let Some(tray) = &tray {
                    let _ = tray.set_tooltip(Some(status.tooltip()));
                    if status.icon != current.icon
                        && let Ok(icon) = make_icon(status.icon)
                    {
                        let _ = tray.set_icon(Some(icon));
                    }
                }
                current = status;
            }
            Event::UserEvent(UserEvent::Update(status)) => {
                let label = match (&status.state, status.available, &status.latest) {
                    (UpdateState::Checking, _, _) => "Checking for updates...".to_owned(),
                    (UpdateState::Downloading, _, _) => "Updating...".to_owned(),
                    (_, true, Some(latest)) => format!("Update to {latest} (restarts the app)"),
                    _ => "Check for updates".to_owned(),
                };
                update_item.set_text(label);
                update_item.set_enabled(!matches!(
                    status.state,
                    UpdateState::Checking | UpdateState::Downloading
                ));
                update_status = status;
            }
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            })) => util::open_url(&dashboard_url),
            Event::UserEvent(UserEvent::Menu(event)) => {
                if event.id == open_item.id() {
                    util::open_url(&dashboard_url);
                } else if event.id == pause_item.id() {
                    let _ = handle
                        .commands
                        .try_send(Command::SetPaused(!current.paused));
                } else if event.id == update_item.id() {
                    let updater = updater.clone();
                    if update_status.available && update_status.supported {
                        let commands = handle.commands.clone();
                        rt.spawn(async move {
                            if let Err(e) = updater.install_and_restart(&commands).await {
                                tracing::warn!("update failed: {e}");
                            }
                        });
                    } else {
                        rt.spawn(async move {
                            let _ = updater.check().await;
                        });
                    }
                } else if event.id == reload_item.id() {
                    let _ = handle.commands.try_send(Command::Reload);
                } else if event.id == autostart_item.id() {
                    let want = autostart_item.is_checked();
                    if let Err(e) = autostart::set(want) {
                        tracing::warn!("could not change autostart: {e}");
                        autostart_item.set_checked(!want);
                    }
                } else if event.id == folder_item.id() {
                    util::open_folder(&data_dir);
                } else if event.id == quit_item.id() {
                    let _ = handle.commands.try_send(Command::Shutdown);
                    if let Some(task) = miner_task.take() {
                        // give the miner a moment to save and stop its sockets
                        let _ = rt.block_on(tokio::time::timeout(Duration::from_secs(5), task));
                    }
                    tray.take();
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    })
}

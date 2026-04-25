mod overlay;
mod scanner;

use overlay::{assign_labels, FocusApp};
use std::sync::{Arc, Mutex};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut daemon_mode = false;
    let mut app_bus_name: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--daemon" => daemon_mode = true,
            "--app" => {
                app_bus_name = args.next();
            }
            _ => {}
        }
    }

    if daemon_mode {
        run_daemon();
    } else {
        run_overlay(app_bus_name.as_deref())?;
    }

    Ok(())
}

fn run_overlay(app_bus_name: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let buttons = rt
        .block_on(scanner::scan_visible(app_bus_name))
        .unwrap_or_else(|e| {
            eprintln!("focus: AT-SPI scan failed: {e}");
            Vec::new()
        });

    if buttons.is_empty() {
        eprintln!("focus: no visible interactive elements found");
        return Ok(());
    }

    eprintln!("focus: found {} elements", buttons.len());
    for b in &buttons {
        eprintln!(
            "  [{:?}] {:?}  pos=({},{})  size={}x{}",
            b.role, b.name, b.x, b.y, b.width, b.height
        );
    }

    let labels = assign_labels(buttons.len());
    let hints: Vec<_> = labels.into_iter().zip(buttons).collect();

    let _guard = rt.enter();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_transparent(true)
            .with_decorations(false)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_fullscreen(true),
        ..Default::default()
    };

    eframe::run_native(
        "focus",
        native_options,
        Box::new(|cc| Ok(Box::new(FocusApp::new(cc, hints)))),
    )?;

    Ok(())
}

// Daemon mode: enables AT-SPI at startup, tracks which app is focused via
// Window:Activate events, then spawns a fresh overlay process on Alt+C
// passing the focused app's bus name directly — no focus-detection guesswork.
//
// Add to login autostart:
//   KDE:   System Settings → Autostart → Add Application → focus --daemon
//   i3/Sway: exec focus --daemon
fn run_daemon() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let focused_bus: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let focused_bus_tracker = focused_bus.clone();

    rt.spawn(async move {
        scanner::enable_atspi().await;
        eprintln!("focus daemon: AT-SPI enabled");
        track_focus(focused_bus_tracker).await;
    });

    let exe = std::env::current_exe().expect("cannot find own executable path");
    let mut alt_held = false;

    eprintln!("focus daemon: listening for Alt+C");

    if let Err(e) = rdev::listen(move |event| match event.event_type {
        rdev::EventType::KeyPress(rdev::Key::Alt) => alt_held = true,
        rdev::EventType::KeyRelease(rdev::Key::Alt) => alt_held = false,
        rdev::EventType::KeyPress(rdev::Key::KeyC) if alt_held => {
            let bus = focused_bus.lock().unwrap().clone();
            let mut cmd = std::process::Command::new(&exe);
            if let Some(name) = bus {
                cmd.args(["--app", &name]);
            }
            let _ = cmd.spawn();
        }
        _ => {}
    }) {
        eprintln!("focus daemon: rdev error: {e:?}");
    }
}

async fn track_focus(focused_bus: Arc<Mutex<Option<String>>>) {
    use atspi::events::window::ActivateEvent;
    use atspi::events::WindowEvents;
    use atspi::{AccessibilityConnection, Event};
    use futures_lite::stream::StreamExt;

    let a11y = match AccessibilityConnection::new().await {
        Ok(a) => a,
        Err(e) => {
            eprintln!("focus daemon: AT-SPI connection failed: {e}");
            return;
        }
    };

    if let Err(e) = a11y.register_event::<ActivateEvent>().await {
        eprintln!("focus daemon: event registration failed: {e}");
        return;
    }

    let mut stream = a11y.event_stream();

    while let Some(ev) = stream.next().await {
        let Ok(Event::Window(WindowEvents::Activate(activate))) = ev else {
            continue;
        };
        if let Some(bus_name) = activate.item.name_as_str() {
            eprintln!("focus daemon: focused → {bus_name}");
            *focused_bus.lock().unwrap() = Some(bus_name.to_string());
        }
    }
}

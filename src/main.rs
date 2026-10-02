mod kwin;
mod overlay;
mod scanner;

use atspi::AccessibilityConnection;
use kwin::ActiveWindow;
use overlay::FocusApp;
use scanner::{Element, Target};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
struct Args {
    daemon: bool,
    dump: bool,
    app: Option<String>,
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--daemon" => args.daemon = true,
            "--dump" => args.dump = true,
            "--app" => args.app = it.next(),
            other => eprintln!("focus: ignoring unknown argument {other:?}"),
        }
    }
    args
}

fn main() -> Result<(), Error> {
    let args = parse_args();
    if args.daemon {
        run_daemon()
    } else {
        run_overlay(args)
    }
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
}

fn run_overlay(args: Args) -> Result<(), Error> {
    let rt = runtime()?;
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();

    let (a11y, active, elements) = rt.block_on(async {
        let session = zbus::Connection::session().await?;
        let (active, a11y, ()) = tokio::join!(
            async {
                match wayland {
                    true => kwin::active_window(&session).await,
                    false => None,
                }
            },
            AccessibilityConnection::new(),
            scanner::enable_atspi(&session),
        );
        let a11y = a11y?;
        let target = Target {
            kwin: active,
            bus_name: args.app,
        };
        let elements = scanner::scan(&a11y, &target).await?;
        Ok::<_, Error>((a11y, active, elements))
    })?;

    if wayland && active.is_none() {
        eprintln!("focus: KWin did not report the active window, hint positions may be off");
    }
    if args.dump {
        dump(&elements);
        return Ok(());
    }
    if elements.is_empty() {
        eprintln!("focus: no clickable elements found");
        return Ok(());
    }

    let selection = Arc::new(Mutex::new(None));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_transparent(true)
            .with_decorations(false)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_fullscreen(true),
        ..Default::default()
    };
    let origin = active.map(|w| w.output_origin);
    let sel = Arc::clone(&selection);
    eframe::run_native(
        "focus",
        options,
        Box::new(move |_| Ok(Box::new(FocusApp::new(elements, origin, sel)))),
    )
    .map_err(|e| e.to_string())?;

    let Some(el) = selection.lock().ok().and_then(|mut s| s.take()) else {
        return Ok(());
    };
    if let Some(index) = el.action
        && rt.block_on(scanner::do_action(a11y.connection(), &el.obj, index))
    {
        return Ok(());
    }
    std::thread::sleep(Duration::from_millis(80));
    if !click(&el, active) {
        eprintln!("focus: could not activate {:?}", el.name);
    }
    Ok(())
}

fn dump(elements: &[Element]) {
    for e in elements {
        println!(
            "{:<14} {:<40.40} pos=({},{}) size={}x{} action={:?}",
            format!("{:?}", e.role),
            format!("{:?}", e.name),
            e.x,
            e.y,
            e.width,
            e.height,
            e.action
        );
    }
    println!("{} elements", elements.len());
}

fn click(el: &Element, active: Option<ActiveWindow>) -> bool {
    use enigo::{Button, Coordinate, Direction, Enigo, Mouse, Settings};

    let scale = active
        .filter(|w| w.virtual_w > 0)
        .zip(scanner::x11_root_size())
        .map_or(1.0, |(w, (root_w, _))| {
            f64::from(root_w) / f64::from(w.virtual_w)
        });
    let x = (f64::from(el.x + el.width / 2) * scale).round() as i32;
    let y = (f64::from(el.y + el.height / 2) * scale).round() as i32;

    let Ok(mut enigo) = Enigo::new(&Settings::default()) else {
        return false;
    };
    enigo.move_mouse(x, y, Coordinate::Abs).is_ok()
        && enigo.button(Button::Left, Direction::Click).is_ok()
}

fn run_daemon() -> Result<(), Error> {
    let rt = runtime()?;
    let focused: Arc<Mutex<Option<String>>> = Arc::default();
    let tracker = Arc::clone(&focused);
    rt.spawn(async move {
        if let Ok(session) = zbus::Connection::session().await {
            scanner::enable_atspi(&session).await;
        }
        if let Err(e) = track_focus(tracker).await {
            eprintln!("focus daemon: focus tracking stopped: {e}");
        }
    });

    let exe = std::env::current_exe()?;
    let mut alt_held = false;
    rdev::listen(move |event| match event.event_type {
        rdev::EventType::KeyPress(rdev::Key::Alt) => alt_held = true,
        rdev::EventType::KeyRelease(rdev::Key::Alt) => alt_held = false,
        rdev::EventType::KeyPress(rdev::Key::KeyC) if alt_held => {
            let mut cmd = std::process::Command::new(&exe);
            if let Some(bus) = focused.lock().ok().and_then(|f| f.clone()) {
                cmd.args(["--app", &bus]);
            }
            if let Err(e) = cmd.spawn() {
                eprintln!("focus daemon: failed to launch overlay: {e}");
            }
        }
        _ => {}
    })
    .map_err(|e| format!("keyboard listener failed: {e:?}").into())
}

async fn track_focus(focused: Arc<Mutex<Option<String>>>) -> Result<(), Error> {
    use atspi::Event;
    use atspi::events::WindowEvents;
    use atspi::events::window::ActivateEvent;
    use futures_lite::stream::StreamExt;

    let a11y = AccessibilityConnection::new().await?;
    a11y.register_event::<ActivateEvent>().await?;
    let mut stream = a11y.event_stream();
    while let Some(ev) = stream.next().await {
        let Ok(Event::Window(WindowEvents::Activate(ev))) = ev else {
            continue;
        };
        if let (Some(bus), Ok(mut f)) = (ev.item.name_as_str(), focused.lock()) {
            *f = Some(bus.to_owned());
        }
    }
    Ok(())
}

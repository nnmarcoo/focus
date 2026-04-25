use atspi::{
    proxy::{accessible::ObjectRefExt, component::ComponentProxy},
    AccessibilityConnection, CoordType, Role, State,
};
use atspi::object_ref::ObjectRefOwned;
use std::collections::VecDeque;
use zbus::proxy::CacheProperties;

const INTERACTIVE_ROLES: &[Role] = &[
    Role::Button,
    Role::CheckBox,
    Role::RadioButton,
    Role::ToggleButton,
    Role::PushButtonMenu,
    Role::MenuItem,
    Role::CheckMenuItem,
    Role::RadioMenuItem,
];

#[derive(Debug, Clone)]
pub struct ButtonInfo {
    pub name: String,
    pub role: Role,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Enable AT-SPI globally so Qt/GTK apps register on the bus.
/// Safe to call even if already enabled.
pub async fn enable_atspi() {
    let Ok(session) = zbus::Connection::session().await else { return };
    let _ = session
        .call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &(
                "org.a11y.Status",
                "IsEnabled",
                zbus::zvariant::Value::Bool(true),
            ),
        )
        .await;
}

/// Scan the focused window for interactive elements.
///
/// `app_bus_name`: if the daemon already knows which AT-SPI bus name is
/// focused (tracked via Window:Activate events), pass it here to skip
/// the fallback detection strategies entirely.
pub async fn scan_visible(
    app_bus_name: Option<&str>,
) -> Result<Vec<ButtonInfo>, Box<dyn std::error::Error + Send + Sync>> {
    let a11y = AccessibilityConnection::new().await?;
    let registry_root = a11y.root_accessible_on_registry().await?;
    let apps = registry_root.get_children().await?;

    // Strategy 0: daemon passed us the exact bus name — fastest path.
    if let Some(target) = app_bus_name {
        eprintln!("focus: scanning app by bus name: {target}");
        for app_ref in &apps {
            if app_ref.name_as_str() == Some(target) {
                let mut results = collect_interactive(app_ref.clone(), a11y.connection()).await;
                results.retain(|b| b.width > 0 && b.height > 0);
                results.sort_by_key(|b| (b.y, b.x));
                return Ok(results);
            }
        }
        eprintln!("focus: bus name {target} not on AT-SPI bus");
        return Ok(Vec::new());
    }

    // Strategy 1: match the focused window PID via X11 _NET_ACTIVE_WINDOW.
    if let Some(focused_pid) = focused_window_pid_x11() {
        eprintln!("focus: focused window PID = {focused_pid}");
        let dbus = zbus::fdo::DBusProxy::new(a11y.connection()).await?;

        for app_ref in &apps {
            if app_ref.is_null() {
                continue;
            }
            let Some(bus_name) = app_ref.name() else { continue };
            let Ok(app_pid) = dbus
                .get_connection_unix_process_id(bus_name.as_str().try_into().unwrap())
                .await
            else {
                continue;
            };
            if app_pid == focused_pid {
                let app_proxy = match app_ref.as_accessible_proxy(a11y.connection()).await {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                eprintln!(
                    "focus: matched app {:?} (pid {app_pid})",
                    app_proxy.name().await.unwrap_or_default()
                );
                let mut results = collect_interactive(app_ref.clone(), a11y.connection()).await;
                results.retain(|b| b.width > 0 && b.height > 0);
                results.sort_by_key(|b| (b.y, b.x));
                return Ok(results);
            }
        }
        eprintln!("focus: PID {focused_pid} not found on AT-SPI bus, trying State::Active");
    }

    // Strategy 2: fall back to State::Active on window objects.
    let mut results = Vec::new();
    let mut found_active = false;

    'apps: for app_ref in &apps {
        if app_ref.is_null() {
            continue;
        }
        let app_proxy = match app_ref.as_accessible_proxy(a11y.connection()).await {
            Ok(p) => p,
            Err(_) => continue,
        };
        let windows = match app_proxy.get_children().await {
            Ok(w) => w,
            Err(_) => continue,
        };
        for win_ref in &windows {
            if win_ref.is_null() {
                continue;
            }
            let win_proxy = match win_ref.as_accessible_proxy(a11y.connection()).await {
                Ok(p) => p,
                Err(_) => continue,
            };
            let Ok(state) = win_proxy.get_state().await else { continue };
            if state.contains(State::Active) {
                found_active = true;
                eprintln!(
                    "focus: State::Active on {:?}",
                    win_proxy.name().await.unwrap_or_default()
                );
                results.extend(collect_interactive(win_ref.clone(), a11y.connection()).await);
                break 'apps;
            }
        }
    }

    if !found_active {
        eprintln!("focus: WARNING — could not identify focused app, no buttons returned");
    }

    results.retain(|b| b.width > 0 && b.height > 0);
    results.sort_by_key(|b| (b.y, b.x));
    Ok(results)
}

fn focused_window_pid_x11() -> Option<u32> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;

    let active_win_atom = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let wm_pid_atom = conn
        .intern_atom(false, b"_NET_WM_PID")
        .ok()?
        .reply()
        .ok()?
        .atom;

    let prop = conn
        .get_property(false, root, active_win_atom, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    if prop.value.len() < 4 {
        return None;
    }
    let win_id = u32::from_ne_bytes(prop.value[..4].try_into().ok()?);
    if win_id == 0 {
        return None;
    }

    let pid_prop = conn
        .get_property(false, win_id, wm_pid_atom, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    if pid_prop.value.len() < 4 {
        return None;
    }
    Some(u32::from_ne_bytes(pid_prop.value[..4].try_into().ok()?))
}

async fn collect_interactive(root: ObjectRefOwned, conn: &zbus::Connection) -> Vec<ButtonInfo> {
    const MAX_DEPTH: u32 = 50;
    let mut results = Vec::new();
    let mut queue: VecDeque<(ObjectRefOwned, u32)> = VecDeque::new();
    queue.push_back((root, 0));

    while let Some((obj_ref, depth)) = queue.pop_front() {
        if depth > MAX_DEPTH {
            continue;
        }
        let proxy = match obj_ref.as_accessible_proxy(conn).await {
            Ok(p) => p,
            Err(_) => continue,
        };
        let role = match proxy.get_role().await {
            Ok(r) => r,
            Err(_) => continue,
        };

        if INTERACTIVE_ROLES.contains(&role) {
            let name = proxy.name().await.unwrap_or_else(|_| String::from("<unnamed>"));
            if let Some((x, y, w, h)) = component_extents(&obj_ref, conn).await {
                results.push(ButtonInfo { name, role, x, y, width: w, height: h });
            }
        }

        if let Ok(children) = proxy.get_children().await {
            for child in children {
                if !child.is_null() {
                    queue.push_back((child, depth + 1));
                }
            }
        }
    }
    results
}

async fn component_extents(
    obj: &ObjectRefOwned,
    conn: &zbus::Connection,
) -> Option<(i32, i32, i32, i32)> {
    let name = obj.name()?;
    let path = obj.path();
    let proxy = ComponentProxy::builder(conn)
        .destination(name.clone())
        .ok()?
        .path(path.clone())
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()?;
    proxy.get_extents(CoordType::Screen).await.ok()
}

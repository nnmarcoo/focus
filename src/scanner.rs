use crate::kwin::ActiveWindow;
use atspi::object_ref::ObjectRefOwned;
use atspi::proxy::{accessible::AccessibleProxy, action::ActionProxy, component::ComponentProxy};
use atspi::{AccessibilityConnection, CoordType, Interface, InterfaceSet, Role, State, StateSet};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;
use zbus::Connection;
use zbus::proxy::{CacheProperties, Defaults};

const CLICKABLE_ROLES: &[Role] = &[
    Role::Button,
    Role::ToggleButton,
    Role::PushButtonMenu,
    Role::CheckBox,
    Role::RadioButton,
    Role::Menu,
    Role::MenuItem,
    Role::CheckMenuItem,
    Role::RadioMenuItem,
    Role::TearoffMenuItem,
    Role::Link,
    Role::PageTab,
    Role::ComboBox,
    Role::Entry,
    Role::PasswordText,
    Role::SpinButton,
    Role::Slider,
    Role::ListItem,
    Role::TreeItem,
    Role::Icon,
    Role::DesktopIcon,
    Role::Autocomplete,
];

const ITEM_ROLES: &[Role] = &[
    Role::ListItem,
    Role::TreeItem,
    Role::TableCell,
    Role::TableRow,
    Role::Icon,
];

const GENERIC_ROLES: &[Role] = &[
    Role::Section,
    Role::Panel,
    Role::Filler,
    Role::Grouping,
    Role::Paragraph,
    Role::Static,
    Role::Unknown,
    Role::Article,
    Role::Landmark,
    Role::Form,
    Role::Heading,
];

const CONDITIONAL_ROLES: &[Role] = &[Role::Text, Role::TableCell, Role::Terminal];

const CLIP_ROLES: &[Role] = &[
    Role::ScrollPane,
    Role::Viewport,
    Role::DocumentWeb,
    Role::DocumentFrame,
    Role::List,
    Role::ListBox,
    Role::Tree,
    Role::TreeTable,
    Role::Table,
];

const IGNORED_ROLES: &[Role] = &[
    Role::Application,
    Role::Frame,
    Role::Window,
    Role::Dialog,
    Role::DocumentWeb,
    Role::DocumentFrame,
    Role::ScrollPane,
    Role::Viewport,
    Role::ScrollBar,
    Role::MenuBar,
    Role::PopupMenu,
    Role::ToolBar,
    Role::PageTabList,
    Role::StatusBar,
    Role::Separator,
];

const CLICK_ACTIONS: &[&str] = &[
    "click", "press", "activate", "jump", "toggle", "open", "expand", "collapse", "select",
    "check", "uncheck", "switch", "showmenu",
];

const MAX_NODES: usize = 20_000;
const MAX_DEPTH: u32 = 80;
const MAX_IN_FLIGHT: usize = 128;
const MAX_ACTIONS: i32 = 8;
const TIME_BUDGET: Duration = Duration::from_millis(2500);
const MIN_SIZE: i32 = 4;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Element {
    pub name: String,
    pub role: Role,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub obj: ObjectRefOwned,
    pub action: Option<i32>,
    kind: Kind,
    editable: bool,
    id: u64,
    parent: Option<u64>,
}

impl Element {
    fn area(&self) -> i64 {
        (i64::from(self.width) * i64::from(self.height)).max(1)
    }

    fn rank(&self) -> u8 {
        match (self.editable, self.kind) {
            (true, _) => 3,
            (_, Kind::Explicit) => 2,
            _ => 1,
        }
    }

    fn near(&self, o: &Element) -> bool {
        (self.x - o.x).abs() <= 4
            && (self.y - o.y).abs() <= 4
            && (self.width - o.width).abs() <= 8
            && (self.height - o.height).abs() <= 8
    }

    fn contains(&self, o: &Element) -> bool {
        self.x <= o.x + 2
            && self.y <= o.y + 2
            && self.x + self.width >= o.x + o.width - 2
            && self.y + self.height >= o.y + o.height - 2
    }

    fn nested_twin(&self, o: &Element) -> bool {
        !self.name.is_empty()
            && self.name == o.name
            && self.role == o.role
            && (self.contains(o) || o.contains(self))
    }
}

pub struct Target {
    pub kwin: Option<ActiveWindow>,
    pub bus_name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    No,
    Explicit,
    Action,
}

#[derive(Debug, Clone, Copy)]
struct Clip {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Clip {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Clip {
            x0: x,
            y0: y,
            x1: x.saturating_add(w),
            y1: y.saturating_add(h),
        }
    }

    fn intersect(self, o: Clip) -> Clip {
        Clip {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }

    fn w(&self) -> i32 {
        self.x1 - self.x0
    }

    fn h(&self) -> i32 {
        self.y1 - self.y0
    }
}

#[derive(Clone, Copy)]
struct Scope {
    clip: Clip,
    depth: u32,
    in_doc: bool,
    clickable_ancestor: Option<u64>,
}

struct Visited {
    hit: Option<Element>,
    children: Vec<ObjectRefOwned>,
    scope: Scope,
}

pub async fn enable_atspi(session: &Connection) {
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

pub async fn scan(a11y: &AccessibilityConnection, target: &Target) -> Result<Vec<Element>, Error> {
    let conn = a11y.connection();
    let apps: Vec<_> = a11y
        .root_accessible_on_registry()
        .await?
        .get_children()
        .await?
        .into_iter()
        .filter(|a| !a.is_null())
        .collect();

    let mut app = None;
    if let Some(pid) = target.kwin.map(|w| w.pid).or_else(focused_window_pid_x11) {
        app = app_by_pid(conn, &apps, pid).await;
    }
    if app.is_none()
        && let Some(bus) = &target.bus_name
    {
        app = apps
            .iter()
            .find(|a| a.name_as_str() == Some(bus.as_str()))
            .cloned();
    }
    let window = match &app {
        Some(app) => pick_window(conn, app, target.kwin.as_ref()).await,
        None => active_window_any(conn, &apps).await,
    };
    let Some(window) = window else {
        return Ok(Vec::new());
    };

    let (coord, origin) = match target.kwin {
        Some(w) => (CoordType::Window, (w.client.x, w.client.y)),
        None => (CoordType::Screen, (0, 0)),
    };
    let clip = match target.kwin {
        Some(w) => Clip::new(0, 0, w.client.w, w.client.h),
        None => match extents(conn, &window, coord).await {
            Some((x, y, w, h)) => Clip::new(x, y, w, h),
            None => {
                let (w, h) = x11_root_size().unwrap_or((i32::MAX, i32::MAX));
                Clip::new(0, 0, w, h)
            }
        },
    };

    let mut hits = walk(conn, window, clip, coord).await;
    for h in &mut hits {
        h.x += origin.0;
        h.y += origin.1;
    }
    let mut hits = dedupe(hits);
    hits.sort_unstable_by_key(|b| (b.y / 8, b.x));
    Ok(hits)
}

async fn proxy<P>(conn: &Connection, obj: &ObjectRefOwned) -> Option<P>
where
    P: Defaults + From<zbus::Proxy<'static>>,
{
    zbus::proxy::Builder::<P>::new(conn)
        .destination(obj.name()?.to_owned())
        .ok()?
        .path(obj.path().to_owned())
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()
}

async fn app_by_pid(
    conn: &Connection,
    apps: &[ObjectRefOwned],
    pid: u32,
) -> Option<ObjectRefOwned> {
    let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let mut lookups = JoinSet::new();
    for app in apps {
        let (dbus, app) = (dbus.clone(), app.clone());
        lookups.spawn(async move {
            let bus = zbus::names::BusName::try_from(app.name_as_str()?.to_owned()).ok()?;
            (dbus.get_connection_unix_process_id(bus).await.ok()? == pid).then_some(app)
        });
    }
    while let Some(res) = lookups.join_next().await {
        if let Ok(Some(app)) = res {
            return Some(app);
        }
    }
    None
}

async fn pick_window(
    conn: &Connection,
    app: &ObjectRefOwned,
    kwin: Option<&ActiveWindow>,
) -> Option<ObjectRefOwned> {
    let children = proxy::<AccessibleProxy>(conn, app)
        .await?
        .get_children()
        .await
        .ok()?;
    let mut first = None;
    let mut size_match = None;
    for child in children.into_iter().filter(|c| !c.is_null()) {
        let Some(p) = proxy::<AccessibleProxy>(conn, &child).await else {
            continue;
        };
        let (role, state) = tokio::join!(p.get_role(), p.get_state());
        if !matches!(
            role,
            Ok(Role::Frame | Role::Window | Role::Dialog | Role::Alert)
        ) {
            continue;
        }
        let state = state.unwrap_or_default();
        if state.contains(State::Active) {
            return Some(child);
        }
        if let (Some(k), None) = (kwin, &size_match)
            && let Some((_, _, w, h)) = extents(conn, &child, CoordType::Window).await
            && (w - k.client.w).abs() <= 2
            && (h - k.client.h).abs() <= 2
        {
            size_match = Some(child.clone());
        }
        if first.is_none() && state.contains(State::Showing) {
            first = Some(child);
        }
    }
    size_match.or(first)
}

async fn active_window_any(conn: &Connection, apps: &[ObjectRefOwned]) -> Option<ObjectRefOwned> {
    for app in apps {
        let Some(p) = proxy::<AccessibleProxy>(conn, app).await else {
            continue;
        };
        let Ok(windows) = p.get_children().await else {
            continue;
        };
        for win in windows.into_iter().filter(|w| !w.is_null()) {
            let Some(wp) = proxy::<AccessibleProxy>(conn, &win).await else {
                continue;
            };
            if wp
                .get_state()
                .await
                .is_ok_and(|s| s.contains(State::Active))
            {
                return Some(win);
            }
        }
    }
    None
}

async fn walk(
    conn: &Connection,
    root: ObjectRefOwned,
    clip: Clip,
    coord: CoordType,
) -> Vec<Element> {
    let win_area = (i64::from(clip.w()) * i64::from(clip.h())).max(1);
    let deadline = Instant::now() + TIME_BUDGET;
    let root_scope = Scope {
        clip,
        depth: 0,
        in_doc: false,
        clickable_ancestor: None,
    };
    let mut pending = VecDeque::from([(root, root_scope)]);
    let mut tasks = JoinSet::new();
    let mut visited = 0;
    let mut hits = Vec::new();

    loop {
        while tasks.len() < MAX_IN_FLIGHT && visited < MAX_NODES {
            let Some((obj, scope)) = pending.pop_front() else {
                break;
            };
            visited += 1;
            let conn = conn.clone();
            tasks.spawn(async move { visit(&conn, obj, scope, coord, win_area).await });
        }
        let Some(res) = tasks.join_next().await else {
            break;
        };
        if Instant::now() > deadline {
            tasks.abort_all();
            break;
        }
        let Ok(Some(Visited {
            hit,
            children,
            scope,
        })) = res
        else {
            continue;
        };
        hits.extend(hit);
        if scope.depth < MAX_DEPTH {
            pending.extend(children.into_iter().map(|c| (c, scope)));
        }
    }
    hits
}

async fn visit(
    conn: &Connection,
    obj: ObjectRefOwned,
    scope: Scope,
    coord: CoordType,
    win_area: i64,
) -> Option<Visited> {
    let proxy = proxy::<AccessibleProxy>(conn, &obj).await?;
    let (state, role, ifaces, children) = tokio::join!(
        proxy.get_state(),
        proxy.get_role(),
        proxy.get_interfaces(),
        proxy.get_children(),
    );
    let state = state.ok()?;
    let showing = state.contains(State::Showing) && state.contains(State::Visible);
    if scope.depth > 0 && !showing && !scope.in_doc {
        return None;
    }
    let role = role.unwrap_or(Role::Invalid);
    let ifaces = ifaces.unwrap_or_default();
    let is_doc = matches!(role, Role::DocumentWeb | Role::DocumentFrame);

    let mut kind = match showing {
        true => classify(role, state, ifaces, scope.in_doc),
        false => Kind::No,
    };
    if kind == Kind::Action && scope.clickable_ancestor.is_some() {
        kind = Kind::No;
    }
    let is_clip = CLIP_ROLES.contains(&role);
    let ext = match kind != Kind::No || is_clip {
        true => extents(conn, &obj, coord)
            .await
            .map(|(x, y, w, h)| Clip::new(x, y, w, h)),
        false => None,
    };

    let clip = match ext {
        Some(e) if is_clip && e.w() > 0 && e.h() > 0 => scope.clip.intersect(e),
        _ => scope.clip,
    };

    let mut hit = None;
    if let (Some(full), true) = (ext, kind != Kind::No) {
        let vis = full.intersect(scope.clip);
        if vis.w() >= MIN_SIZE && vis.h() >= MIN_SIZE {
            let wants_action = kind == Kind::Action || ifaces.contains(Interface::Action);
            let (action, name) = tokio::join!(
                async {
                    match wants_action {
                        true => click_action(conn, &obj).await,
                        false => None,
                    }
                },
                proxy.name(),
            );
            let area = i64::from(full.w()) * i64::from(full.h());
            if kind == Kind::Explicit || (action.is_some() && area * 3 < win_area) {
                hit = Some(Element {
                    name: name.unwrap_or_default(),
                    role,
                    x: vis.x0,
                    y: vis.y0,
                    width: vis.w(),
                    height: vis.h(),
                    action,
                    kind,
                    editable: state.contains(State::Editable) && state.contains(State::Focusable),
                    id: obj_id(&obj),
                    parent: scope.clickable_ancestor,
                    obj,
                });
            }
        }
    }

    let clickable_ancestor = match (&hit, is_doc) {
        (Some(h), _) => Some(h.id),
        (None, true) => None,
        (None, false) => scope.clickable_ancestor,
    };
    Some(Visited {
        hit,
        children: children
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !c.is_null())
            .collect(),
        scope: Scope {
            clip,
            depth: scope.depth + 1,
            in_doc: scope.in_doc || is_doc,
            clickable_ancestor,
        },
    })
}

fn classify(role: Role, state: StateSet, ifaces: InterfaceSet, in_doc: bool) -> Kind {
    if !(state.contains(State::Enabled) || state.contains(State::Sensitive)) {
        return Kind::No;
    }
    let has_action = ifaces.contains(Interface::Action);
    if in_doc && ITEM_ROLES.contains(&role) {
        return if has_action { Kind::Action } else { Kind::No };
    }
    let editable = state.contains(State::Editable);
    if CLICKABLE_ROLES.contains(&role)
        || (CONDITIONAL_ROLES.contains(&role) && (editable || state.contains(State::Selectable)))
        || (editable && state.contains(State::Focusable))
    {
        return Kind::Explicit;
    }
    if has_action && !IGNORED_ROLES.contains(&role) {
        return Kind::Action;
    }
    Kind::No
}

async fn click_action(conn: &Connection, obj: &ObjectRefOwned) -> Option<i32> {
    let proxy = proxy::<ActionProxy>(conn, obj).await?;
    // GetActions returns junk names in Firefox, and atspi's nactions() queries "Nactions".
    let n: i32 = proxy.inner().get_property("NActions").await.ok()?;
    for i in 0..n.min(MAX_ACTIONS) {
        let name = proxy.get_name(i).await.unwrap_or_default();
        if CLICK_ACTIONS.iter().any(|a| a.eq_ignore_ascii_case(&name)) {
            return Some(i);
        }
    }
    None
}

fn dedupe(hits: Vec<Element>) -> Vec<Element> {
    let by_id: HashMap<u64, usize> = hits.iter().enumerate().map(|(i, h)| (h.id, i)).collect();
    let parent_of = |h: &Element| h.parent.and_then(|p| by_id.get(&p)).map(|&i| &hits[i]);
    let mut dropped = HashSet::new();

    for h in &hits {
        let Some(p) = parent_of(h) else { continue };
        let wraps_field =
            h.editable && !p.editable && (p.kind == Kind::Action || h.area() * 2 >= p.area());
        if wraps_field || h.area() * 10 >= p.area() * 6 {
            dropped.insert(if wraps_field || h.rank() > p.rank() {
                p.id
            } else {
                h.id
            });
        }
    }
    for h in &hits {
        if h.kind != Kind::Explicit || dropped.contains(&h.id) {
            continue;
        }
        if let Some(p) = parent_of(h)
            && p.kind == Kind::Action
            && p.name.trim().is_empty()
            && GENERIC_ROLES.contains(&p.role)
        {
            dropped.insert(p.id);
        }
    }

    let mut out: Vec<Element> = Vec::with_capacity(hits.len() - dropped.len().min(hits.len()));
    for h in hits.into_iter().filter(|h| !dropped.contains(&h.id)) {
        let Some(o) = out.iter_mut().find(|o| o.near(&h) || o.nested_twin(&h)) else {
            out.push(h);
            continue;
        };
        if h.rank() > o.rank() || (h.rank() == o.rank() && h.area() > o.area()) {
            let name = std::mem::take(&mut o.name);
            *o = h;
            if o.name.is_empty() {
                o.name = name;
            }
        } else if o.name.is_empty() {
            o.name = h.name;
        }
    }
    out
}

fn obj_id(obj: &ObjectRefOwned) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    obj.name_as_str().hash(&mut h);
    obj.path().as_str().hash(&mut h);
    h.finish()
}

async fn extents(
    conn: &Connection,
    obj: &ObjectRefOwned,
    coord: CoordType,
) -> Option<(i32, i32, i32, i32)> {
    proxy::<ComponentProxy>(conn, obj)
        .await?
        .get_extents(coord)
        .await
        .ok()
}

pub async fn do_action(conn: &Connection, obj: &ObjectRefOwned, index: i32) -> bool {
    match proxy::<ActionProxy>(conn, obj).await {
        Some(p) => p.do_action(index).await.unwrap_or(false),
        None => false,
    }
}

fn focused_window_pid_x11() -> Option<u32> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let atom = |name: &[u8]| Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom);
    let (active, wm_pid) = (atom(b"_NET_ACTIVE_WINDOW")?, atom(b"_NET_WM_PID")?);
    let read = |win, prop, ty: AtomEnum| {
        let reply = conn
            .get_property(false, win, prop, ty, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        Some(u32::from_ne_bytes(reply.value.get(..4)?.try_into().ok()?))
    };
    let win = read(root, active, AtomEnum::WINDOW).filter(|&w| w != 0)?;
    read(win, wm_pid, AtomEnum::CARDINAL)
}

pub fn x11_root_size() -> Option<(i32, i32)> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let s = x11rb::connection::Connection::setup(&conn)
        .roots
        .get(screen)?;
    Some((i32::from(s.width_in_pixels), i32::from(s.height_in_pixels)))
}

use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;
use zbus::{Connection, Proxy};

const KWIN: &str = "org.kde.KWin";
const RECEIVER_PATH: &str = "/focus";
const TIMEOUT: Duration = Duration::from_millis(800);

const SCRIPT: &str = r#"
const w = workspace.activeWindow;
if (w) {
    const c = w.clientGeometry;
    const o = w.output ? w.output.geometry : workspace.activeScreen.geometry;
    const v = workspace.virtualScreenSize || o;
    callDBus("@SERVICE@", "/focus", "org.focus.Receiver", "Report",
        [w.pid, c.x, c.y, c.width, c.height, o.x, o.y, v.width].map(Math.round).join(" "));
}
"#;

#[derive(Debug, Clone, Copy)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct ActiveWindow {
    pub pid: u32,
    pub client: Rect,
    pub output_origin: (i32, i32),
    pub virtual_w: i32,
}

struct Receiver {
    tx: mpsc::Sender<String>,
}

#[zbus::interface(name = "org.focus.Receiver")]
impl Receiver {
    async fn report(&self, payload: String) {
        let _ = self.tx.try_send(payload);
    }
}

pub async fn active_window(conn: &Connection) -> Option<ActiveWindow> {
    let (tx, mut rx) = mpsc::channel(1);
    let server = conn.object_server();
    server.at(RECEIVER_PATH, Receiver { tx }).await.ok()?;
    let result = query(conn, &mut rx).await;
    let _ = server.remove::<Receiver, _>(RECEIVER_PATH).await;
    result
}

async fn query(conn: &Connection, rx: &mut mpsc::Receiver<String>) -> Option<ActiveWindow> {
    let service = conn.unique_name()?.to_string();
    let scripting = Proxy::new(conn, KWIN, "/Scripting", "org.kde.kwin.Scripting")
        .await
        .ok()?;
    let plugin = format!("focus-{}", std::process::id());
    let path = runtime_dir().join(format!("{plugin}.js"));
    std::fs::write(&path, SCRIPT.replace("@SERVICE@", &service)).ok()?;

    let result = tokio::time::timeout(TIMEOUT, async {
        let id: i32 = scripting
            .call("loadScript", &(path.to_str()?, plugin.as_str()))
            .await
            .ok()?;
        let script = format!("/Scripting/Script{id}");
        let script = Proxy::new(conn, KWIN, script.as_str(), "org.kde.kwin.Script")
            .await
            .ok()?;
        script.call::<_, _, ()>("run", &()).await.ok()?;
        parse(&rx.recv().await?)
    })
    .await
    .ok()
    .flatten();

    let _: zbus::Result<bool> = scripting.call("unloadScript", &(plugin.as_str(),)).await;
    let _ = std::fs::remove_file(&path);
    result
}

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from)
}

fn parse(payload: &str) -> Option<ActiveWindow> {
    let mut n = payload.split(' ').map(str::parse::<i32>);
    let mut next = || n.next()?.ok();
    Some(ActiveWindow {
        pid: u32::try_from(next()?).ok()?,
        client: Rect {
            x: next()?,
            y: next()?,
            w: next()?,
            h: next()?,
        },
        output_origin: (next()?, next()?),
        virtual_w: next()?,
    })
}

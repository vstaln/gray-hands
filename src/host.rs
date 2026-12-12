use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use hush_core::Platform;
use hush_engine::{Engine, Leases};
use serde_json::{Value, json};

const IDLE: Duration = Duration::from_secs(600);
const START_LIMIT: Duration = Duration::from_secs(3);

#[cfg(target_os = "linux")]
pub fn socket() -> PathBuf {
    hush_linux::runtime::dir()
        .or_else(|_| {
            let home = std::env::var_os("HOME").ok_or(std::io::ErrorKind::NotFound)?;
            Ok::<_, std::io::Error>(PathBuf::from(home))
        })
        .map(|dir| dir.join("gray-hands.sock"))
        .unwrap_or_else(|_| PathBuf::from(".gray-hands.sock"))
}

#[cfg(not(target_os = "linux"))]
pub fn socket() -> PathBuf {
    std::env::temp_dir().join("gray-hands.sock")
}

fn build() -> String {
    std::env::current_exe()
        .and_then(|exe| exe.metadata())
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(String::new, |since| since.as_nanos().to_string())
}

struct Host<P: Platform> {
    platform: Arc<P>,
    leases: Arc<Leases>,
    build: String,
    path: PathBuf,
    open: AtomicUsize,
    last: Mutex<Instant>,
    outdated: AtomicBool,
}

pub fn serve<P>(platform: P) -> Result<(), String>
where
    P: Platform<Handle: Send> + Send + Sync + 'static,
{
    let path = socket();
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(_) if UnixStream::connect(&path).is_ok() => return Ok(()),
        Err(_) => {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
            UnixListener::bind(&path).map_err(|e| e.to_string())?
        }
    };
    let host = Arc::new(Host {
        platform: Arc::new(platform),
        leases: Arc::new(Leases::default()),
        build: build(),
        path,
        open: AtomicUsize::new(0),
        last: Mutex::new(Instant::now()),
        outdated: AtomicBool::new(false),
    });
    watch_idle(Arc::clone(&host));
    let accepting = thread::Builder::new()
        .name("hands-accept".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                host.open.fetch_add(1, Ordering::SeqCst);
                let session = Arc::clone(&host);
                let spawned =
                    thread::Builder::new()
                        .name("hands-session".into())
                        .spawn(move || {
                            handle(&session, stream);
                            closed(&session);
                        });
                if spawned.is_err() {
                    closed(&host);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    {
        let _ = accepting;
        hush_macos::serve_main_thread()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = accepting.join();
        Ok(())
    }
}

fn closed<P: Platform>(host: &Host<P>) {
    *host.last.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    let left = host.open.fetch_sub(1, Ordering::SeqCst) - 1;
    if left == 0 && host.outdated.load(Ordering::SeqCst) {
        exit(&host.path);
    }
}

fn handle<P>(host: &Host<P>, stream: UnixStream)
where
    P: Platform<Handle: Send> + Send + Sync + 'static,
{
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let hello: Value = match reader.read_line(&mut line) {
        Ok(n) if n > 0 => serde_json::from_str(&line).unwrap_or(Value::Null),
        _ => return,
    };
    if hello["build"].as_str() != Some(host.build.as_str()) {
        if host.open.load(Ordering::SeqCst) == 1 {
            let _ = writeln!(writer, "{}", json!({"restart": true}));
            exit(&host.path);
        }
        host.outdated.store(true, Ordering::SeqCst);
    }
    if writeln!(writer, "{}", json!({"ok": true})).is_err() {
        return;
    }
    let agent = hello["agent"].as_str().unwrap_or("another gray session");
    let mut engine = Engine::new(Arc::clone(&host.platform));
    engine.share_windows(host.leases.holder(agent));
    for line in reader.lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let reply = match crate::limits() {
            Ok(limits) => {
                engine.set_limits(limits);
                crate::hush::call(
                    &mut engine,
                    request["name"].as_str().unwrap_or(""),
                    &request["args"],
                )
            }
            Err(e) => json!({"content": e, "is_error": true}),
        };
        if writeln!(writer, "{reply}").is_err() {
            return;
        }
    }
}

fn watch_idle<P: Platform + Send + Sync + 'static>(host: Arc<Host<P>>)
where
    P::Handle: Send,
{
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(5));
            let idle = host
                .last
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .elapsed();
            if host.open.load(Ordering::SeqCst) == 0 && idle >= IDLE {
                exit(&host.path);
            }
        }
    });
}

fn exit(path: &PathBuf) -> ! {
    let _ = std::fs::remove_file(path);
    #[cfg(target_os = "macos")]
    hush_macos::release_lane();
    std::process::exit(0)
}

#[derive(Default)]
pub struct Client {
    conn: Option<(BufReader<UnixStream>, UnixStream)>,
    had: bool,
}

impl Client {
    pub fn call(&mut self, agent: &str, name: &str, args: &Value) -> Option<Value> {
        let request = json!({"name": name, "args": args}).to_string();
        let mut sent = self
            .conn
            .as_mut()
            .is_some_and(|(_, w)| writeln!(w, "{request}").is_ok());
        let mut renewed = false;
        if !sent {
            let (r, mut w) = open(agent)?;
            sent = writeln!(w, "{request}").is_ok();
            renewed = self.had;
            self.conn = Some((r, w));
            self.had = true;
        }
        if !sent {
            self.conn = None;
            return None;
        }
        let (r, _) = self.conn.as_mut()?;
        let mut line = String::new();
        let mut reply = match r.read_line(&mut line) {
            Ok(n) if n > 0 => serde_json::from_str::<Value>(&line).unwrap_or_else(|e| {
                json!({"content": format!("bad reply from the Gray Hands host: {e}"), "is_error": true})
            }),
            _ => {
                self.conn = None;
                json!({"content": "lost the Gray Hands host's reply; the steps may have run, so observe before repeating them", "is_error": true})
            }
        };
        if renewed && let Some(c) = reply.get("content").and_then(Value::as_str) {
            reply["content"] = Value::String(format!(
                "# the Gray Hands host restarted: refs from before are gone, observe again\n{c}"
            ));
        }
        Some(reply)
    }
}

fn open(agent: &str) -> Option<(BufReader<UnixStream>, UnixStream)> {
    let hello = json!({"build": build(), "agent": agent}).to_string();
    for _ in 0..2 {
        let mut stream = match UnixStream::connect(socket()) {
            Ok(stream) => stream,
            Err(_) => start()?,
        };
        writeln!(stream, "{hello}").ok()?;
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let reply: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        if reply["restart"].as_bool() == Some(true) {
            wait_until_gone();
            continue;
        }
        if reply["ok"].as_bool() == Some(true) {
            return Some((reader, stream));
        }
        return None;
    }
    None
}

fn start() -> Option<UnixStream> {
    let exe = std::env::current_exe().ok()?;
    Command::new(exe)
        .arg("host")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + START_LIMIT;
    loop {
        if let Ok(stream) = UnixStream::connect(socket()) {
            return Some(stream);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_until_gone() {
    let deadline = Instant::now() + START_LIMIT;
    while UnixStream::connect(socket()).is_ok() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
}

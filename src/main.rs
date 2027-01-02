//! hands — Gray Hands, computer use: accessibility outlines, batched steps
//! and diffs through the Hush engine, with screenshot + click + type + key
//! on the real screen as the fallback.

mod browser;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod host;
mod hush;
#[cfg(target_os = "linux")]
mod office;
mod parts;
mod phone;
mod profiles;
mod session;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod signals;

use serde_json::{Value, json};
use std::io::BufRead;
use std::process::{Command, Stdio};

const NAME: &str = "hands";

const PARTS: &[parts::Part] = &[
    parts::Part {
        name: "browser",
        default: false,
        description: "read, screenshot or print a web page with a headless browser",
    },
    parts::Part {
        name: profiles::PART,
        default: false,
        description: "work in Brave, Chrome and others, in profiles where you sign in once",
    },
];

fn manifest(parts: &parts::Parts) -> Value {
    let bg = json!({"type": "string", "description": "Act in this app's window in the background (window points)"});
    let mut tools = hush::tools();
    tools.extend([
        json!({"name": "desktop_shot", "label": "Screenshot", "preview": "{app} · {path}",
         "description": "Screenshot the screen (or a region) for apps without accessibility; with app, just its window.",
         "parameters": {"type": "object", "properties": {
            "app": bg, "path": {"type": "string"},
            "x": {"type": "integer"}, "y": {"type": "integer"},
            "w": {"type": "integer"}, "h": {"type": "integer"}}}}),
        json!({"name": "desktop_click", "label": "Clicked", "preview": "{x}, {y} · {button} · {app}",
         "description": "Click at coordinates (button: left|middle|right, clicks N), for canvases and games.",
         "parameters": {"type": "object", "properties": {
            "x": {"type": "integer"}, "y": {"type": "integer"},
            "button": {"type": "string"}, "clicks": {"type": "integer"}, "app": bg},
         "required": ["x","y"]}}),
        json!({"name": "desktop_type", "label": "Typed", "preview": "{text|firstline} · {key} · {app}",
         "description": "Type text at the focus, then optionally press a key chord.",
         "parameters": {"type": "object", "properties": {
            "text": {"type": "string"}, "key": {"type": "string"}, "app": bg},
         "required": ["text"]}}),
        json!({"name": "desktop_key", "label": "Pressed", "preview": "{key} · {app}",
         "description": "Press a key or chord ('ctrl+s', 'Return', 'alt+Tab').",
         "parameters": {"type": "object", "properties": {
            "key": {"type": "string"}, "app": bg}, "required": ["key"]}}),
        json!({"name": "desktop_windows", "label": "Listed windows",
         "description": "List the windows on the user's screen.",
         "parameters": {"type": "object", "properties": {}}}),
    ]);
    tools.extend(phone::tools());
    let mut m = json!({
        "name": NAME, "display_name": "Hands",
        "version": env!("CARGO_PKG_VERSION"), "protocol": "1.1",
        "tools": tools,
        "description": "see and control apps on this computer and an Android phone",
        "commands": ["/hands"], "subcommands": ["hands"],
        "command_descriptions": {"/hands": "see and act on apps on this computer and an Android phone"},
        "parts": parts.manifest(PARTS),
        "capabilities": ["host.ask"],
    });
    if parts.on("browser") {
        let part = browser::manifest();
        for key in ["tools", "commands", "subcommands"] {
            if let (Some(all), Some(more)) = (m[key].as_array_mut(), part[key].as_array()) {
                all.extend(more.iter().cloned());
            }
        }
        m["command_descriptions"]["/browser"] = part["command_descriptions"]["/browser"].clone();
    }
    if parts.on(profiles::PART) {
        if let Some(all) = m["tools"].as_array_mut() {
            all.extend(profiles::tools());
        }
        m["pages"] = json!([profiles::page()]);
    }
    m
}

fn have(b: &str) -> bool {
    #[cfg(windows)]
    let mut probe = {
        let mut c = Command::new("where");
        c.arg(b);
        c
    };
    #[cfg(not(windows))]
    let mut probe = {
        let mut c = Command::new("sh");
        c.args(["-c", &format!("command -v {b}")]);
        c
    };
    probe
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}
fn is_macos() -> bool {
    cfg!(target_os = "macos")
}
fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn state_dir() -> std::path::PathBuf {
    let home = std::env::var_os("GRAY_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".gray")))
        .or_else(|| {
            std::env::var_os("USERPROFILE").map(|h| std::path::PathBuf::from(h).join(".gray"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join("hands")
}

fn run(b: &str, args: &[String]) -> Result<String, String> {
    let o = Command::new(b)
        .args(args)
        .output()
        .map_err(|e| format!("{b}: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).to_string())
    } else {
        Err(format!(
            "{b}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

// xdotool exits 0 on unknown keys while warning on stderr — surface it.
fn run_checked(b: &str, args: &[String]) -> Result<String, String> {
    let o = Command::new(b)
        .args(args)
        .output()
        .map_err(|e| format!("{b}: {e}"))?;
    let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
    if !o.status.success() {
        return Err(format!("{b}: {stderr}"));
    }
    if !stderr.is_empty() {
        return Err(stderr);
    }
    Ok(String::from_utf8_lossy(&o.stdout).to_string())
}

fn shot(a: &Value) -> Result<Value, String> {
    let dir = state_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = a["path"].as_str().map(str::to_string).unwrap_or_else(|| {
        dir.join(format!(
            "screen-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        ))
        .display()
        .to_string()
    });
    if is_macos() {
        let mut args = vec!["-x".to_string()];
        if let (Some(x), Some(y), Some(w), Some(h)) = (
            a["x"].as_i64(),
            a["y"].as_i64(),
            a["w"].as_i64(),
            a["h"].as_i64(),
        ) {
            args.push("-R".into());
            args.push(format!("{x},{y},{w},{h}"));
        }
        args.push(path.clone());
        run("screencapture", &args)?;
    } else if wayland() && have("grim") {
        let mut args = vec![];
        if let (Some(x), Some(y), Some(w), Some(h)) = (
            a["x"].as_i64(),
            a["y"].as_i64(),
            a["w"].as_i64(),
            a["h"].as_i64(),
        ) {
            args.push("-g".into());
            args.push(format!("{x},{y} {w}x{h}"));
        }
        args.push(path.clone());
        run("grim", &args)?;
    } else if have("import") {
        let mut args = vec!["-window".to_string(), "root".to_string()];
        if let (Some(x), Some(y), Some(w), Some(h)) = (
            a["x"].as_i64(),
            a["y"].as_i64(),
            a["w"].as_i64(),
            a["h"].as_i64(),
        ) {
            args.push("-crop".into());
            args.push(format!("{w}x{h}+{x}+{y}"));
        }
        args.push(path.clone());
        run("import", &args)?;
    } else if have("scrot") {
        run("scrot", std::slice::from_ref(&path))?;
    } else {
        return Err(
            "no screenshot backend — install scrot/imagemagick (X11), grim (Wayland), or use macOS"
                .into(),
        );
    }
    let png = std::fs::read(&path).map_err(|_| "backend produced no image".to_string())?;
    if png.len() > 7 << 20 {
        return Ok(
            json!({"content": format!("screenshot → {path} (too big to attach; crop with x,y,w,h)")}),
        );
    }
    Ok(json!({"content": format!("screenshot → {path}"),
              "images": [{"mime": "image/png", "data_base64": hush::base64(&png)}]}))
}

fn click(a: &Value) -> Result<String, String> {
    let x = a["x"].as_i64().ok_or("x required")?;
    let y = a["y"].as_i64().ok_or("y required")?;
    let n = a["clicks"].as_u64().unwrap_or(1).to_string();
    let btn = match a["button"].as_str().unwrap_or("left") {
        "middle" => "2",
        "right" => "3",
        _ => "1",
    }
    .to_string();
    if is_macos() {
        if have("cliclick") {
            run("cliclick", &[format!("c:{x},{y}")])?;
        } else {
            run(
                "osascript",
                &[
                    "-e".into(),
                    format!("tell application \"System Events\" to click at {{{x}, {y}}}"),
                ],
            )?;
        }
    } else if have("xdotool") {
        run(
            "xdotool",
            &[
                "mousemove".into(),
                x.to_string(),
                y.to_string(),
                "click".into(),
                "--repeat".into(),
                n,
                btn,
            ],
        )?;
    } else if wayland() && have("wtype") {
        return Err("wtype can't click — pair Gray Hands with ydotool for input on Wayland".into());
    } else {
        return Err("no input backend — install xdotool (X11) or cliclick (macOS)".into());
    }
    Ok(format!("clicked {x},{y}"))
}

fn type_text(a: &Value) -> Result<String, String> {
    let text = a["text"].as_str().ok_or("text required")?;
    if is_macos() {
        run(
            "osascript",
            &[
                "-e".into(),
                format!(
                    "tell application \"System Events\" to keystroke {}",
                    serde_json::to_string(&json!(text)).unwrap_or_else(|_| "\"\"".into())
                ),
            ],
        )?;
    } else if have("xdotool") {
        run(
            "xdotool",
            &["type".into(), "--delay".into(), "18".into(), text.into()],
        )?;
    } else if have("wtype") {
        run("wtype", &[text.into()])?;
    } else {
        return Err("no typing backend — xdotool (X11) / wtype (Wayland) / macOS".into());
    }
    if let Some(k) = a["key"].as_str() {
        key(&json!({"key": k}))?;
    }
    Ok(format!("typed {} chars", text.chars().count()))
}

fn key(a: &Value) -> Result<String, String> {
    let k = a["key"].as_str().ok_or("key required")?;
    if is_macos() {
        // chords like "cmd+s" → keystroke "s" using {command down};
        // bare keys map to key codes for the common names.
        let (mods, key) = {
            let parts: Vec<&str> = k.split('+').collect();
            let (m, k) = parts.split_at(parts.len().saturating_sub(1));
            (m.to_vec(), k.first().copied().unwrap_or(""))
        };
        let named: &[(&str, u32)] = &[
            ("Return", 36),
            ("Enter", 36),
            ("Escape", 53),
            ("esc", 53),
            ("Tab", 48),
            ("Delete", 51),
            ("BackSpace", 51),
            ("space", 49),
            ("Left", 123),
            ("Right", 124),
            ("Down", 125),
            ("Up", 126),
        ];
        let modifier = |m: &str| match m {
            "ctrl" | "control" => Some("control down"),
            "alt" | "opt" | "option" => Some("option down"),
            "shift" => Some("shift down"),
            "cmd" | "command" | "super" => Some("command down"),
            _ => None,
        };
        let script =
            if let Some((_, code)) = named.iter().find(|(n, _)| n.eq_ignore_ascii_case(key)) {
                if mods.is_empty() {
                    format!("tell application \"System Events\" to key code {code}")
                } else {
                    let ms: Vec<&str> = mods.iter().filter_map(|m| modifier(m)).collect();
                    format!(
                        "tell application \"System Events\" to key code {code} using {{{}}}",
                        ms.join(", ")
                    )
                }
            } else {
                let ms: Vec<&str> = mods.iter().filter_map(|m| modifier(m)).collect();
                if ms.is_empty() {
                    format!(
                        "tell application \"System Events\" to keystroke {}",
                        serde_json::to_string(&json!(key)).unwrap()
                    )
                } else {
                    format!(
                        "tell application \"System Events\" to keystroke {} using {{{}}}",
                        serde_json::to_string(&json!(key)).unwrap(),
                        ms.join(", ")
                    )
                }
            };
        run("osascript", &["-e".into(), script])?;
    } else if have("xdotool") {
        run_checked("xdotool", &["key".into(), k.into()])?;
    } else if have("wtype") && !k.contains('+') {
        run("wtype", &["-k".into(), k.into()])?;
    } else {
        return Err("no key backend".into());
    }
    Ok(format!("pressed {k}"))
}

fn windows() -> Result<String, String> {
    if is_macos() {
        return run("osascript", &["-e".into(),
            "tell application \"System Events\" to get name of (processes where visible is true)".into()]);
    }
    if have("xdotool") {
        return run(
            "xdotool",
            &[
                "search".into(),
                "--onlyvisible".into(),
                "--name".into(),
                ".".into(),
                "getwindowname".into(),
                "%@".into(),
            ],
        );
    }
    if have("wmctrl") {
        return run("wmctrl", &["-lG".into()]);
    }
    Err("no window backend — install xdotool or wmctrl".into())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn limits() -> Result<hush_core::Limits, String> {
    let path = [state_dir(), state_dir().with_file_name("desktop")]
        .into_iter()
        .map(|dir| dir.join("limits"))
        .find(|p| p.exists())
        .unwrap_or_else(|| state_dir().join("limits"));
    match std::fs::read_to_string(&path) {
        Ok(text) => hush_core::Limits::parse(&text).map_err(|mistake| {
            format!(
                "{} has a mistake, so Gray Hands won't run until it's fixed: {mistake}",
                path.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(hush_core::Limits::default()),
        Err(e) => Err(format!("couldn't read {}: {e}", path.display())),
    }
}

fn background(name: &str, a: &Value) -> Option<Result<(&'static str, Value), String>> {
    let app = a["app"].as_str().filter(|s| !s.is_empty())?;
    let act = |steps: Vec<String>| Ok(("desktop_act", json!({"app": app, "steps": steps})));
    Some(match name {
        "desktop_shot" if ["x", "y", "w", "h"].iter().any(|k| a.get(*k).is_some()) => Err(
            "x,y,w,h crop the screen; for part of an app's window use desktop_see with a ref"
                .into(),
        ),
        "desktop_shot" => Ok(("desktop_see", json!({"app": app}))),
        "desktop_click" => {
            let (Some(x), Some(y)) = (a["x"].as_f64(), a["y"].as_f64()) else {
                return Some(Err("x and y required".into()));
            };
            let clicks = a["clicks"].as_u64().unwrap_or(1).clamp(1, 10);
            let verb = match (a["button"].as_str().unwrap_or("left"), clicks) {
                ("middle", _) => {
                    return Some(Err("middle clicks only work on the screen; drop app".into()));
                }
                ("right", _) => "right",
                (_, 2) => "double",
                _ => "click",
            };
            let n = if verb == "double" { 1 } else { clicks };
            act((0..n).map(|_| format!("{verb} {x},{y}")).collect())
        }
        "desktop_type" => {
            let Some(text) = a["text"].as_str() else {
                return Some(Err("text required".into()));
            };
            let mut steps = vec![format!("type {}", hush::quote(text))];
            if let Some(k) = a["key"].as_str().filter(|k| !k.is_empty()) {
                steps.push(format!("key {k}"));
            }
            act(steps)
        }
        "desktop_key" => match a["key"].as_str() {
            Some(k) => act(vec![format!("key {k}")]),
            None => Err("key required".into()),
        },
        _ => return None,
    })
}

#[cfg(target_os = "linux")]
type Os = hush_linux::LinuxPlatform;
#[cfg(target_os = "macos")]
type Os = hush_macos::MacPlatform;

#[cfg(target_os = "linux")]
fn platform() -> Result<Os, String> {
    Ok(hush_linux::LinuxPlatform::new())
}

#[cfg(target_os = "macos")]
fn platform() -> Result<Os, String> {
    if let Ok(program) = std::env::current_exe() {
        hush_macos::use_lane_program(program);
    }
    hush_macos::MacPlatform::new().map_err(|e| e.to_string())
}

#[derive(Default)]
struct Desk {
    agent: String,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    client: host::Client,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    local: Option<hush_engine::Engine<Os>>,
}

impl Desk {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn call(&mut self, name: &str, args: &Value) -> Value {
        let agent = if self.agent.is_empty() {
            "another gray session"
        } else {
            &self.agent
        };
        if std::env::var_os("GRAY_HANDS_NO_HOST").is_none()
            && let Some(reply) = self.client.call(agent, name, args)
        {
            return reply;
        }
        let engine = match &mut self.local {
            Some(engine) => engine,
            None => match platform() {
                Ok(p) => self.local.insert(hush_engine::Engine::new(p)),
                Err(e) => return json!({"content": e, "is_error": true}),
            },
        };
        match limits() {
            Ok(l) => engine.set_limits(l),
            Err(e) => return json!({"content": e, "is_error": true}),
        }
        hush::call(engine, name, args)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn call(&mut self, name: &str, _args: &Value) -> Value {
        json!({"content": format!("{name}: no accessibility backend here; the Gray Hands engine runs on Linux and macOS"), "is_error": true})
    }
}

fn tool(desk: &mut Desk, name: &str, args: &Value, parts: &parts::Parts) -> Value {
    if name.starts_with("browser_") && parts.on("browser") {
        return browser::tool(name, args);
    }
    if name.starts_with("device_") {
        return json!({"result": phone::call(name, args)});
    }
    if hush::TOOLS.contains(&name) {
        return json!({"result": desk.call(name, args)});
    }
    match background(name, args) {
        Some(Ok((routed, a))) => return json!({"result": desk.call(routed, &a)}),
        Some(Err(e)) => return json!({"result": {"content": e, "is_error": true}}),
        None => {}
    }
    if cfg!(windows) {
        return json!({"result": {"content": format!(
            "{name}: no Windows backend — Gray Hands needs Linux (X11/Wayland) or macOS"),
            "is_error": true}});
    }
    let r = match name {
        "desktop_shot" => shot(args),
        "desktop_click" => click(args).map(|v| json!({"content": v})),
        "desktop_type" => type_text(args).map(|v| json!({"content": v})),
        "desktop_key" => key(args).map(|v| json!({"content": v})),
        "desktop_windows" => windows().map(|v| json!({"content": v})),
        t => Err(format!("unknown tool {t}")),
    };
    match r {
        Ok(v) => json!({"result": v}),
        Err(e) => json!({"result": {"content": e, "is_error": true}}),
    }
}

fn status() -> String {
    format!(
        "Gray Hands\n  os: {}\n  shot: {}\n  input: {}",
        if is_macos() {
            "macOS"
        } else if cfg!(windows) {
            "Windows"
        } else if wayland() {
            "Linux/Wayland"
        } else {
            "Linux/X11?"
        },
        if is_macos() {
            "screencapture"
        } else if have("grim") {
            "grim"
        } else if have("import") {
            "import"
        } else if have("scrot") {
            "scrot"
        } else {
            "NONE"
        },
        if is_macos() {
            if have("cliclick") {
                "cliclick"
            } else {
                "osascript"
            }
        } else if have("xdotool") {
            "xdotool"
        } else if have("wtype") {
            "wtype"
        } else {
            "NONE"
        }
    )
}

fn usage() -> String {
    format!(
        "Gray Hands\n  \
        hands session APP       Sonnet 5.5 High, one task per line; /quit to exit\n  \
        hands status            backend probe\n  \
        hands windows           list visible windows\n  \
        hands shot [path]       screenshot → PNG path\n  \
        hands click <x> <y>     click coordinates\n  \
        hands type <text>       type at focus\n  \
        hands key <chord>       press key (ctrl+s, Return, alt+Tab)\n  \
        hands phone VERB        Android phone: ui, status, apps, screenshot, tap, swipe, press, launch, type, run\n  \
        hands profiles          browser profiles: add, open, bots, forget, delete\n\n{}",
        status()
    )
}

fn cli(argv: &[String]) -> Result<String, String> {
    match argv.first().map(String::as_str) {
        None | Some("status") => Ok(status()),
        Some("phone") => phone::cli(&argv[1..]),
        Some("profiles") => profiles::cli(&argv[1..]),
        Some("windows") => windows(),
        Some("shot") | Some("screenshot") => {
            let a = match argv.get(1) {
                Some(p) => json!({"path": p}),
                None => json!({}),
            };
            shot(&a).map(|v| v["content"].as_str().unwrap_or("done").to_string())
        }
        Some("click") => {
            let (x, y) = (
                argv.get(1).and_then(|s| s.parse::<i64>().ok()),
                argv.get(2).and_then(|s| s.parse::<i64>().ok()),
            );
            match (x, y) {
                (Some(x), Some(y)) => click(&json!({"x": x, "y": y})),
                _ => Err("usage: hands click <x> <y>".into()),
            }
        }
        Some("type") => {
            let text = argv[1..].join(" ");
            if text.is_empty() {
                return Err("usage: hands type <text>".into());
            }
            type_text(&json!({"text": text}))
        }
        Some("key") => {
            let k = argv.get(1).ok_or("usage: hands key <chord>")?;
            key(&json!({"key": k}))
        }
        Some("-h" | "--help" | "help") => Ok(usage()),
        Some(other) => Err(format!("unknown verb {other}\n{}", usage())),
    }
}

fn sidecar() -> std::io::Result<()> {
    let stdin = std::io::stdin();
    let mut desk = Desk::default();
    let mut browsing = profiles::Browsing::default();
    let parts = parts::Parts::load(NAME, PARTS);
    for line in stdin.lock().lines() {
        let line = line?;
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = v["method"].as_str().unwrap_or("");
        match v.get("id").cloned() {
            None if method == "plugin/shutdown" => return Ok(()),
            None if method == "tool/cancel" => browsing.cancel(),
            None => {}
            Some(_) if method.is_empty() => browsing.answered(&v),
            Some(id)
                if method == "tool/call"
                    && parts.on(profiles::PART)
                    && profiles::owns(v["params"]["name"].as_str().unwrap_or("")) =>
            {
                let name = v["params"]["name"].as_str().unwrap_or("");
                browsing.call(id, name, &v["params"]["args"]);
            }
            Some(id) => {
                let reply = if method == "plugin/manifest" {
                    json!({"id": id, "result": manifest(&parts)})
                } else if method == "tool/call" {
                    if desk.agent.is_empty()
                        && let Some(sid) = v["params"]["session"]["id"].as_str()
                    {
                        desk.agent = format!("gray session {}", &sid[..sid.len().min(8)]);
                    }
                    let mut r = tool(
                        &mut desk,
                        v["params"]["name"].as_str().unwrap_or(""),
                        &v["params"]["args"],
                        &parts,
                    );
                    r["id"] = id;
                    r
                } else if method == "command/run" {
                    let argv: Vec<String> = v["params"]["argv"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let text = if v["params"]["name"] == "/browser" && parts.on("browser") {
                        browser::cli(&argv)
                    } else {
                        cli(&argv)
                    }
                    .unwrap_or_else(|e| e);
                    json!({"id": id, "result": {"text": text}})
                } else {
                    json!({"id": id, "error": {"code": -32601,
                        "message": format!("method not found: {method}")}})
                };
                profiles::say(&reply);
            }
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<String> = match args.first().map(String::as_str) {
        Some("hands") => args[1..].to_vec(),
        _ => args,
    };
    match args.first().map(String::as_str) {
        Some("manifest") => {
            println!("{}", manifest(&parts::Parts::load(NAME, PARTS)));
        }
        // `gray browser fetch …` reaches a merged plugin with the part's name
        // in front.
        Some("browser") if parts::Parts::load(NAME, PARTS).on("browser") => {
            match browser::cli(&args[1..]) {
                Ok(t) => println!("{t}"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Some("sidecar") => {
            let _ = sidecar();
        }
        Some("status") => println!("{}", status()),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some("host") => {
            signals::clean_up_on_exit();
            if let Err(e) = platform().and_then(host::serve) {
                eprintln!("hands host: {e}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "macos")]
        Some("lane-display") => {
            if let Err(e) = hush_macos::serve_lane_display() {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        Some("-h" | "--help" | "help") => println!("{}", usage()),
        Some("session") => {
            if let Err(e) = args
                .get(1)
                .filter(|_| args.len() == 2)
                .ok_or_else(|| "usage: gray hands session APP".to_string())
                .and_then(|app| session::session(app))
            {
                eprintln!("{e}");
                std::process::exit(1)
            }
        }
        _ => {
            if args.is_empty() {
                if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                    println!("{}", status());
                    return;
                }
                let _ = sidecar();
                return;
            }
            match cli(&args) {
                Ok(t) => println!("{t}"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &Value) -> Vec<&str> {
        let list = v.as_array().into_iter().flatten();
        list.filter_map(|t| t["name"].as_str().or(t.as_str()))
            .collect()
    }

    #[test]
    fn the_browser_is_offered_only_while_its_part_is_on() {
        let off = manifest(&parts::Parts::with(&[]));
        assert!(
            !names(&off["tools"])
                .iter()
                .any(|t| t.starts_with("browser"))
        );
        assert_eq!(off["commands"], json!(["/hands"]));
        assert_eq!(off["parts"][0]["default"], false);
        let on = manifest(&parts::Parts::with(&["browser"]));
        for tool in ["browser_fetch", "browser_shot", "browser_pdf"] {
            assert!(names(&on["tools"]).contains(&tool));
        }
        assert_eq!(on["commands"], json!(["/hands", "/browser"]));
        assert_eq!(on["subcommands"], json!(["hands", "browser"]));
    }

    #[test]
    fn browser_calls_reach_the_part() {
        let args = json!({"url": "--version"});
        let mut desk = Desk::default();
        let on = tool(
            &mut desk,
            "browser_nope",
            &args,
            &parts::Parts::with(&["browser"]),
        );
        assert_eq!(on["result"]["content"], "unknown tool browser_nope");
        let m = browser::manifest();
        assert_eq!(names(&m["tools"]).len(), 3);
    }
}

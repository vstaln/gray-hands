#[cfg(any(target_os = "linux", target_os = "macos"))]
use hush_core::{Platform, Ref};
use hush_core::{step, timeline};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use hush_engine::{Engine, ObserveOptions};
use serde_json::{Value, json};

pub const TOOLS: [&str; 5] = [
    "desktop_apps",
    "desktop_observe",
    "desktop_act",
    "desktop_see",
    "desktop_timeline",
];

pub fn tools() -> Vec<Value> {
    let app = json!({"type": "string", "description": "App name or pid"});
    let window = json!({"type": "string", "description": "Part of a window title"});
    vec![
        json!({"name": "desktop_apps", "label": "Apps", "preview": "{query}",
            "description": "List running apps, or find running and installed apps by name.",
            "parameters": {"type": "object", "properties": {"query": {"type": "string"}}}}),
        json!({"name": "desktop_observe", "label": "Observed", "preview": "{app} · {window} · {focus}",
            "description": "Inspect an unfamiliar window. For known controls use desktop_act directly. Returns refs like b3 or t1 for \
                desktop_act. Later calls return only what changed; long parts are folded, pass focus to open one. \
                An installed app named exactly starts in the background.",
            "parameters": {"type": "object", "properties": {
                "app": app, "window": window,
                "focus": {"type": "string", "description": "A ref: only this part, unfolded"},
                "full": {"type": "boolean", "description": "The whole outline instead of changes"}},
                "required": ["app"]}}),
        json!({"name": "desktop_act", "label": "Acted", "preview": "{app}\n{steps}",
            "description": format!("Batch known, unambiguous controls directly without observing first, e.g. click Settings. \
                Runs in the background without touching focus, pointer or clipboard. Waits for each step; stops at the first \
                failure and returns changes. Inspect first if the target or state is uncertain. Steps: {}", step::SYNTAX),
            "parameters": {"type": "object", "properties": {
                "app": app, "steps": {"type": "array", "items": {"type": "string"}}, "window": window,
                "see": {"type": "boolean", "description": "Also return a screenshot after the steps"}},
                "required": ["app", "steps"]}}),
        json!({"name": "desktop_see", "label": "Saw", "preview": "{app} · {ref}",
            "description": "Screenshot of an app's window, or of one element by ref, for what the outline can't \
                show: canvases, images, charts.",
            "parameters": {"type": "object", "properties": {
                "app": app, "window": window, "ref": {"type": "string"},
                "width": {"type": "integer", "description": "Max width in pixels (default 960)"}},
                "required": ["app"]}}),
        json!({"name": "desktop_timeline", "label": "Played", "preview": "{app}",
            "description": format!("Play key and pointer events on a millisecond schedule in an app's window, in \
                the background: music, games, drags, holds. {}", timeline::SYNTAX),
            "parameters": {"type": "object", "properties": {
                "app": app, "events": {"type": "array", "items": {"type": "string"}}, "window": window},
                "required": ["app", "events"]}}),
    ]
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn call<P: Platform>(engine: &mut Engine<P>, name: &str, args: &Value) -> Value {
    match run(engine, name, args) {
        Ok(v) => v,
        Err(e) => json!({"content": e, "is_error": true}),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn text(s: String) -> Result<Value, String> {
    let s = if s.trim().is_empty() {
        "done".to_owned()
    } else {
        s
    };
    Ok(json!({"content": s}))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn picture(jpeg: &[u8]) -> Value {
    json!({"mime": "image/jpeg", "data_base64": base64(jpeg)})
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run<P: Platform>(engine: &mut Engine<P>, name: &str, args: &Value) -> Result<Value, String> {
    let string = |key: &str| args.get(key).and_then(Value::as_str);
    let flag = |key: &str| args.get(key).and_then(Value::as_bool) == Some(true);
    let app = || string("app").ok_or_else(|| "app is required".to_owned());
    let reference = |key: &str| -> Result<Option<Ref>, String> {
        string(key)
            .map(|r| Ref::parse(r).ok_or_else(|| format!("{key} must be a ref like b3, got '{r}'")))
            .transpose()
    };
    match name {
        "desktop_apps" => text(engine.apps(string("query")).map_err(|e| e.to_string())?),
        "desktop_observe" => {
            let options = ObserveOptions {
                window: string("window"),
                focus: reference("focus")?,
                full: flag("full"),
            };
            text(engine.observe(app()?, options).map_err(|e| e.to_string())?)
        }
        "desktop_act" => {
            let steps = strings(args, "steps")?;
            let report = engine
                .act(app()?, string("window"), &steps)
                .map_err(|e| e.to_string())?;
            if !flag("see") {
                return text(report);
            }
            match engine.see_scaled(app()?, string("window"), None, 960) {
                Ok((image, scale)) => Ok(json!({
                    "content": report + &scale_note(scale),
                    "images": [picture(&image.jpeg)]
                })),
                Err(error) => text(format!("{report}# no screenshot: {error}\n")),
            }
        }
        "desktop_timeline" => {
            let events = strings(args, "events")?;
            text(
                engine
                    .timeline(app()?, string("window"), &events)
                    .map_err(|e| e.to_string())?,
            )
        }
        "desktop_see" => {
            let width = args
                .get("width")
                .and_then(Value::as_u64)
                .map_or(960, |w| w.clamp(200, 3840) as u32);
            let (image, scale) = engine
                .see_scaled(app()?, string("window"), reference("ref")?, width)
                .map_err(|e| e.to_string())?;
            let note = scale_note(scale);
            let content = if note.is_empty() {
                format!("{} · {}x{}", app()?, image.width, image.height)
            } else {
                note
            };
            Ok(json!({"content": content, "images": [picture(&image.jpeg)]}))
        }
        other => Err(format!("unknown tool '{other}'")),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn scale_note(scale: f64) -> String {
    if (scale - 1.0).abs() < 0.01 {
        String::new()
    } else {
        format!("# 1 pixel of this picture is {scale:.2} window points: click X,Y takes points\n")
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn strings(args: &Value, key: &str) -> Result<Vec<String>, String> {
    args.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{key} must be a list of strings"))?
        .iter()
        .map(|s| {
            s.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("each of {key} must be a string"))
        })
        .collect()
}

pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

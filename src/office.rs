use std::{fs, process::Command};
fn tool(args: &[&str]) -> Result<String, String> {
    let out = Command::new("xdotool")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("Office window unavailable".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
pub fn target(app: &str) -> Result<String, String> {
    let pid = app.parse::<u32>().map_err(|_| "Office needs a PID")?;
    let dir = hush_linux::runtime::dir().map_err(|e| e.to_string())?;
    let lane = fs::read_to_string(dir.join("hush/lane-display"))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .ok_or("No private display")?;
    if std::env::var("DISPLAY").unwrap_or_default() != format!(":{lane}")
        || !crate::limits()?.is_empty()
        || fs::read_link(format!("/proc/{pid}/exe")).ok().as_deref()
            != Some(std::path::Path::new(
                "/usr/lib/libreoffice/program/soffice.bin",
            ))
    {
        return Err("Office fallback requires an unrestricted private lane".into());
    }
    let w = tool(&["getwindowfocus"])?;
    let title = tool(&["getwindowname", &w])?;
    if tool(&["getwindowpid", &w])? != app
        || !(title.ends_with("LibreOffice Writer") || title.ends_with("LibreOffice Calc"))
    {
        return Err("Not a focused Office document".into());
    }
    Ok(format!("{w} {}", title.trim_start_matches('*')))
}
pub fn execute(app: &str, bound: &str, mut steps: Vec<String>) -> Result<String, String> {
    if steps.is_empty() || steps.len() > 24 {
        return Err("No bounded keyboard plan".into());
    }
    for s in &mut steps {
        if !s.starts_with("key ") && !s.starts_with("type ") {
            *s = format!("key {s}");
        }
    }
    for (index, s) in steps.iter().enumerate() {
        if let Some(k) = s.strip_prefix("key ") {
            if !matches!(
                k,
                "ctrl+Home"
                    | "ctrl+End"
                    | "ctrl+f"
                    | "Home"
                    | "End"
                    | "Left"
                    | "Right"
                    | "Up"
                    | "Down"
                    | "Return"
                    | "Escape"
                    | "Tab"
                    | "ctrl+Right"
                    | "ctrl+Left"
                    | "ctrl+shift+Right"
                    | "ctrl+shift+Left"
                    | "shift+Right"
                    | "shift+Left"
                    | "F2"
            ) && !(k == "ctrl+s" && index + 1 == steps.len())
            {
                return Err("Unsupported document shortcut".into());
            }
        } else if let Some(text) = s.strip_prefix("type ") {
            if text.is_empty()
                || text.len() > 200
                || text.chars().any(char::is_control)
                || text.starts_with('-')
            {
                return Err("Invalid document text".into());
            }
            if text.starts_with('=')
                && !text[1..]
                    .chars()
                    .all(|x| x.is_ascii_alphanumeric() || "()+-*/:;,. ".contains(x))
            {
                return Err("Unsupported formula".into());
            }
        } else {
            return Err("Unknown document action".into());
        }
    }
    crate::session::trace(serde_json::json!({"steps":steps.len(),"office":true}));
    for s in &steps {
        if target(app)? != bound {
            return Err("Office window changed; batch stopped".into());
        }
        if let Some(k) = s.strip_prefix("key ") {
            tool(&["key", k])?;
        } else {
            tool(&["type", "--delay", "12", "--", &s[5..]])?;
        }
        std::thread::sleep(std::time::Duration::from_millis(95));
    }
    Ok(format!("# {0}/{0} document inputs sent", steps.len()))
}

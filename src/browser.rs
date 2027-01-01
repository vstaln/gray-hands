//! Headless Chromium or Chrome: the rendered text of a page, a screenshot, a
//! PDF. The former gray-browser, a part of Hands that is off unless switched
//! on.
//!
//! Runs the browser's own command line and stops it after 45 seconds.

use serde_json::{Value, json};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(45);

pub(crate) fn manifest() -> Value {
    json!({
        "name": "browser",
        "version": env!("CARGO_PKG_VERSION"), "protocol": "1.1",
        "tools": [
            {"name": "browser_fetch", "label": "Browsed", "preview": "{url}",
             "description": "Fetch a URL in a real headless browser and return the rendered DOM text. Use when web_fetch fails on JS-heavy pages.",
             "parameters": {"type": "object", "properties": {
                "url": {"type": "string"},
                "raw": {"type": "boolean", "description": "Return raw HTML instead of stripped text."},
                "max_chars": {"type": "integer"}}, "required": ["url"]}},
            {"name": "browser_shot", "label": "Screenshot", "preview": "{url}",
             "description": "Screenshot a URL with headless Chromium; returns the PNG path (cat it to view).",
             "parameters": {"type": "object", "properties": {
                "url": {"type": "string"},
                "width": {"type": "integer"}, "height": {"type": "integer"},
                "path": {"type": "string"}}, "required": ["url"]}},
            {"name": "browser_pdf", "label": "Saved PDF", "preview": "{url} · {path}",
             "description": "Print a URL to PDF via headless Chromium; returns the file path.",
             "parameters": {"type": "object", "properties": {
                "url": {"type": "string"}, "path": {"type": "string"}},
             "required": ["url"]}},
        ],
        "description": "drive the headless browser",
        "commands": ["/browser"], "subcommands": ["browser"],
        "command_descriptions": {"/browser": "drive the browser: open, click, read pages"},
    })
}

fn chrome() -> Option<String> {
    let mut candidates: Vec<String> = ["CHROME", "CHROME_PATH", "CHROMIUM_BIN", "BROWSER"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .filter(|v| !v.trim().is_empty())
        .collect();
    candidates.extend(
        [
            "chromium",
            "chromium-browser",
            "google-chrome",
            "google-chrome-stable",
            "chrome",
            "brave-browser",
            "microsoft-edge",
        ]
        .iter()
        .map(|b| b.to_string()),
    );
    candidates.extend(
        [
            "/snap/bin/chromium",
            "/usr/lib/chromium/chromium",
            "/opt/google/chrome/chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ]
        .iter()
        .map(|b| b.to_string()),
    );
    if let Some(home) = std::env::var_os("HOME") {
        let cache = std::path::Path::new(&home).join(".cache/ms-playwright");
        if let Ok(entries) = std::fs::read_dir(&cache) {
            for e in entries.flatten() {
                for sub in [
                    "chrome-linux/chrome",
                    "chrome-linux/headless_shell",
                    "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
                ] {
                    let p = e.path().join(sub);
                    if p.is_file() {
                        candidates.push(p.display().to_string());
                    }
                }
            }
        }
    }
    candidates.into_iter().find(|b| {
        Command::new(b)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

const NO_BROWSER: &str = "no chromium or chrome found — install one (`apt install chromium`, `snap install chromium`) or point CHROME=<path> at a browser; browser_fetch still works without it";

/// Chromium's own sandbox stays on, since these are pages from anywhere. It
/// refuses to start as root, and some containers don't allow it at all.
fn without_sandbox() -> bool {
    std::env::var_os("GRAY_BROWSER_NO_SANDBOX").is_some_and(|v| !v.is_empty() && v != "0")
        || Command::new("id")
            .arg("-u")
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
}

fn launch_args(extra: &[String], url: &str, no_sandbox: bool) -> Result<Vec<String>, String> {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') {
        return Err(format!("not a web address: {url:?}"));
    }
    let mut args = vec![
        "--headless=new".to_string(),
        "--disable-gpu".into(),
        "--disable-dev-shm-usage".into(),
    ];
    if no_sandbox {
        args.push("--no-sandbox".into());
    }
    args.extend(extra.iter().cloned());
    args.push(url.into());
    Ok(args)
}

/// Open `url` once with the flags in `extra`.
fn browse(bin: &str, extra: &[String], url: &str) -> Result<std::process::Output, String> {
    let out = run_deadline(bin, &launch_args(extra, url, without_sandbox())?)?;
    let said = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && said.to_lowercase().contains("sandbox") {
        return Err(
            "the browser's sandbox can't start here. If this is a container you trust, set \
             GRAY_BROWSER_NO_SANDBOX=1"
                .into(),
        );
    }
    Ok(out)
}

/// Both pipes are read while the browser runs: most pages are larger than a
/// pipe holds, and a browser that can't write waits forever.
fn run_deadline(bin: &str, args: &[String]) -> Result<std::process::Output, String> {
    fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    }
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {bin}: {e}"))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(std::process::Output {
                status,
                stdout: stdout.join().unwrap_or_default(),
                stderr: stderr.join().unwrap_or_default(),
            });
        }
        if start.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{bin} timed out after {}s", TIMEOUT.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

/// A plain GET, for when no browser is installed.
fn plain_get(url: &str) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let http = reqwest::Client::builder()
            .user_agent("gray-browser/0.1 (no-js fetch)")
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| e.to_string())?;
        let reply = http
            .get(url)
            .send()
            .await
            .map_err(|e| format!("cannot reach {url}: {e}"))?;
        if !reply.status().is_success() {
            return Err(format!("HTTP {}", reply.status().as_u16()));
        }
        reply.text().await.map_err(|e| e.to_string())
    })
}

const BLOCK_TAGS: &[&str] = &[
    "p",
    "br",
    "hr",
    "div",
    "li",
    "ul",
    "ol",
    "tr",
    "td",
    "th",
    "table",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "section",
    "article",
    "header",
    "footer",
    "nav",
    "aside",
    "blockquote",
    "pre",
    "title",
    "form",
    "figure",
    "figcaption",
    "main",
];

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let mut depth_skip = 0i32; // inside script/style
    let mut it = html.chars().peekable();
    let mut word = String::new();
    while let Some(c) = it.next() {
        if in_tag {
            if c == '>' {
                in_tag = false;
                if word.starts_with("script") || word.starts_with("style") {
                    depth_skip += 1;
                }
                if word.starts_with("/script") || word.starts_with("/style") {
                    depth_skip -= 1;
                }
                let name = word
                    .trim_start_matches('/')
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .next()
                    .unwrap_or("");
                if depth_skip <= 0 && BLOCK_TAGS.contains(&name) {
                    out.push(' ');
                }
                word.clear();
            } else if word.len() < 16 {
                word.push(c);
            }
            continue;
        }
        if c == '<' {
            in_tag = true;
            word.clear();
            if it.peek() == Some(&'/') {
                word.push('/');
                it.next();
            }
            continue;
        }
        if depth_skip <= 0 {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn browser_fetch(a: &Value) -> Result<String, String> {
    let url = a["url"].as_str().ok_or("url required")?;
    let max = a["max_chars"].as_u64().unwrap_or(20000) as usize;
    let dom = match chrome() {
        // Full path: headless chromium renders JS and dumps the DOM.
        Some(bin) => {
            let out = browse(&bin, &["--dump-dom".into()], url)?;
            let dom = String::from_utf8_lossy(&out.stdout).to_string();
            if dom.trim().is_empty() {
                return Err(format!(
                    "empty DOM: {}",
                    String::from_utf8_lossy(&out.stderr)
                        .lines()
                        .last()
                        .unwrap_or("")
                ));
            }
            dom
        }
        // No browser: plain GET still works for server-rendered pages —
        // say so up front, the caller asked for a rendered DOM.
        None => format!(
            "[no chromium — plain GET, JS not rendered]\n{}",
            plain_get(url)?
        ),
    };
    let text = if a["raw"].as_bool().unwrap_or(false) {
        dom
    } else {
        strip_tags(&dom)
    };
    Ok(if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…[{max}-char cap]", &text[..end])
    } else {
        text
    })
}

fn browser_shot(a: &Value) -> Result<Value, String> {
    let url = a["url"].as_str().ok_or("url required")?;
    let bin = chrome().ok_or(NO_BROWSER)?;
    let dir = state_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = a["path"].as_str().map(str::to_string).unwrap_or_else(|| {
        dir.join(format!("shot-{}.png", std::process::id()))
            .display()
            .to_string()
    });
    let w = a["width"].as_u64().unwrap_or(1280);
    let h = a["height"].as_u64().unwrap_or(900);
    browse(
        &bin,
        &[
            "--hide-scrollbars".into(),
            format!("--window-size={w},{h}"),
            format!("--screenshot={path}"),
        ],
        url,
    )?;
    let png = std::fs::read(&path).map_err(|_| "the browser made no screenshot")?;
    if png.len() > 7 << 20 {
        return Ok(json!({"content": format!("screenshot → {path} (too big to attach)")}));
    }
    Ok(json!({"content": format!("screenshot → {path}"),
              "images": [{"mime": "image/png", "data_base64": crate::hush::base64(&png)}]}))
}

fn browser_pdf(a: &Value) -> Result<String, String> {
    let url = a["url"].as_str().ok_or("url required")?;
    let bin = chrome().ok_or(NO_BROWSER)?;
    let dir = state_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = a["path"].as_str().map(str::to_string).unwrap_or_else(|| {
        dir.join(format!("page-{}.pdf", std::process::id()))
            .display()
            .to_string()
    });
    browse(
        &bin,
        &[
            format!("--print-to-pdf={path}"),
            "--no-pdf-header-footer".into(),
        ],
        url,
    )?;
    if std::path::Path::new(&path).exists() {
        Ok(format!("pdf → {path}"))
    } else {
        Err("chromium produced no pdf".into())
    }
}

fn state_dir() -> std::path::PathBuf {
    let home = std::env::var_os("GRAY_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".gray")))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join("browser")
}

pub(crate) fn tool(name: &str, args: &Value) -> Value {
    match name {
        "browser_fetch" => match browser_fetch(args) {
            Ok(c) => json!({"result": {"content": c}}),
            Err(e) => json!({"result": {"content": e, "is_error": true}}),
        },
        "browser_shot" => match browser_shot(args) {
            Ok(v) => json!({"result": v}),
            Err(e) => json!({"result": {"content": e, "is_error": true}}),
        },
        "browser_pdf" => match browser_pdf(args) {
            Ok(c) => json!({"result": {"content": c}}),
            Err(e) => json!({"result": {"content": e, "is_error": true}}),
        },
        t => json!({"result": {"content": format!("unknown tool {t}"), "is_error": true}}),
    }
}

fn usage() -> String {
    format!(
        "browser — headless chromium tools. backend: {}\n  \
        browser status            backend probe\n  \
        browser fetch <url>       rendered DOM text\n  \
        browser shot <url> [w h]  screenshot → PNG path\n  \
        browser pdf <url>         print → PDF path",
        chrome().unwrap_or_else(|| "NONE — install chromium".into())
    )
}

pub(crate) fn cli(argv: &[String]) -> Result<String, String> {
    match argv.first().map(String::as_str) {
        None | Some("status") => Ok(format!(
            "browser backend: {}",
            chrome().unwrap_or_else(|| "NONE".into())
        )),
        Some("fetch") => {
            let url = argv.get(1).ok_or("usage: browser fetch <url>")?;
            browser_fetch(&json!({"url": url}))
        }
        Some("shot") | Some("screenshot") => {
            let url = argv.get(1).ok_or("usage: browser shot <url>")?;
            browser_shot(&json!({"url": url}))
                .map(|v| v["content"].as_str().unwrap_or("done").to_string())
        }
        Some("pdf") => {
            let url = argv.get(1).ok_or("usage: browser pdf <url>")?;
            browser_pdf(&json!({"url": url}))
        }
        Some("-h" | "--help" | "help") => Ok(usage()),
        Some(other) => Err(format!("unknown verb {other}\n{}", usage())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sandbox_stays_on_unless_it_cannot() {
        let args = |no| launch_args(&["--dump-dom".into()], "https://example.com", no).unwrap();
        assert!(!args(false).contains(&"--no-sandbox".to_string()));
        assert!(args(true).contains(&"--no-sandbox".to_string()));
        assert_eq!(args(false).last().unwrap(), "https://example.com");
    }

    #[test]
    fn an_address_can_never_be_a_flag() {
        assert!(launch_args(&[], "--remote-debugging-port=1", false).is_err());
        assert!(launch_args(&[], " ", false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn output_larger_than_a_pipe_comes_back_whole() {
        let script = "head -c 300000 /dev/zero | tr '\\0' x";
        let out = run_deadline("sh", &["-c".into(), script.into()]).unwrap();
        assert_eq!(out.stdout.len(), 300_000);
    }

    #[test]
    fn page_text_leaves_scripts_and_styles_out() {
        let html = "<style>p{}</style><p>One</p><script>var x = 1;</script><p>Two</p>";
        assert_eq!(strip_tags(html), "One Two");
    }
}

//! What an agent sees in a window, for a person: the screenshot, and each
//! element of the outline with its ref, its line and where it is. The front
//! end draws it (`hush view`); nothing here is shown to a model.

use hush_core::{Image, Platform, Rect, Ref, Result};

use crate::Engine;

/// One window as the agent sees it.
#[derive(Debug)]
pub struct XRay {
    pub app: String,
    pub title: String,
    /// The window's size in points, the space `frame`s are in.
    pub size: (f64, f64),
    pub picture: Image,
    pub marks: Vec<Mark>,
}

/// One outline line, and where its element is.
#[derive(Debug)]
pub struct Mark {
    pub r: Ref,
    pub depth: u16,
    /// The line as the outline shows it, ref first.
    pub line: String,
    /// Window-relative points; `None` when the platform gave no position.
    pub frame: Option<Rect>,
}

impl<P: Platform> Engine<P> {
    /// The window's picture `width` pixels wide, with every element of a
    /// fresh read. Reads like `observe`, so later diffs stay right.
    pub fn xray(&mut self, app: &str, window: Option<&str>, width: u32) -> Result<XRay> {
        // One pick of the window, read and pictured, so a window that comes
        // to the front meanwhile can't swap in halfway.
        let (app, window) = self.target(app, window)?;
        let snapshot = self.platform.read(&app, &window)?;
        let picture = self.platform.capture(&window, None, width)?;
        let options = self.options.clone();
        let mirror = match self.mirrors.entry(crate::key(&app, &window)) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                let mirror = entry.into_mut();
                mirror.update(snapshot, &options);
                mirror
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(crate::mirror::Mirror::new(snapshot, &options))
            }
        };
        let lines = mirror.current.lines.clone();
        let marks = lines
            .iter()
            .map(|line| Mark {
                r: line.r,
                depth: line.depth,
                line: format!("{} {}{}", line.r, line.head, line.tail),
                frame: mirror.node(line.r).and_then(|node| node.frame),
            })
            .collect();
        Ok(XRay {
            app: app.name.clone(),
            title: window.title.clone(),
            size: (window.frame.w, window.frame.h),
            picture,
            marks,
        })
    }
}

impl XRay {
    /// One self-contained page: the screenshot with each element boxed and
    /// labelled with its ref, and the outline beside it, linked on hover.
    pub fn html(&self) -> String {
        let (w, h) = (self.size.0.max(1.0), self.size.1.max(1.0));
        let mut boxes = String::new();
        let mut lines = String::new();
        let mut shown = 0;
        for mark in &self.marks {
            let kind = kind(&mark.line);
            let r = mark.r.to_string();
            lines.push_str(&format!(
                "<li data-r=\"{r}\" class=\"{kind}\" style=\"padding-left:{}px\"><b>{r}</b>{}</li>",
                8 + 14 * usize::from(mark.depth),
                escape(mark.line.strip_prefix(&r).unwrap_or(&mark.line))
            ));
            let Some(f) = mark.frame.filter(|f| f.w >= 2.0 && f.h >= 2.0) else {
                continue;
            };
            if mark.depth == 0 || kind == "box" {
                continue;
            }
            shown += 1;
            boxes.push_str(&format!(
                "<i data-r=\"{r}\" class=\"{kind}\" style=\"left:{:.3}%;top:{:.3}%;width:{:.3}%;height:{:.3}%\"><em>{r}</em></i>",
                (f.x / w * 100.0).clamp(0.0, 100.0),
                (f.y / h * 100.0).clamp(0.0, 100.0),
                (f.w / w * 100.0).min(100.0),
                (f.h / h * 100.0).min(100.0),
            ));
        }
        format!(
            r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Hush X-ray</title><style>{STYLE}</style></head><body>
<header><div><h1>Hush X-ray</h1><p>{app} · “{title}” · {count} elements, {shown} on screen · what an agent reads, drawn over what you see</p></div>
<label class="toggle"><input type="checkbox" id="labels" checked> refs</label><input id="find" placeholder="Find an element" autocomplete="off"></header>
<main><section class="stage"><div class="shot" style="aspect-ratio:{w} / {h}"><img src="data:image/jpeg;base64,{image}" alt="The window">{boxes}</div></section>
<ol class="outline">{lines}</ol></main>
<script>{SCRIPT}</script></body></html>
"#,
            app = escape(&self.app),
            title = escape(&self.title),
            count = self.marks.len(),
            image = base64(&self.picture.jpeg),
        )
    }
}

/// How an element is drawn, from the role word its line starts with.
fn kind(line: &str) -> &'static str {
    let role = line.split_whitespace().nth(1).unwrap_or("");
    let role = role.split('[').next().unwrap_or(role);
    match role {
        "button" | "link" | "menuitem" | "tab" | "cell" | "row" => "press",
        "field" | "textarea" | "search" | "password" | "combo" => "input",
        "checkbox" | "radio" | "switch" | "popup" | "slider" | "stepper" => "choice",
        "text" | "heading" | "image" | "seen" => "read",
        _ => "box",
    }
}

fn escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

const STYLE: &str = "\
:root{--bg:#0b0b0f;--panel:#14141b;--ink:#ececf1;--dim:#8b8b99;--line:#24242e;--press:#8b7bff;--input:#22d3ee;--choice:#fbbf24;--read:#9ca3af}\
@media (prefers-color-scheme:light){:root:not([data-theme=dark]){--bg:#f6f6f3;--panel:#fff;--ink:#16161a;--dim:#6b6b76;--line:#e4e4df;--press:#6d5efc;--input:#0891b2;--choice:#b45309;--read:#6b7280}}\
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--ink);font:14px/1.45 -apple-system,system-ui,sans-serif}\
header{display:flex;gap:12px;align-items:center;flex-wrap:wrap;padding:16px;border-bottom:1px solid var(--line)}\
header div{flex:1;min-width:220px}h1{margin:0;font-size:18px;letter-spacing:-.01em}header p{margin:2px 0 0;color:var(--dim);font-size:13px}\
#find{background:var(--panel);border:1px solid var(--line);color:var(--ink);border-radius:10px;padding:8px 12px;min-width:200px;font:inherit}\
.toggle{color:var(--dim);font-size:13px;display:flex;gap:6px;align-items:center}\
main{display:grid;grid-template-columns:minmax(0,1fr) 380px}\
.stage{padding:20px;display:flex;align-items:flex-start;justify-content:center;overflow:auto}\
.shot{position:relative;width:100%;max-width:1100px;border-radius:12px;overflow:hidden;box-shadow:0 20px 60px rgba(0,0,0,.35);border:1px solid var(--line)}\
.shot img{position:absolute;inset:0;width:100%;height:100%;display:block}\
.shot i{position:absolute;border:1.5px solid var(--c);border-radius:4px;background:color-mix(in srgb,var(--c) 8%,transparent);transition:background .12s,box-shadow .12s}\
.shot i em{position:absolute;top:-1px;left:-1px;transform:translateY(-100%);font:600 10px/1 ui-monospace,Menlo,monospace;font-style:normal;background:var(--c);color:#0b0b0f;padding:2px 4px;border-radius:4px 4px 4px 0;white-space:nowrap}\
body.bare .shot i em{display:none}\
.press{--c:var(--press)}.input{--c:var(--input)}.choice{--c:var(--choice)}.read{--c:var(--read)}.box{--c:var(--dim)}\
.shot i.on{background:color-mix(in srgb,var(--c) 30%,transparent);box-shadow:0 0 0 3px color-mix(in srgb,var(--c) 45%,transparent);z-index:2}\
.shot i.off,.outline li.off{opacity:.12}\
.outline{margin:0;padding:12px 0;list-style:none;background:var(--panel);border-left:1px solid var(--line);overflow:auto;max-height:820px;font:12px/1.6 ui-monospace,Menlo,monospace}\
.outline li{padding:1px 12px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;cursor:default;border-left:2px solid transparent}\
.outline li b{color:var(--c);margin-right:8px;font-weight:600}.outline li.on{background:color-mix(in srgb,var(--c) 14%,transparent);border-left-color:var(--c)}\
@media (max-width:820px){main{grid-template-columns:1fr}.outline{border-left:0;border-top:1px solid var(--line);max-height:none}}";

const SCRIPT: &str = "\
const all=r=>document.querySelectorAll('[data-r=\"'+r+'\"]');\
document.querySelectorAll('[data-r]').forEach(el=>{\
el.addEventListener('mouseenter',()=>{all(el.dataset.r).forEach(x=>x.classList.add('on'));\
const li=document.querySelector('li[data-r=\"'+el.dataset.r+'\"]');if(el.tagName==='I'&&li)li.scrollIntoView({block:'nearest'});});\
el.addEventListener('mouseleave',()=>all(el.dataset.r).forEach(x=>x.classList.remove('on')));});\
document.getElementById('labels').addEventListener('change',e=>document.body.classList.toggle('bare',!e.target.checked));\
document.getElementById('find').addEventListener('input',e=>{const q=e.target.value.toLowerCase();\
document.querySelectorAll('li[data-r]').forEach(li=>{const hit=!q||li.textContent.toLowerCase().includes(q);\
all(li.dataset.r).forEach(x=>x.classList.toggle('off',!hit));});});";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"hush!"), "aHVzaCE=");
    }

    #[test]
    fn elements_are_drawn_by_their_role() {
        assert_eq!(kind("b1 button \"Save\""), "press");
        assert_eq!(kind("t2 field[2] = \"Ada\""), "input");
        assert_eq!(kind("c1 checkbox \"Wrap\" = on"), "choice");
        assert_eq!(kind("e4 text \"Count 1\""), "read");
        assert_eq!(kind("e1 window \"Doc\""), "box");
        assert_eq!(escape("<a \"b\">"), "&lt;a &quot;b&quot;&gt;");
    }
}

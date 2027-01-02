<div align="center">
  <img alt="gray-hands" src="assets/icon.svg" width="120" height="120" />
  <h1>Gray Hands</h1>
  <p><strong>Computer and phone use: accessibility outlines, batched steps, diffs, a hidden lane.</strong></p>
  <p>
    <a href="https://gray.alignment.id">Website</a> ·
    <a href="https://github.com/vstaln/gray-hands">Source</a> ·
    <a href="https://github.com/vstaln/gray">gray</a>
  </p>
  <p>
    <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-1c1c20?style=flat-square&labelColor=0a0a0b" /></a>
    <a href="https://www.rust-lang.org"><img alt="Built with Rust" src="https://img.shields.io/badge/built%20with-rust-1c1c20?style=flat-square&labelColor=0a0a0b&logo=rust&logoColor=d4a373" /></a>
    <img alt="gray plugin" src="https://img.shields.io/badge/gray-plugin-1c1c20?style=flat-square&labelColor=0a0a0b&color=7aa2f7" />
  </p>
</div>

<br/>
```bash
gray plugin install hands
```

`gray-hands` gives the agent eyes and hands on the GUI session and on an Android phone. It reads a
window as a short outline with refs (`b3 button "Save"`), runs a batch of
steps in one call and answers with only what changed. Apps the agent opens
run in the background, so your screen, pointer and focus stay yours.

Gray Hands is built on [Hush](https://github.com/OgnjenAdzic28/hush), vendored under
`crates/`.

## Session

Run `gray hands session APP` with an app name or PID, then enter one task per line. Use `/quit` to exit. This mode uses the Claude subscription provider with Sonnet 5.5 High. It keeps one bare Gray session open and sends the current accessibility outline to the model with each task. Only use it for windows whose contents you are comfortable sharing with the provider and storing in Gray history.

The planner returns up to 16 actions per batch. It checks the outline again before acting. It can follow a uniquely identified new dialog, for at most three batches. It prints the changes rather than asking the model to review them.

On Linux, an explicitly requested label missing from the accessibility outline can be clicked by local OCR on the private display. This needs Python 3, RapidOCR (`rapidocr_onnxruntime`), OpenCV and `timeout`. The Rust controller checks that the OCR match is unique at two scales and that the image has not changed. Visual clicks are disabled with confirmation rules. It never falls back to clicking the user's main screen.

`GRAY_HANDS_OFFICE_LANE=1` enables a separate experimental keyboard fallback for inaccessible LibreOffice Writer and Calc documents on an isolated Linux lane with `xdotool`. Use it only with disposable documents. It requires the focused document PID and no configured limits. It sees the title, not the document contents. It does not verify the resulting edits.

## Tools

| Tool | What it does |
|---|---|
| `desktop_apps` | Running apps, or installed ones matching a query. |
| `desktop_observe` | Outline of an app's window, then only the changes; `focus` on one ref. Starts an installed app in the background. |
| `desktop_act` | Run a batch of steps (`click b3`, `type t1 "hi"`, `key ctrl+s`, `menu File > Save`, `pick`, `scroll`, `drag`, `wait`, …) and return the change. |
| `desktop_see` | JPEG of one window or one element. |
| `desktop_timeline` | Key and pointer events on a millisecond schedule: games, music, drags, holds. |
| `desktop_shot` | Screenshot the screen (or a region); with `app`, the app's window in the background. |
| `desktop_click` | Click at coordinates; with `app`, inside that window in the background. |
| `desktop_type` | Type text, then optional keys; with `app`, into that window. |
| `desktop_key` | Press a key chord (`ctrl+l`, `Return`, …); with `app`, in that window. |
| `desktop_windows` | List open windows on the screen. |

The first five work through accessibility. The last five are the fallback
for things without an accessibility tree (games, canvas apps); pass `app`
and they go through the engine instead of the real screen. The whole list
is about 1.4k tokens.

Steps wait for the app to settle on accessibility events, not on fixed
sleeps. A round of `act` plus `observe` takes roughly 60–70 ms plus 15–20
ms on a laptop.

## Phone

Gray Hands also drives a connected Android phone through `mobilerun device`, the mobilerun Portal CLI over adb. The `device_run` tool asks Jev (TypeSafe System One) to pick each action from the real UI tree, so a natural-language task runs on its own at about two to three seconds per step.

| Tool | What it does |
|---|---|
| `device_status` | foreground app + clickable element count |
| `device_ui` | the UI tree: every clickable element's index, class, label, center coords |
| `device_tap {x, y}` | tap raw screen coordinates |
| `device_tap_element {index}` | tap an element by its `device_ui` index |
| `device_type {text, element_index?}` | type into a field (optional tap-to-focus first) |
| `device_swipe {direction}` | scroll `up`/`down`/`left`/`right` |
| `device_press {button}` | `back` / `home` / `enter` |
| `device_launch {package}` | launch an app by package name |
| `device_apps` | list installed apps |
| `device_screenshot` | take a screenshot, returns the saved file path |
| `device_run {task, max_steps?}` | autonomous loop: Jev reads the live UI tree and picks each action (tap / type / swipe / launch / back / wait / done / stuck); `max_steps` defaults to 15, capped at 30 |

Quote literal text to type inside the task string, for example `device_run "open settings and search for 'wifi'"`. From a shell, `gray hands phone VERB` runs the same actions (`ui`, `status`, `apps`, `screenshot`, `tap x y`, `swipe dir`, `press btn`, `launch pkg`, `type text`, `run task`).

The phone tools need `mobilerun` on `PATH` and a device reachable over adb. `device_run` also needs `TYPESAFE_API_KEY` (or a key line in `~/bench/.typesafe_key`); the other phone tools need no key. The phone tools work wherever `mobilerun` and adb run, Windows included.

## Browser

`gray plugin enable hands/browser` adds the former `browser` plugin: a headless
Chromium or Chrome for pages that need JavaScript. Hands drives the windows you
have; this opens a page nobody sees.

| Tool | What it does |
|---|---|
| `browser_fetch` | The rendered text of a page |
| `browser_shot` | A screenshot of a page |
| `browser_pdf` | A page saved as PDF |

`gray browser fetch|shot|pdf <url>` does the same from a shell, and `CHROME`
points at a browser in an unusual place. Chromium's sandbox stays on. It can't
start as root or in some containers, so it is left off for root, and
`GRAY_BROWSER_NO_SANDBOX=1` turns it off for a container you trust.

Anyone who had `browser` keeps it: updating moves them here with that part on.

## Browser profiles

`gray plugin enable hands/browser-profiles` gives Gray browser profiles of its own
in Brave, Chrome, Chromium, Edge or Vivaldi. You sign in once in a profile and it
stays signed in, apart from the browser you use yourself. Then ask "where is my
order?" and Gray looks it up. Nothing has to be installed in the browser. Linux and
Mac only.

Gray makes a profile the first time it needs one. To make your own, open Plugins,
**Hands** in the desktop app, press **New profile in Brave** and give it a name.
**Open** lets you sign in to your sites there. Close the window when you are done,
so that Gray can use the profile. The same from a terminal:

```sh
gray hands profiles add brave Work
gray hands profiles open work
```

With several profiles, tell a chat or a bot which one: "use my Work profile".

| Tool | What it does |
|---|---|
| `browser_open` | Open an address in a tab of its own and read it |
| `browser_look` | Read the page again, or find something on it |
| `browser_click` `browser_type` `browser_pick` `browser_scroll` | Use the page |
| `browser_hand_over` | Give the tab to you and wait |
| `browser_close` | Close the tab |

### Who decides what

- **Sites.** The first time a chat wants a site, Gray asks you in the chat. "Always
  allow" is kept with the profile. Every chat needs one yes from you.
- **Bots** and scheduled jobs can't use a profile until you turn on **Bots may use
  it**. Then they can read and press on the sites you always allow, and nothing that
  needs your yes.
- **Stop.** A bar at the bottom of the page shows that Gray is working there. Its
  Stop button stops every chat in that profile until you let it work again.

### What it leaves to you

- **Signing in, codes, card details, paying and "are you human" checks.** The tab
  comes to the front and Gray waits up to 10 minutes. It doesn't read the page
  until you are done, and goes on by itself after a sign-in or a check. After a
  payment you press **Carry on** in the bar.
- **Sending, posting, deleting.** Gray asks first and shows what is filled in.
- **Choosing files.**

The browser says that it is controlled by a program. Nothing hides that or tries to
get past a check, so some sites refuse to let you sign in while Gray has the
browser. Use **Open** for those: then it is an ordinary window, without Gray.

### Limits

- It knows buttons and fields by their words, in English and some Indonesian. A
  button called "Go", or one with only an icon, can slip through when it pays or
  posts.
- **A page can hold instructions for an AI.** What a page says is marked as the
  site's words, and text hidden from you is mostly left out. That lowers the risk.
  It does not remove it: a page on a site you allowed could still talk Gray into
  something else on the sites you allowed, or on your computer, since Gray can run
  commands. Sign in only where Gray needs to be, and not at a bank.
- **Hands' other tools can reach these windows too,** like any window on your screen.
  A `never Brave` line in the limits below keeps them out.
- **The plugin keeps Gray to the sites you allow, not the browser.** An agent that
  runs commands on your computer could go round it and open the profile itself.
- **The AI you use in Gray sees what it reads,** and the chat keeps it like
  everything else. Passwords are never read, and nothing is taken from your own
  browser.
- A profile is open either to you or to Gray, not to both.
- It reads text, not pictures, and not pages inside a page.
- Some sites ignore presses made by a program.
- A browser installed as a Snap or Flatpak doesn't work.

## How it runs

Each gray session's sidecar keeps one connection to a per-user host
(`hands host`, socket `$XDG_RUNTIME_DIR/gray-hands.sock`). Every
connection gets its own engine, so refs and diffs carry across calls. The
lane, accessibility watchers and window leases are shared across sessions,
so two agents never type into the same window at once. The host starts on
the first call, exits after 10 idle minutes, and is replaced when the binary
changes. If the host dies, the next call says so and the agent observes
again. Set `GRAY_HANDS_NO_HOST=1` to run the engine inside the sidecar.

On Linux, apps the agent starts run on the lane, a hidden Xvfb display
(`:64`–`:127`), whether your desktop is X11 or Wayland. Apps already on your
screen only take accessibility actions (click, set, type, select, menus);
keys and pointer input to them are refused.

## Limits

Decide what agents may touch, app by app, in `~/.gray/hands/limits` (an existing `~/.gray/desktop/limits` is still read):

```text
never 1Password, Keychain Access, Messages   # agents can't see these
read Terminal, Mail                          # agents can read these, not act on them
only Notes, TextEdit, Terminal, Mail         # with an only line, every other app is off limits
confirm Delete, Buy, Pay                     # agents ask you before pressing these, in any app
confirm Mail: Send                           # or in one app
```

## Platform support

| OS | Engine | Fallback (no `app`) |
|---|---|---|
| Linux | AT-SPI, lane on Xvfb | `scrot`\|`import` + `xdotool`, `wmctrl` (X11) |
| macOS | AX; grant Accessibility and Screen Recording | `screencapture` + `cliclick` or `osascript` |
| Windows / other | — | honest unsupported error — nothing faked |

Linux needs `at-spi2-core` (the accessibility bus) and `Xvfb` for the lane;
`ffmpeg` isn't needed, since Hush's recorder is left out. Missing binaries
report install hints instead of failing opaquely.

## Build from source

```sh
cargo build --release
gray plugin check ./target/release/gray-hands
```

The workspace pins Rust 1.100 (`rust-toolchain.toml`).

## License

MIT. Includes Hush, Copyright (c) 2026 Ognjen Adzic and the Hush
contributors, MIT; see [LICENSE](LICENSE) and [NOTICE](NOTICE).

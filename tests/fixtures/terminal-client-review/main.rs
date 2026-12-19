//! Hidden-suite driver for `harness-tui`. It reads ONE check script (JSON)
//! on stdin, runs the app the way the real `main.rs` does (sync, draw, then
//! handle one event at a time) on a ratatui `TestBackend` against the
//! scripted engine in `engine.rs`, and prints ONE JSON line: whether the
//! check passed, the failed step and why, the screen at that moment and the
//! engine calls so far. The script format is the code: `drive` reads the
//! script's top-level keys, `STEPS` lists the steps, and each step's method
//! says what it takes.

#![allow(dead_code)]

// The probe rewrites this block: these modules, minus any the crate no
// longer has, plus every top-level `mod name;` the crate's own main.rs adds.
// @mods-begin
mod app;
mod composer;
mod engine;
mod event;
mod markdown;
mod model;
mod present;
mod text;
mod theme;
mod traces;
mod ui;
// @mods-end

use std::io::Read;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::{Backend, TestBackend};
use ratatui::layout::Position;
use ratatui::style::Modifier;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Config};
use crate::engine::{CallRecord, Engine, Rule, lock, matches};
use crate::event::AppEvent;

/// The real main loop's tick period.
const TICK_MS: u64 = 120;
/// Settle gives up after this many event bursts: the app keeps itself busy.
const SETTLE_BURSTS: usize = 5_000;

static PANIC: Mutex<Option<String>> = Mutex::new(None);

fn take_panic() -> Option<String> {
    PANIC.lock().unwrap_or_else(|p| p.into_inner()).take()
}

/// What the report shows if the app panics mid-step: kept outside the
/// runtime, which the panic unwinds through.
#[derive(Default)]
struct Snapshot {
    screen: Vec<String>,
    cursor: Option<(u16, u16)>,
    step: Option<usize>,
}

type Shared<T> = Arc<Mutex<T>>;

fn main() {
    let mut input = String::new();
    let script = std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| e.to_string())
        .and_then(|_| serde_json::from_str::<Value>(&input).map_err(|e| format!("the check is not JSON: {e}")));
    let report = match script {
        Ok(script) => run(&script),
        Err(reason) => json!({ "passed": false, "step": null, "reason": reason }),
    };
    println!("{report}");
}

fn run(script: &Value) -> Value {
    std::panic::set_hook(Box::new(|info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".to_string());
        let at = info
            .location()
            .map(|l| format!(" at {}:{}", l.file(), l.line()))
            .unwrap_or_default();
        PANIC
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_or_insert(format!("{message}{at}"));
    }));
    let (tx, rx) = unbounded_channel();
    let engine = Engine::scripted(tx.clone());
    let state = engine.state();
    let snapshot: Shared<Snapshot> = Arc::default();
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|e| (None, format!("no runtime: {e}")))
        .and_then(|rt| {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                rt.block_on(drive(script, engine, tx, rx, snapshot.clone()))
            }))
            .unwrap_or_else(|_| {
                let step = lock_snapshot(&snapshot).step;
                let message = take_panic().unwrap_or_else(|| "panic".to_string());
                Err((step, format!("the app panicked: {message}")))
            })
        });
    let (step, reason) = match &outcome {
        Ok(()) => (None, None),
        Err((step, reason)) => (*step, Some(reason.clone())),
    };
    let snap = lock_snapshot(&snapshot);
    let st = lock(&state);
    json!({
        "id": script.get("id"),
        "passed": outcome.is_ok(),
        "step": step,
        "step_json": step.and_then(|i| script.pointer(&format!("/steps/{i}"))),
        "reason": reason,
        "screen": snap.screen,
        "cursor": snap.cursor.map(|(x, y)| json!([x, y])),
        "calls": st.calls.iter().enumerate().map(|(seq, c)| json!({
            "seq": seq,
            "function": c.function_id,
            "payload": c.payload,
            "timeout_ms": c.timeout_ms,
            "state": c.state,
        })).collect::<Vec<_>>(),
        "subs": st.subs.iter().map(|s| json!({
            "topic": format!("{:?}", s.topic),
            "function": s.function_id,
            "filter": s.filter,
            "live": s.live,
        })).collect::<Vec<_>>(),
    })
}

fn lock_snapshot(s: &Shared<Snapshot>) -> std::sync::MutexGuard<'_, Snapshot> {
    s.lock().unwrap_or_else(|p| p.into_inner())
}

type StepError = (Option<usize>, String);

async fn drive(
    script: &Value,
    engine: Engine,
    tx: UnboundedSender<AppEvent>,
    rx: UnboundedReceiver<AppEvent>,
    snapshot: Shared<Snapshot>,
) -> Result<(), StepError> {
    let start = |e: String| (None, format!("setup: {e}"));
    let world = script.get("world").and_then(Value::as_str).unwrap_or("default");
    let rules = world_rules(world).ok_or_else(|| start(format!("unknown world {world:?}")))?;
    lock(&engine.state()).rules.extend(rules);
    let (width, height) = pair(script.get("size"))
        .map_err(start)?
        .unwrap_or((100, 30));
    let text = |key: &str| script.get(key).and_then(Value::as_str).map(str::to_string);
    let config = Config {
        cwd: text("cwd").unwrap_or_else(|| "/work/demo".to_string()),
        session: text("session"),
        model: text("model"),
        agent: text("agent").unwrap_or_else(|| "default".to_string()),
        vim: script.get("vim").and_then(Value::as_bool).unwrap_or(true),
    };
    let terminal = Terminal::new(TestBackend::new(width, height)).map_err(|e| start(e.to_string()))?;
    let mut d = Driver {
        app: App::new(engine.clone(), tx, &config),
        engine,
        rx,
        terminal,
        snapshot,
        marks: Vec::new(),
    };
    let none = Vec::new();
    for step in script.get("setup").and_then(Value::as_array).unwrap_or(&none) {
        d.setup_step(step).map_err(start)?;
    }
    d.app.start(config.session.clone());
    d.settle().await.map_err(start)?;
    if let Some(p) = take_panic() {
        return Err((None, format!("the app panicked at start: {p}")));
    }
    let steps = script.get("steps").and_then(Value::as_array).unwrap_or(&none);
    for (i, step) in steps.iter().enumerate() {
        lock_snapshot(&d.snapshot).step = Some(i);
        d.step(step).await.map_err(|e| (Some(i), e))?;
        if let Some(p) = take_panic() {
            return Err((Some(i), format!("the app panicked: {p}")));
        }
    }
    Ok(())
}

struct Driver {
    app: App,
    engine: Engine,
    rx: UnboundedReceiver<AppEvent>,
    terminal: Terminal<TestBackend>,
    snapshot: Shared<Snapshot>,
    /// (name, number of calls when it was set), newest last.
    marks: Vec<(String, usize)>,
}

const STEPS: &[&str] = &[
    "key", "keys", "type", "paste", "mouse", "click", "scroll", "resize", "tick", "wait",
    "advance", "emit", "release", "hold", "unhold", "answer", "connected", "mark", "expect",
    "reject", "expect_call", "reject_call", "expect_sub", "expect_cursor", "expect_style",
    "expect_quit",
];

impl Driver {
    // ------------------------------------------------------------ the loop

    /// Draw as the main loop does before it waits: sync, then the frame.
    fn draw(&mut self) {
        self.app.sync();
        let _ = self.terminal.autoresize();
        // A frame that hides the cursor leaves this position alone.
        let sentinel = Position::new(u16::MAX, u16::MAX);
        let _ = self.terminal.backend_mut().set_cursor_position(sentinel);
        let app = &mut self.app;
        let _ = self.terminal.draw(|frame| ui::draw(frame, app));
        let cursor = self
            .terminal
            .get_cursor_position()
            .ok()
            .filter(|p| *p != sentinel)
            .map(|p| (p.x, p.y));
        let screen = screen_rows(self.terminal.backend().buffer());
        let mut snap = lock_snapshot(&self.snapshot);
        snap.screen = screen;
        snap.cursor = cursor;
    }

    /// Run every ready task and handle every queued event, drawing before
    /// each burst as the main loop does, until nothing moves.
    async fn settle(&mut self) -> Result<(), String> {
        for _ in 0..SETTLE_BURSTS {
            if self.app.should_quit {
                return Ok(());
            }
            self.draw();
            let mut idle = 0;
            let first = loop {
                for _ in 0..4 {
                    tokio::task::yield_now().await;
                }
                match self.rx.try_recv() {
                    Ok(event) => break Some(event),
                    Err(_) if idle >= 2 => break None,
                    Err(_) => idle += 1,
                }
            };
            let Some(event) = first else {
                return Ok(());
            };
            self.app.handle(event);
            while let Ok(event) = self.rx.try_recv() {
                self.app.handle(event);
            }
        }
        Err(format!("the app never settled: events kept coming for {SETTLE_BURSTS} bursts"))
    }

    async fn input(&mut self, event: AppEvent) -> Result<(), String> {
        if self.app.should_quit {
            return Err("the app has already quit".to_string());
        }
        self.app.handle(event);
        while let Ok(event) = self.rx.try_recv() {
            self.app.handle(event);
        }
        self.settle().await
    }

    async fn key(&mut self, key: KeyEvent) -> Result<(), String> {
        self.input(AppEvent::Input(Event::Key(key))).await
    }

    // ------------------------------------------------------------ steps

    fn setup_step(&mut self, step: &Value) -> Result<(), String> {
        match action(step)? {
            "hold" | "answer" | "connected" | "unhold" => self.engine_step(step),
            other => Err(format!("setup takes hold, unhold, answer and connected, not {other}")),
        }
    }

    async fn step(&mut self, step: &Value) -> Result<(), String> {
        let step = self.fill(step)?;
        let step = &step;
        let name = action(step)?;
        let body = &step[name];
        let times = step.get("times").and_then(Value::as_u64).unwrap_or(1);
        match name {
            "key" => {
                let key = parse_key(str_of(body, "key")?)?;
                for _ in 0..times {
                    self.key(key).await?;
                }
            }
            "keys" => {
                let list = body.as_array().ok_or("keys takes a list of key names")?;
                for name in list {
                    let key = parse_key(name.as_str().ok_or("keys takes a list of key names")?)?;
                    self.key(key).await?;
                }
            }
            "type" => {
                for c in str_of(body, "type")?.chars() {
                    let key = match c {
                        '\n' => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                        '\t' => KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
                        c if c.is_uppercase() => KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT),
                        c => KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                    };
                    self.key(key).await?;
                }
            }
            "paste" => {
                let text = str_of(body, "paste")?.to_string();
                self.input(AppEvent::Input(Event::Paste(text))).await?;
            }
            "scroll" => {
                let kind = match str_of(body, "scroll")? {
                    "up" => MouseEventKind::ScrollUp,
                    "down" => MouseEventKind::ScrollDown,
                    "left" => MouseEventKind::ScrollLeft,
                    "right" => MouseEventKind::ScrollRight,
                    other => return Err(format!("scroll is up, down, left or right, not {other}")),
                };
                let (x, y) = pair(step.get("at"))?.unwrap_or((0, 0));
                for _ in 0..times {
                    self.mouse(kind, x, y, KeyModifiers::NONE).await?;
                }
            }
            "click" => {
                let (x, y) = pair(Some(body))?.ok_or("click takes [x, y]")?;
                let button = button(step.get("button"))?;
                self.mouse(MouseEventKind::Down(button), x, y, KeyModifiers::NONE).await?;
                self.mouse(MouseEventKind::Up(button), x, y, KeyModifiers::NONE).await?;
            }
            "mouse" => {
                let b = button(body.get("button"))?;
                let kind = match str_of(&body["kind"], "mouse.kind")? {
                    "down" => MouseEventKind::Down(b),
                    "up" => MouseEventKind::Up(b),
                    "drag" => MouseEventKind::Drag(b),
                    "moved" => MouseEventKind::Moved,
                    "scroll_up" => MouseEventKind::ScrollUp,
                    "scroll_down" => MouseEventKind::ScrollDown,
                    "scroll_left" => MouseEventKind::ScrollLeft,
                    "scroll_right" => MouseEventKind::ScrollRight,
                    other => return Err(format!("unknown mouse kind {other}")),
                };
                let (x, y) = pair(body.get("at"))?.unwrap_or((0, 0));
                let mut mods = KeyModifiers::NONE;
                for m in body.get("modifiers").and_then(Value::as_array).into_iter().flatten() {
                    mods |= modifier(m.as_str().unwrap_or(""))?;
                }
                self.mouse(kind, x, y, mods).await?;
            }
            "resize" => {
                let (w, h) = pair(Some(body))?.ok_or("resize takes [width, height]")?;
                self.terminal.backend_mut().resize(w, h);
                self.input(AppEvent::Input(Event::Resize(w, h))).await?;
            }
            "tick" => {
                for _ in 0..body.as_u64().unwrap_or(1) {
                    self.input(AppEvent::Tick).await?;
                }
            }
            "wait" => {
                // Wall-clock time: the app's own timers read std::time::Instant.
                let mut left = body.as_u64().ok_or("wait takes milliseconds")?;
                while left > 0 {
                    let slice = left.min(TICK_MS);
                    std::thread::sleep(Duration::from_millis(slice));
                    lock(&self.engine.state()).advance(slice);
                    left -= slice;
                    if slice == TICK_MS {
                        self.input(AppEvent::Tick).await?;
                    } else {
                        self.settle().await?;
                    }
                }
            }
            "advance" => {
                let ms = body.as_u64().ok_or("advance takes milliseconds")?;
                lock(&self.engine.state()).advance(ms);
                self.settle().await?;
            }
            "emit" => {
                if self.app.should_quit {
                    return Err("the app has already quit".to_string());
                }
                let function = str_of(body, "emit")?;
                let payload = step.get("payload").cloned().unwrap_or_else(|| json!({}));
                let delivered = self.engine.emit(function, &payload);
                if let Some(want) = step.get("delivered").and_then(Value::as_u64)
                    && delivered as u64 != want
                {
                    return Err(format!(
                        "{function} reached {delivered} live subscription(s), expected {want}"
                    ));
                }
                self.settle().await?;
            }
            "release" => {
                self.release(step)?;
                self.settle().await?;
            }
            "hold" | "unhold" | "answer" | "connected" => {
                self.engine_step(step)?;
                self.settle().await?;
            }
            "mark" => {
                let calls = lock(&self.engine.state()).calls.len();
                let name = body.as_str().unwrap_or("").to_string();
                self.marks.push((name, calls));
            }
            "expect" | "reject" => self.expect_screen(body, name == "expect")?,
            "expect_call" | "reject_call" => self.expect_call(body, name == "expect_call")?,
            "expect_sub" => self.expect_sub(body)?,
            "expect_cursor" => self.expect_cursor(body)?,
            "expect_style" => self.expect_style(body)?,
            "expect_quit" => {
                let want = body.as_bool().unwrap_or(true);
                if self.app.should_quit != want {
                    return Err(if want {
                        "the app did not quit".to_string()
                    } else {
                        "the app quit".to_string()
                    });
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    async fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16, modifiers: KeyModifiers) -> Result<(), String> {
        let event = MouseEvent { kind, column: x, row: y, modifiers };
        self.input(AppEvent::Input(Event::Mouse(event))).await
    }

    fn engine_step(&mut self, step: &Value) -> Result<(), String> {
        let name = action(step)?;
        let body = &step[name];
        let payload = step.get("payload").cloned().unwrap_or(Value::Null);
        let state = self.engine.state();
        let mut st = lock(&state);
        match name {
            "hold" => st.holds.push((str_of(body, "hold")?.to_string(), payload)),
            "unhold" => {
                let function = str_of(body, "unhold")?;
                st.holds.retain(|(f, _)| f != function);
            }
            "answer" => {
                let outcome = outcome(step)?.ok_or("answer needs value or error")?;
                st.rules.push(Rule {
                    function_id: str_of(body, "answer")?.to_string(),
                    pattern: payload,
                    outcome,
                    times: step.get("times").and_then(Value::as_u64),
                });
            }
            "connected" => st.connected = body.as_bool().ok_or("connected takes true or false")?,
            _ => unreachable!(),
        }
        Ok(())
    }

    /// Answer held calls, oldest first: one (`nth`, default 0; negative
    /// counts from the newest) or `all`.
    fn release(&mut self, step: &Value) -> Result<(), String> {
        let function = str_of(&step["release"], "release")?;
        let pattern = step.get("payload").cloned().unwrap_or(Value::Null);
        let answer = outcome(step)?;
        let state = self.engine.state();
        let mut st = lock(&state);
        let held: Vec<usize> = st
            .calls
            .iter()
            .enumerate()
            .filter(|(_, c)| c.state == "held" && c.function_id == function && matches(&pattern, &c.payload))
            .map(|(i, _)| i)
            .collect();
        if held.is_empty() {
            return Err(format!("no held call of {function} matches {pattern}"));
        }
        let chosen: Vec<usize> = if step.get("all").and_then(Value::as_bool) == Some(true) {
            held
        } else {
            let nth = step.get("nth").and_then(Value::as_i64).unwrap_or(0);
            let at = if nth < 0 { held.len() as i64 + nth } else { nth };
            let index = usize::try_from(at)
                .ok()
                .and_then(|a| held.get(a).copied())
                .ok_or_else(|| format!("{} held call(s) of {function}; nth {nth} is not one", held.len()))?;
            vec![index]
        };
        for index in chosen {
            st.release(index, answer.clone());
        }
        Ok(())
    }

    // ------------------------------------------------------------ checks

    fn screen(&self) -> Vec<String> {
        lock_snapshot(&self.snapshot).screen.clone()
    }

    /// Rows `[from, to]` (inclusive; negative counts from the bottom) of the
    /// screen, and the first row's index.
    fn region(&self, spec: &Value) -> Result<(Vec<String>, usize), String> {
        let screen = self.screen();
        let Some(rows) = spec.get("rows") else {
            return Ok((screen, 0));
        };
        let h = screen.len() as i64;
        let at = |v: &Value| -> Result<usize, String> {
            let n = v.as_i64().ok_or("rows takes [from, to] or one row")?;
            Ok((if n < 0 { h + n } else { n }).clamp(0, h - 1) as usize)
        };
        let (from, to) = match rows {
            Value::Array(list) if list.len() == 2 => (at(&list[0])?, at(&list[1])?),
            one => (at(one)?, at(one)?),
        };
        Ok((screen[from..=to.max(from)].to_vec(), from))
    }

    fn expect_screen(&self, body: &Value, expect: bool) -> Result<(), String> {
        let spec = match body {
            Value::String(text) => json!({ "text": text }),
            other => other.clone(),
        };
        let (rows, from) = self.region(&spec)?;
        let hay = rows.join("\n");
        let (what, found) = match (spec.get("text").and_then(Value::as_str), spec.get("regex").and_then(Value::as_str)) {
            (Some(text), None) => (format!("text {text:?}"), hay.matches(text).count()),
            (None, Some(pattern)) => (format!("regex /{pattern}/"), re::compile(pattern)?.count(&hay)),
            _ => return Err("a screen check takes text or regex".to_string()),
        };
        let place = match spec.get("rows") {
            Some(_) => format!(" in rows {from}..{}", from + rows.len() - 1),
            None => String::new(),
        };
        if !expect {
            return if found == 0 {
                Ok(())
            } else {
                Err(format!("{what} is on the screen{place} ({found} time(s))"))
            };
        }
        check_count(&spec, found).map_err(|want| format!("expected {what}{place} {want}, found {found}"))
    }

    /// `expect_call` / `reject_call`: calls that fit `function` (`a|b` takes
    /// either), `payload` (a subset) and `state`, made since the mark. In
    /// their place `any_of` takes a list of such `{function, payload, state}`
    /// objects, one per route a call may take: a call counts once when it fits
    /// any of them, so `"count": 1` holds when exactly one call took one route.
    fn expect_call(&self, body: &Value, expect: bool) -> Result<(), String> {
        let spec = match body {
            Value::String(f) => json!({ "function": f }),
            other => other.clone(),
        };
        let routes = match spec.get("any_of") {
            None => vec![spec.clone()],
            Some(_) if ["function", "payload", "state"].iter().any(|k| spec.get(*k).is_some()) => {
                return Err("any_of takes the place of function, payload and state".to_string());
            }
            Some(Value::Array(list)) if !list.is_empty() && list.iter().all(Value::is_object) => list.clone(),
            Some(other) => return Err(format!("any_of takes a list of calls, not {other}")),
        };
        let since = match spec.get("since") {
            None | Some(Value::Bool(false)) => 0,
            Some(Value::Bool(true)) => self.marks.last().map_or(0, |m| m.1),
            Some(Value::String(name)) => self
                .marks
                .iter()
                .rev()
                .find(|m| m.0 == *name)
                .map(|m| m.1)
                .ok_or_else(|| format!("no mark named {name:?}"))?,
            Some(other) => return Err(format!("since takes a mark name or true, not {other}")),
        };
        let null = Value::Null;
        let fits = |route: &Value, c: &CallRecord| {
            let function = route.get("function").and_then(Value::as_str);
            let state_is = route.get("state").and_then(Value::as_str);
            function.is_none_or(|f| f.split('|').any(|f| c.function_id == f))
                && matches(route.get("payload").unwrap_or(&null), &c.payload)
                && state_is.is_none_or(|s| c.state == s)
        };
        let found = lock(&self.engine.state())
            .calls
            .iter()
            .skip(since)
            .filter(|c| routes.iter().any(|route| fits(route, c)))
            .count();
        let names: Vec<String> = routes
            .iter()
            .map(|route| {
                let function = route.get("function").and_then(Value::as_str);
                match route.get("payload") {
                    Some(pattern) if !pattern.is_null() => format!("{} with {pattern}", function.unwrap_or("any function")),
                    _ => function.unwrap_or("any function").to_string(),
                }
            })
            .collect();
        let what = format!(
            "calls of {}{}",
            names.join(" or "),
            if since > 0 { " since the mark" } else { "" }
        );
        if !expect {
            return if found == 0 { Ok(()) } else { Err(format!("{found} {what}, expected none")) };
        }
        check_count(&spec, found).map_err(|want| format!("{found} {what}, expected {want}"))
    }

    fn expect_sub(&self, body: &Value) -> Result<(), String> {
        let function = str_of(&body["function"], "expect_sub.function")?;
        let pattern = body.get("filter").cloned().unwrap_or(Value::Null);
        let live = body.get("live").and_then(Value::as_bool).unwrap_or(true);
        let found = lock(&self.engine.state())
            .subs
            .iter()
            .filter(|s| {
                s.function_id == function
                    && s.live == live
                    && (pattern.is_null() || s.filter.as_ref().is_some_and(|f| matches(&pattern, f)))
            })
            .count();
        check_count(body, found).map_err(|want| {
            format!(
                "{found} {} subscription(s) to {function}, expected {want}",
                if live { "live" } else { "disposed" }
            )
        })
    }

    fn expect_cursor(&self, body: &Value) -> Result<(), String> {
        let snap = lock_snapshot(&self.snapshot);
        let h = snap.screen.len() as i64;
        if let Some(visible) = body.get("visible").and_then(Value::as_bool)
            && visible != snap.cursor.is_some()
        {
            return Err(format!("the cursor is {}", if visible { "hidden" } else { "shown" }));
        }
        let Some((x, y)) = snap.cursor else {
            return match body.get("x").or(body.get("y")) {
                Some(_) => Err("the cursor is hidden".to_string()),
                None => Ok(()),
            };
        };
        let want_x = body.get("x").and_then(Value::as_i64);
        let want_y = body.get("y").and_then(Value::as_i64).map(|y| if y < 0 { h + y } else { y });
        if want_x.is_some_and(|w| w != i64::from(x)) || want_y.is_some_and(|w| w != i64::from(y)) {
            return Err(format!("the cursor is at [{x}, {y}]"));
        }
        Ok(())
    }

    /// The style of the first cell of the `nth` (default 0) occurrence of
    /// `text` in the region.
    fn expect_style(&self, body: &Value) -> Result<(), String> {
        let text = str_of(&body["text"], "expect_style.text")?;
        let (region, from) = self.region(body)?;
        let rows = region.len();
        let nth = body.get("nth").and_then(Value::as_u64).unwrap_or(0) as usize;
        let buffer = self.terminal.backend().buffer();
        let mut seen = 0;
        for y in from..from + rows {
            let cells = row_cells(buffer, y as u16);
            let line: String = cells.iter().map(|(_, s)| s.as_str()).collect();
            let mut offsets = Vec::new();
            let mut at = 0;
            for (x, s) in &cells {
                offsets.push((at, *x));
                at += s.len();
            }
            for (byte, _) in line.match_indices(text) {
                if seen < nth {
                    seen += 1;
                    continue;
                }
                let x = offsets.iter().rev().find(|(b, _)| *b <= byte).map_or(0, |o| o.1);
                let cell = &buffer[(x, y as u16)];
                let check = |key: &str, actual: String| -> Result<(), String> {
                    match body.get(key).and_then(Value::as_str) {
                        Some(want) if !want.eq_ignore_ascii_case(&actual) => {
                            Err(format!("{text:?} has {key} {actual}, expected {want}"))
                        }
                        _ => Ok(()),
                    }
                };
                check("fg", format!("{:?}", cell.fg))?;
                check("bg", format!("{:?}", cell.bg))?;
                for (key, want_set) in [("modifiers", true), ("not_modifiers", false)] {
                    for name in body.get(key).and_then(Value::as_array).into_iter().flatten() {
                        let name = name.as_str().unwrap_or("");
                        let flag = Modifier::from_name(&name.to_ascii_uppercase())
                            .ok_or_else(|| format!("unknown modifier {name}"))?;
                        if cell.modifier.contains(flag) != want_set {
                            return Err(format!(
                                "{text:?} is {}{name} (its modifiers: {:?})",
                                if want_set { "not " } else { "" },
                                cell.modifier
                            ));
                        }
                    }
                }
                return Ok(());
            }
        }
        Err(format!("{text:?} is not on the screen (occurrence {nth})"))
    }

    /// `${function/pointer}` (the last call of that function) and
    /// `${function#n/pointer}` (its n-th, negative from the newest) in any
    /// string of the step. `${request/...}` is left for answer time.
    fn fill(&self, value: &Value) -> Result<Value, String> {
        Ok(match value {
            Value::String(s) if s.contains("${") => {
                if let Some(inner) = s.strip_prefix("${").and_then(|r| r.strip_suffix('}'))
                    && !inner.contains(['{', '}'])
                    && !inner.starts_with("request")
                {
                    return self.lookup(inner);
                }
                let mut out = String::new();
                let mut rest = s.as_str();
                while let Some(start) = rest.find("${") {
                    let Some(len) = rest[start..].find('}') else {
                        break;
                    };
                    out.push_str(&rest[..start]);
                    let inner = &rest[start + 2..start + len];
                    if inner.starts_with("request") {
                        out.push_str(&rest[start..=start + len]);
                    } else {
                        match self.lookup(inner)? {
                            Value::String(v) => out.push_str(&v),
                            other => out.push_str(&other.to_string()),
                        }
                    }
                    rest = &rest[start + len + 1..];
                }
                out.push_str(rest);
                Value::String(out)
            }
            Value::Array(list) => Value::Array(list.iter().map(|v| self.fill(v)).collect::<Result<_, _>>()?),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| Ok((k.clone(), self.fill(v)?)))
                    .collect::<Result<_, String>>()?,
            ),
            other => other.clone(),
        })
    }

    fn lookup(&self, inner: &str) -> Result<Value, String> {
        let (head, pointer) = inner.split_at(inner.find('/').unwrap_or(inner.len()));
        let (function, nth) = match head.split_once('#') {
            Some((f, n)) => (f, n.parse::<i64>().map_err(|_| format!("bad index in ${{{inner}}}"))?),
            None => (head, -1),
        };
        let state = self.engine.state();
        let st = lock(&state);
        let calls: Vec<&Value> = st
            .calls
            .iter()
            .filter(|c| c.function_id == function)
            .map(|c| &c.payload)
            .collect();
        let at = if nth < 0 { calls.len() as i64 + nth } else { nth };
        let payload = usize::try_from(at)
            .ok()
            .and_then(|a| calls.get(a))
            .ok_or_else(|| format!("${{{inner}}}: {function} was called {} time(s)", calls.len()))?;
        payload
            .pointer(pointer)
            .cloned()
            .ok_or_else(|| format!("${{{inner}}}: no {pointer} in {payload}"))
    }
}

// ---------------------------------------------------------------- helpers

/// The one action key of a step (`note` and the options do not count).
fn action(step: &Value) -> Result<&'static str, String> {
    let map = step.as_object().ok_or_else(|| format!("a step is an object, not {step}"))?;
    let found: Vec<&'static str> = STEPS.iter().copied().filter(|s| map.contains_key(*s)).collect();
    match found.as_slice() {
        [one] => Ok(one),
        [] => Err(format!("no action in step {step}")),
        many => Err(format!("one action per step, found {many:?}")),
    }
}

fn str_of<'a>(v: &'a Value, what: &str) -> Result<&'a str, String> {
    v.as_str().ok_or_else(|| format!("{what} takes a string, not {v}"))
}

fn pair(v: Option<&Value>) -> Result<Option<(u16, u16)>, String> {
    let Some(v) = v else {
        return Ok(None);
    };
    let list = v.as_array().filter(|l| l.len() == 2).ok_or_else(|| format!("expected [a, b], not {v}"))?;
    let n = |v: &Value| v.as_u64().and_then(|n| u16::try_from(n).ok()).ok_or_else(|| format!("not a small number: {v}"));
    Ok(Some((n(&list[0])?, n(&list[1])?)))
}

/// `value` or `error` of a step: what a call answers.
fn outcome(step: &Value) -> Result<Option<Result<Value, String>>, String> {
    match (step.get("value"), step.get("error")) {
        (Some(_), Some(_)) => Err("give value or error, not both".to_string()),
        (Some(v), None) => Ok(Some(Ok(v.clone()))),
        (None, Some(e)) => Ok(Some(Err(str_of(e, "error")?.to_string()))),
        (None, None) => Ok(None),
    }
}

/// `count` (exact), else `min` / `max`, else at least one. Err holds the
/// expectation in words.
fn check_count(spec: &Value, found: usize) -> Result<(), String> {
    let get = |k: &str| spec.get(k).and_then(Value::as_u64).map(|n| n as usize);
    match (get("count"), get("min"), get("max")) {
        (Some(n), _, _) if found != n => Err(format!("exactly {n}")),
        (Some(_), _, _) => Ok(()),
        (None, None, None) if found == 0 => Err("at least once".to_string()),
        (None, min, max) if min.is_some_and(|m| found < m) || max.is_some_and(|m| found > m) => Err(format!(
            "between {} and {}",
            min.unwrap_or(0),
            max.map_or("any".to_string(), |m| m.to_string())
        )),
        _ => Ok(()),
    }
}

fn button(v: Option<&Value>) -> Result<MouseButton, String> {
    match v.and_then(Value::as_str).unwrap_or("left") {
        "left" => Ok(MouseButton::Left),
        "right" => Ok(MouseButton::Right),
        "middle" => Ok(MouseButton::Middle),
        other => Err(format!("unknown mouse button {other}")),
    }
}

fn modifier(name: &str) -> Result<KeyModifiers, String> {
    match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Ok(KeyModifiers::CONTROL),
        "alt" | "meta" | "option" => Ok(KeyModifiers::ALT),
        "shift" => Ok(KeyModifiers::SHIFT),
        "super" | "cmd" => Ok(KeyModifiers::SUPER),
        other => Err(format!("unknown modifier {other}")),
    }
}

/// `ctrl+s`, `shift+tab`, `alt+enter`, `esc`, `:`, `A`, `ctrl++`.
fn parse_key(spec: &str) -> Result<KeyEvent, String> {
    let (mods, name) = if spec == "+" {
        ("", "+")
    } else if let Some(head) = spec.strip_suffix("++") {
        (head, "+")
    } else {
        match spec.rfind('+') {
            Some(i) if i > 0 => (&spec[..i], &spec[i + 1..]),
            _ => ("", spec),
        }
    };
    let mut modifiers = KeyModifiers::NONE;
    for m in mods.split('+').filter(|m| !m.is_empty()) {
        modifiers |= modifier(m)?;
    }
    let mut chars = name.chars();
    let code = match (chars.next(), chars.next()) {
        (Some(c), None) => {
            if c.is_uppercase() {
                modifiers |= KeyModifiers::SHIFT;
            }
            KeyCode::Char(c)
        }
        _ => match name.to_ascii_lowercase().as_str() {
            "enter" | "return" => KeyCode::Enter,
            "esc" | "escape" => KeyCode::Esc,
            "tab" if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
            "tab" => KeyCode::Tab,
            "backtab" => {
                modifiers |= KeyModifiers::SHIFT;
                KeyCode::BackTab
            }
            "backspace" | "bs" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "insert" | "ins" => KeyCode::Insert,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "pgup" => KeyCode::PageUp,
            "pagedown" | "pgdn" => KeyCode::PageDown,
            "space" => KeyCode::Char(' '),
            "plus" => KeyCode::Char('+'),
            "null" => KeyCode::Null,
            f if f.starts_with('f') && f[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) => {
                KeyCode::F(f[1..].parse().unwrap_or(1))
            }
            other => return Err(format!("unknown key {other:?}")),
        },
    };
    Ok(KeyEvent::new(code, modifiers))
}

/// One row as (x, symbol), skipping the cells a wide character covers.
fn row_cells(buffer: &ratatui::buffer::Buffer, y: u16) -> Vec<(u16, String)> {
    let mut cells = Vec::new();
    let mut x = 0;
    while x < buffer.area.width {
        let symbol = buffer[(x, y)].symbol().to_string();
        let width = UnicodeWidthStr::width(symbol.as_str()).max(1) as u16;
        cells.push((x, symbol));
        x += width;
    }
    cells
}

fn screen_rows(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
    (0..buffer.area.height)
        .map(|y| {
            let line: String = row_cells(buffer, y).into_iter().map(|(_, s)| s).collect();
            line.trim_end().to_string()
        })
        .collect()
}

// ---------------------------------------------------------------- worlds

/// Default answers, oldest first (a later rule for the same call wins). In
/// every world `approval::list-pending` and `harness::ask::answer` have no
/// rule: the engine answers them itself (see engine.rs).
fn world_rules(name: &str) -> Option<Vec<Rule>> {
    // Real time: the app shows ages against the clock ("1m").
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let rules: Vec<(&str, Value, Value)> = match name {
        "empty" => Vec::new(),
        "default" => {
            let gate: Vec<Value> = [
                "approval::list-pending",
                "approval::resolve",
                "approval::get-settings",
                "approval::set-mode",
                "approval::approve-always",
            ]
            .iter()
            .map(|f| json!({ "function_id": f }))
            .collect();
            let ok = json!({ "ok": true });
            vec![
                ("session::list", Value::Null, json!({ "sessions": [
                    { "session_id": "s-alpha", "title": "Fix the login bug", "status": "idle",
                      "metadata": { "fs_scope": { "root": "/work/demo" }, "model": "anthropic::claude-sonnet-5-5", "surface": "tui" },
                      "updated_at": now - 60_000 },
                    { "session_id": "s-beta", "title": "Write the release notes", "status": "idle",
                      "metadata": { "fs_scope": { "root": "/work/docs" }, "surface": "tui" },
                      "updated_at": now - 3_600_000 },
                ]})),
                ("router::models::list", Value::Null, json!({ "models": [
                    { "id": "claude-sonnet-5-5", "provider": "anthropic", "display_name": "Claude Sonnet 5.5", "context_window": 200_000 },
                    { "id": "gpt-5", "provider": "openai", "display_name": "GPT-5", "context_window": 400_000 },
                ]})),
                ("router::provider::list", Value::Null, json!({ "providers": [
                    { "id": "anthropic", "available": true, "configured": true, "default_model": "claude-sonnet-5-5" },
                    { "id": "openai", "available": true, "configured": false, "default_model": "gpt-5" },
                ]})),
                ("directory::agents::list", Value::Null, json!({ "agents": [
                    { "id": "default", "name": "Default", "description": "General assistant" },
                    { "id": "coder", "name": "Coder", "description": "Writes and reviews code", "model": "anthropic::claude-sonnet-5-5" },
                ]})),
                ("directory::skills::list", Value::Null, json!({ "skills": [
                    { "id": "review", "title": "Code review" },
                ]})),
                ("directory::skills::get", Value::Null, json!({ "id": "${request/id}", "body": "Review the change line by line." })),
                ("engine::functions::list", Value::Null, json!({ "functions": gate })),
                ("approval::get-settings", Value::Null, json!({ "session_id": "${request/session_id}", "mode": "manual" })),
                ("approval::set-mode", Value::Null, json!({ "session_id": "${request/session_id}", "mode": "${request/mode}" })),
                ("approval::resolve", Value::Null, ok.clone()),
                ("approval::approve-always", Value::Null, ok.clone()),
                ("session::messages-tail", Value::Null, json!({ "has_more": false, "messages": [] })),
                ("session::messages-tail", json!({ "session_id": "s-alpha" }), json!({ "has_more": false, "messages": [
                    { "entry_id": "e-alpha-1", "message": { "role": "user", "content": [{ "type": "text", "text": "Why does the login fail?" }], "timestamp": now - 120_000 } },
                    { "entry_id": "e-alpha-2", "message": { "role": "assistant", "stop_reason": "end", "content": [{ "type": "text", "text": "The token check compares the wrong field." }], "timestamp": now - 110_000 } },
                ]})),
                ("session::messages-range", Value::Null, json!({ "messages": [] })),
                ("harness::status", Value::Null, json!({ "session_id": "${request/session_id}", "queued": [], "context": { "total": 200_000, "usable": 160_000 } })),
                ("harness::session-tree", Value::Null, json!({ "sessions": [] })),
                ("harness::observers::list", Value::Null, json!({ "observers": [] })),
                ("harness::send", Value::Null, json!({ "session_id": "${request/session_id}", "turn_id": "turn-1" })),
                ("harness::stop", Value::Null, ok.clone()),
                ("harness::compact", Value::Null, ok.clone()),
                ("harness::edit_queued", Value::Null, ok.clone()),
                ("harness::unqueue", Value::Null, ok.clone()),
                ("harness::delete-session-tree", Value::Null, json!({ "operation_id": "op-1" })),
                ("session::set-meta", Value::Null, ok.clone()),
                ("session::patch-meta", Value::Null, ok.clone()),
                ("session::fork", Value::Null, json!({ "session_id": "s-fork" })),
                ("coder::search", Value::Null, json!({ "path_matches": [
                    { "path": "/work/demo/src/main.rs", "kind": "file" },
                    { "path": "/work/demo/README.md", "kind": "file" },
                ]})),
                ("engine::traces::list", Value::Null, json!({ "traces": [] })),
                ("engine::traces::tree", Value::Null, json!({ "roots": [] })),
            ]
        }
        _ => return None,
    };
    Some(
        rules
            .into_iter()
            .map(|(function_id, pattern, value)| Rule {
                function_id: function_id.to_string(),
                pattern,
                outcome: Ok(value),
                times: None,
            })
            .collect(),
    )
}

// ---------------------------------------------------------------- regex

/// A small backtracking regex for screen checks (no crate can be added
/// under --locked): literals, `.`, `[...]` / `[^...]` with ranges, `\d \w
/// \s \D \W \S \n \t`, other escapes literal, groups `(...)` / `(?:...)`,
/// `|`, `* + ? {n} {n,} {n,m}` (greedy only), `^` and `$` at line ends.
mod re {
    pub enum Node {
        Lit(char),
        Any,
        Class(Vec<(char, char)>, bool),
        Bol,
        Eol,
        Alt(Vec<Vec<Node>>),
        Rep(Box<Node>, usize, usize),
    }

    pub struct Regex(Node);

    pub fn compile(pattern: &str) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut pos = 0;
        let alts = alternatives(&chars, &mut pos).map_err(|e| format!("regex /{pattern}/: {e}"))?;
        if pos != chars.len() {
            return Err(format!("regex /{pattern}/: unbalanced )"));
        }
        Ok(Regex(Node::Alt(alts)))
    }

    fn alternatives(c: &[char], pos: &mut usize) -> Result<Vec<Vec<Node>>, String> {
        let mut alts = vec![Vec::new()];
        while *pos < c.len() {
            match c[*pos] {
                ')' => break,
                '|' => {
                    *pos += 1;
                    alts.push(Vec::new());
                }
                _ => {
                    let node = atom(c, pos)?;
                    let node = quantifier(c, pos, node)?;
                    if let Some(seq) = alts.last_mut() {
                        seq.push(node);
                    }
                }
            }
        }
        Ok(alts)
    }

    fn class_of(e: char) -> Option<(Vec<(char, char)>, bool)> {
        let digit = vec![('0', '9')];
        let word = vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')];
        let space = vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')];
        Some(match e {
            'd' => (digit, false),
            'D' => (digit, true),
            'w' => (word, false),
            'W' => (word, true),
            's' => (space, false),
            'S' => (space, true),
            _ => return None,
        })
    }

    fn literal(e: char) -> char {
        match e {
            'n' => '\n',
            't' => '\t',
            other => other,
        }
    }

    fn atom(c: &[char], pos: &mut usize) -> Result<Node, String> {
        let ch = c[*pos];
        *pos += 1;
        Ok(match ch {
            '.' => Node::Any,
            '^' => Node::Bol,
            '$' => Node::Eol,
            '(' => {
                if c.get(*pos) == Some(&'?') && c.get(*pos + 1) == Some(&':') {
                    *pos += 2;
                }
                let alts = alternatives(c, pos)?;
                if c.get(*pos) != Some(&')') {
                    return Err("missing )".to_string());
                }
                *pos += 1;
                Node::Alt(alts)
            }
            '[' => {
                let negated = c.get(*pos) == Some(&'^');
                if negated {
                    *pos += 1;
                }
                let mut ranges = Vec::new();
                let mut first = true;
                loop {
                    let ch = *c.get(*pos).ok_or("missing ]")?;
                    *pos += 1;
                    if ch == ']' && !first {
                        break;
                    }
                    first = false;
                    let lo = if ch == '\\' {
                        let e = *c.get(*pos).ok_or("missing ]")?;
                        *pos += 1;
                        if let Some((r, false)) = class_of(e) {
                            ranges.extend(r);
                            continue;
                        }
                        literal(e)
                    } else {
                        ch
                    };
                    if c.get(*pos) == Some(&'-') && c.get(*pos + 1).is_some_and(|n| *n != ']') {
                        ranges.push((lo, c[*pos + 1]));
                        *pos += 2;
                    } else {
                        ranges.push((lo, lo));
                    }
                }
                Node::Class(ranges, negated)
            }
            '\\' => {
                let e = *c.get(*pos).ok_or("trailing \\")?;
                *pos += 1;
                match class_of(e) {
                    Some((r, negated)) => Node::Class(r, negated),
                    None => Node::Lit(literal(e)),
                }
            }
            '*' | '+' | '?' => return Err(format!("nothing to repeat before {ch}")),
            other => Node::Lit(other),
        })
    }

    fn quantifier(c: &[char], pos: &mut usize, node: Node) -> Result<Node, String> {
        let (min, max, len) = match c.get(*pos) {
            Some('*') => (0, usize::MAX, 1),
            Some('+') => (1, usize::MAX, 1),
            Some('?') => (0, 1, 1),
            Some('{') => {
                let close = c[*pos..].iter().position(|&x| x == '}');
                let body: Option<String> = close.map(|n| c[*pos + 1..*pos + n].iter().collect());
                let parsed = body.as_deref().and_then(|b| match b.split_once(',') {
                    None => b.parse().ok().map(|n| (n, n)),
                    Some((lo, "")) => lo.parse().ok().map(|n| (n, usize::MAX)),
                    Some((lo, hi)) => Some((lo.parse().ok()?, hi.parse().ok()?)),
                });
                match (parsed, close) {
                    (Some((lo, hi)), Some(n)) => (lo, hi, n + 1),
                    // Not a repetition: the brace is a literal.
                    _ => return Ok(node),
                }
            }
            _ => return Ok(node),
        };
        *pos += len;
        if c.get(*pos) == Some(&'?') {
            *pos += 1;
        }
        Ok(Node::Rep(Box::new(node), min, max))
    }

    fn step(nodes: &[Node], t: &[char], i: usize, k: &mut dyn FnMut(usize) -> bool) -> bool {
        let Some((node, rest)) = nodes.split_first() else {
            return k(i);
        };
        match node {
            Node::Lit(c) => t.get(i) == Some(c) && step(rest, t, i + 1, k),
            Node::Any => t.get(i).is_some_and(|c| *c != '\n') && step(rest, t, i + 1, k),
            Node::Class(ranges, negated) => {
                t.get(i).is_some_and(|c| ranges.iter().any(|(lo, hi)| lo <= c && c <= hi) != *negated)
                    && step(rest, t, i + 1, k)
            }
            Node::Bol => (i == 0 || t[i - 1] == '\n') && step(rest, t, i, k),
            Node::Eol => (i == t.len() || t[i] == '\n') && step(rest, t, i, k),
            Node::Alt(alts) => {
                for alt in alts {
                    if step(alt, t, i, &mut |j| step(rest, t, j, &mut *k)) {
                        return true;
                    }
                }
                false
            }
            Node::Rep(inner, min, max) => repeat(inner, *min, *max, rest, t, i, k),
        }
    }

    fn repeat(
        inner: &Node,
        min: usize,
        max: usize,
        rest: &[Node],
        t: &[char],
        i: usize,
        k: &mut dyn FnMut(usize) -> bool,
    ) -> bool {
        let next_max = if max == usize::MAX { max } else { max.saturating_sub(1) };
        if max > 0
            && step(std::slice::from_ref(inner), t, i, &mut |j| {
                (j != i || min > 0) && repeat(inner, min.saturating_sub(1), next_max, rest, t, j, &mut *k)
            })
        {
            return true;
        }
        min == 0 && step(rest, t, i, k)
    }

    impl Regex {
        /// Non-overlapping matches, leftmost first.
        pub fn count(&self, text: &str) -> usize {
            let t: Vec<char> = text.chars().collect();
            let (mut n, mut i) = (0, 0);
            while i <= t.len() {
                let mut end = None;
                if step(std::slice::from_ref(&self.0), &t, i, &mut |j| {
                    end = Some(j);
                    true
                }) {
                    n += 1;
                    i = end.unwrap_or(i).max(i + 1);
                } else {
                    i += 1;
                }
            }
            n
        }
    }
}

#[cfg(test)]
mod driver_tests {
    use super::*;

    #[test]
    fn regex_counts_like_a_regex() {
        let n = |p: &str, t: &str| re::compile(p).unwrap().count(t);
        assert_eq!(n("ab+c", "abbbc ac abc"), 2);
        assert_eq!(n("^\\s*>", "x\n  > y\n>z"), 2);
        assert_eq!(n("(cat|dog)s?$", "cats\ndog\nbird"), 2);
        assert_eq!(n("[^a-c]{2}x", "zzx abx"), 1);
        assert_eq!(n("\\d{2,3}%", "5% 42% 1234%"), 2);
        assert_eq!(n("a.c", "a\nc abc"), 1);
        assert!(re::compile("(ab").is_err());
    }

    #[test]
    fn keys_parse_like_crossterm_reports_them() {
        let k = |s: &str| parse_key(s).unwrap();
        assert_eq!(k("ctrl+s"), KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(k("shift+tab"), KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert_eq!(k("A"), KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert_eq!(k("ctrl++"), KeyEvent::new(KeyCode::Char('+'), KeyModifiers::CONTROL));
        assert_eq!(k("+"), KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
        assert_eq!(k("f1"), KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));
        assert!(parse_key("hyper+x").is_err());
    }

    #[test]
    fn filters_and_subsets_match_like_the_engine() {
        assert!(engine::filter_matches(&engine::session_filter("s1"), &json!({ "session_id": "s1" })));
        assert!(!engine::filter_matches(&engine::session_filter("s1"), &json!({ "session_id": "s2" })));
        assert!(engine::filter_matches(
            &json!({ "input.message.role": { "$in": ["assistant"] } }),
            &json!({ "message": { "role": "assistant" } })
        ));
        assert!(matches(&json!({ "a": [1, { "b": 2 }] }), &json!({ "a": [1, { "b": 2, "c": 3 }], "d": 4 })));
        assert!(!matches(&json!({ "a": [1] }), &json!({ "a": [1, 2] })));
    }
}

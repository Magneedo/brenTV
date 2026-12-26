//! The window on Linux: a Wayland surface, painted by the program itself.

mod dbus;
mod speak;
mod surface;
mod video;

use std::fs::Permissions;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use brentv::app::{NAME, Shell, VERSION};
use brentv::jobs;
use brentv::ui::{Cursor, Event, Key, Mods, System};
use speak::{Voice, Wish};
use surface::{Memory, Surface};
use video::Video;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as Pressed, NamedKey};
use winit::platform::wayland::WindowAttributesExtWayland;
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::{CursorIcon, Fullscreen, UserAttentionType, Window, WindowId};

const APP: &str = "xyz.brendynmarroquin.brentv";
/// One notch of a mouse wheel, in points.
const NOTCH: f32 = 53.0;

enum News {
    Replies,
    /// Somebody started the program again.
    Raise,
    Wish(Wish),
}

struct Desktop(Option<smithay_clipboard::Clipboard>);

impl System for Desktop {
    fn copy(&mut self, text: &str) {
        if let Some(c) = &self.0 {
            c.store(text);
        }
    }

    fn paste(&mut self) -> Option<String> {
        self.0.as_ref()?.load().ok()
    }

    fn open(&mut self, url: &str) {
        let started = std::process::Command::new("xdg-open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .spawn();
        if let Ok(mut child) = started {
            std::thread::spawn(move || child.wait());
        }
    }
}

struct Program {
    proxy: EventLoopProxy<News>,
    /// What [`prepare`] makes ready, and the size it does it for.
    ready: Option<JoinHandle<(Shell, Option<Arc<Memory>>)>>,
    size: Receiver<Size>,
    open: Option<Open>,
    clipboard: bool,
}

struct Open {
    // Dropped in this order: the first ones use the window's connection.
    shell: Shell,
    video: Option<Video>,
    /// Players on their way out: that may take a moment.
    ending: Vec<JoinHandle<()>>,
    surface: Surface,
    window: Arc<Window>,
    size: PhysicalSize<u32>,
    mouse: PhysicalPosition<f64>,
    cursor: Option<Cursor>,
    writing: bool,
    full: bool,
    rest: Rest,
    voice: Voice,
}

/// What was painted stays in memory only while it changes.
#[derive(PartialEq)]
enum Rest {
    /// Nothing was painted yet.
    New,
    Painted(Instant),
    Resting,
}

const QUIET: Duration = Duration::from_secs(2);

/// Size of the window in pixels, and how many of them make a point.
type Size = (u32, u32, f32);

/// Opens the library and makes the first frame ready, while the window is on
/// its way.
fn prepare(folder: PathBuf, size: Sender<Size>) -> (Shell, Option<Arc<Memory>>) {
    let mut shell = Shell::new(Box::new(Desktop(None)), &folder);
    let last = shell.app.store.state.window;
    let last = last.filter(|s| s.0 >= 200 && s.1 >= 200 && s.2 > 0.0);
    let (w, h, scale) = last.unwrap_or((1280, 720, 1.0));
    let _ = size.send((w, h, scale));
    let memory = Memory::new(w as usize, h as usize).map(Arc::new).ok();
    if let Some(memory) = memory.clone() {
        std::thread::spawn(move || memory.reserve());
    }
    shell.ui.resize(w as i32, h as i32, scale);
    shell.settle();
    shell.ui.canvas.prepare(&mut shell.ui.fonts);
    (shell, memory)
}

fn folder(variable: &str, usual: &str) -> PathBuf {
    let set = std::env::var_os(variable).map(PathBuf::from);
    let set = set.filter(|p| p.is_absolute());
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(usual);
    set.unwrap_or_else(home).join(APP)
}

impl Program {
    fn start(&mut self, events: &ActiveEventLoop) -> Result<Open> {
        let (w, h, scale) = self.size.recv().unwrap_or((1280, 720, 1.0));
        let look = Window::default_attributes()
            .with_title(NAME)
            .with_name(APP, APP)
            .with_inner_size(LogicalSize::new(w as f32 / scale, h as f32 / scale));
        let window = Arc::new(events.create_window(look)?);
        let handles = (
            window.display_handle()?.as_raw(),
            window.window_handle()?.as_raw(),
        );
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(surface)) = handles
        else {
            bail!("this is not a Wayland display");
        };
        let ready = self.ready.take().and_then(|s| s.join().ok());
        let (mut shell, memory) = ready.context("the start failed")?;
        let (display, surface) = (display.display.as_ptr(), surface.surface.as_ptr());
        let surface = unsafe { Surface::new(display, surface, memory) }?;
        // What arrived before anybody listened.
        shell.news();
        Ok(Open {
            shell,
            video: None,
            ending: Vec::new(),
            surface,
            size: window.inner_size(),
            window,
            mouse: PhysicalPosition::default(),
            cursor: Some(Cursor::Arrow),
            writing: false,
            full: false,
            rest: Rest::New,
            voice: Voice::start({
                let proxy = self.proxy.clone();
                move |wish| drop(proxy.send_event(News::Wish(wish)))
            }),
        })
    }
}

impl Open {
    fn clipboard(&self) -> Option<smithay_clipboard::Clipboard> {
        match self.window.display_handle().ok()?.as_raw() {
            // The connection outlives the clipboard; see `Open`.
            RawDisplayHandle::Wayland(d) => {
                Some(unsafe { smithay_clipboard::Clipboard::new(d.display.as_ptr()) })
            }
            _ => None,
        }
    }

    fn point(&self, at: PhysicalPosition<f64>) -> (f32, f32) {
        let scale = self.shell.ui.canvas.scale as f64;
        ((at.x / scale) as f32, (at.y / scale) as f32)
    }

    fn event(&mut self, event: Event) {
        if self.shell.event(event) {
            self.window.request_redraw();
        }
        self.show_cursor();
    }

    fn show_cursor(&mut self) {
        let cursor = (!self.shell.app.hides_cursor()).then_some(self.shell.ui.cursor);
        if cursor == self.cursor {
            return;
        }
        self.window.set_cursor_visible(cursor.is_some());
        self.window.set_cursor(match cursor {
            Some(Cursor::Hand) => CursorIcon::Pointer,
            Some(Cursor::Beam) => CursorIcon::Text,
            _ => CursorIcon::Default,
        });
        self.cursor = cursor;
    }

    /// Starts, resizes or ends the player in the window as the app wants it.
    fn show_video(&mut self) {
        // The ones that ended.
        self.ending.retain(|painter| !painter.is_finished());
        let app = &mut self.shell.app;
        let full = app.is_fullscreen();
        if full != self.full {
            self.full = full;
            self.window
                .set_fullscreen(full.then_some(Fullscreen::Borderless(None)));
        }
        if !app.has_video()
            && let Some(video) = self.video.take()
        {
            self.ending.push(video.end());
            self.window.set_transparent(false);
        }
        let size = (self.size.width as i32, self.size.height as i32);
        if let Some((options, link)) = app.new_video() {
            self.ending.extend(self.video.take().map(Video::end));
            self.window.set_transparent(true);
            let below = self
                .surface
                .below()
                .context("the compositor has no subsurfaces");
            let started = below.and_then(|below| {
                let logical = self.size.to_logical::<f64>(self.window.scale_factor());
                below.size(logical.width.round() as i32, logical.height.round() as i32);
                Video::new(&options, link, below, size, || {
                    jobs::reply(|app: &mut brentv::app::App| app.video_shows());
                })
            });
            match started {
                Ok(video) => self.video = Some(video),
                Err(e) => app.video_failed(&e),
            }
        }
        if let Some(video) = &self.video {
            video.resize(size.0, size.1);
        }
    }

    fn paint(&mut self) -> Result<()> {
        let (w, h) = (self.size.width as usize, self.size.height as usize);
        if w == 0 || h == 0 {
            return Ok(());
        }
        let scale = self.window.scale_factor() as f32;
        self.shell.ui.resize(w as i32, h as i32, scale);
        self.shell.settle();
        self.show_cursor();
        // Not before everything has come to rest.
        let soon = Instant::now() + Duration::from_millis(50);
        if self.shell.ui.listen && self.shell.next().is_none_or(|t| t > soon) {
            self.voice.show(&self.shell.ui, (0, 0));
        }
        let ui = &mut self.shell.ui;
        if ui.canvas.changed().is_empty() {
            return Ok(());
        }
        let (pixels, age) = self.surface.pixels(w, h)?;
        let area = ui.canvas.paint(&mut ui.fonts, pixels, w, age);
        self.window.pre_present_notify();
        self.surface.show(area);
        self.rest = Rest::Painted(Instant::now());
        jobs::begin();
        // Input methods are told where the text is.
        let writing = self.shell.ui.writing;
        if writing.is_some() != self.writing {
            self.writing = writing.is_some();
            self.window.set_ime_allowed(self.writing);
        }
        if let Some(r) = writing {
            let s = self.shell.ui.canvas.scale;
            let at = PhysicalPosition::new(r.x * s, r.y * s);
            self.window
                .set_ime_cursor_area(at, PhysicalSize::new(r.w * s, r.h * s));
        }
        Ok(())
    }

    fn key(&mut self, key: KeyEvent) {
        let code = match &key.logical_key {
            Pressed::Character(c) => c.chars().next().map(Key::Char),
            Pressed::Named(named) => match named {
                NamedKey::Enter => Some(Key::Enter),
                NamedKey::Escape => Some(Key::Escape),
                NamedKey::Tab => Some(Key::Tab),
                NamedKey::Space => Some(Key::Char(' ')),
                NamedKey::ArrowLeft => Some(Key::Left),
                NamedKey::ArrowRight => Some(Key::Right),
                NamedKey::ArrowUp => Some(Key::Up),
                NamedKey::ArrowDown => Some(Key::Down),
                NamedKey::PageUp => Some(Key::PageUp),
                NamedKey::PageDown => Some(Key::PageDown),
                NamedKey::Home => Some(Key::Home),
                NamedKey::End => Some(Key::End),
                NamedKey::Backspace => Some(Key::Backspace),
                NamedKey::Delete => Some(Key::Delete),
                NamedKey::ContextMenu => Some(Key::Menu),
                NamedKey::MediaTrackNext | NamedKey::ChannelUp => Some(Key::Next),
                NamedKey::MediaTrackPrevious | NamedKey::ChannelDown => Some(Key::Previous),
                NamedKey::MediaPlayPause => Some(Key::PlayPause),
                NamedKey::MediaPlay => Some(Key::Play),
                NamedKey::MediaPause => Some(Key::Pause),
                NamedKey::F1 => Some(Key::F(1)),
                NamedKey::F2 => Some(Key::F(2)),
                NamedKey::F3 => Some(Key::F(3)),
                NamedKey::F4 => Some(Key::F(4)),
                NamedKey::F5 => Some(Key::F(5)),
                NamedKey::F6 => Some(Key::F(6)),
                NamedKey::F7 => Some(Key::F(7)),
                NamedKey::F8 => Some(Key::F(8)),
                NamedKey::F9 => Some(Key::F(9)),
                _ => None,
            },
            _ => None,
        };
        if key.state == ElementState::Released {
            if let Some(code) = code {
                self.event(Event::KeyUp(code));
            }
            return;
        }
        self.shell.ui.repeat = key.repeat;
        let text = key.text.map(|t| t.to_string()).unwrap_or_default();
        if let Some(code) = code {
            self.event(Event::Key(code, text));
        } else if !text.is_empty() && !text.contains(char::is_control) {
            self.event(Event::Commit(text));
        }
    }

    fn window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Resized(size) => {
                self.size = size;
                self.window.request_redraw();
            }
            WindowEvent::Focused(on) => {
                self.voice.active(on);
                self.shell.app.active(on);
            }
            WindowEvent::ScaleFactorChanged { .. } => self.window.request_redraw(),
            WindowEvent::ModifiersChanged(m) => {
                let m = m.state();
                self.shell.ui.mods = Mods {
                    ctrl: m.control_key(),
                    alt: m.alt_key(),
                    shift: m.shift_key(),
                    logo: m.super_key(),
                };
            }
            WindowEvent::KeyboardInput { event, .. } => self.key(event),
            WindowEvent::Ime(Ime::Commit(text)) => self.event(Event::Commit(text)),
            WindowEvent::Ime(Ime::Preedit(text, _)) => self.event(Event::Preedit(text)),
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = position;
                self.event(Event::Move(0, self.point(position)));
            }
            WindowEvent::CursorLeft { .. } => self.event(Event::Leave),
            WindowEvent::MouseInput { state, button, .. } => match (button, state) {
                (MouseButton::Left, ElementState::Pressed) => {
                    self.event(Event::Down(0, self.point(self.mouse)));
                }
                (MouseButton::Left, _) => self.event(Event::Up(0)),
                (MouseButton::Right, ElementState::Pressed) => self.event(Event::Secondary),
                // The mouse's Back button leaves what is open.
                (MouseButton::Back, ElementState::Pressed) => {
                    self.event(Event::Key(Key::Escape, String::new()));
                }
                _ => {}
            },
            WindowEvent::MouseWheel { delta, phase, .. } => {
                let (by, resting) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => ((x * NOTCH, y * NOTCH), false),
                    MouseScrollDelta::PixelDelta(d) => (self.point(d), true),
                };
                if by != (0.0, 0.0) {
                    self.event(Event::Wheel(by, resting));
                }
                if phase == TouchPhase::Ended {
                    self.event(Event::WheelEnd);
                    self.window.request_redraw();
                }
            }
            WindowEvent::Touch(touch) => {
                let (finger, at) = (touch.id + 1, self.point(touch.location));
                self.event(match touch.phase {
                    TouchPhase::Started => Event::Down(finger, at),
                    TouchPhase::Moved => Event::Move(finger, at),
                    TouchPhase::Ended => Event::Up(finger),
                    TouchPhase::Cancelled => Event::Cancel,
                });
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.paint() {
                    eprintln!("brentv: cannot draw: {e}");
                }
            }
            _ => {}
        }
    }

    /// Remembers the size of the window for the next start.
    fn close(&mut self) {
        let size = (
            self.size.width,
            self.size.height,
            self.window.scale_factor() as f32,
        );
        let store = &mut self.shell.app.store;
        if self.rest != Rest::New && !self.full && store.state.window != Some(size) {
            store.state.window = Some(size);
            store.touch();
        }
    }
}

impl ApplicationHandler<News> for Program {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.open.is_some() {
            return;
        }
        let proxy = self.proxy.clone();
        let _ = jobs::WAKE.set(Box::new(move || {
            let _ = proxy.send_event(News::Replies);
        }));
        match self.start(events) {
            Ok(open) => self.open = Some(open),
            Err(e) => {
                eprintln!("brentv: {e:#}");
                std::process::exit(1);
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let WindowEvent::CloseRequested = event {
            return events.exit();
        }
        if let Some(open) = &mut self.open {
            open.window_event(event);
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, news: News) {
        let Some(open) = &mut self.open else { return };
        match news {
            News::Replies => open.shell.news(),
            News::Raise => {
                open.window.focus_window();
                let look = Some(UserAttentionType::Informational);
                open.window.request_user_attention(look);
            }
            News::Wish(Wish::Listen(on)) => {
                open.shell.ui.listen = on;
                open.shell.news();
            }
            News::Wish(Wish::Press(id)) => open.shell.activate(id),
            News::Wish(Wish::Focus(id)) => {
                open.shell.ui.focus_on(id);
                open.shell.news();
            }
        }
        open.window.request_redraw();
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let Some(open) = &mut self.open else { return };
        if open.rest != Rest::New && !self.clipboard {
            // Takes a while, and nobody needs it before the first frame.
            self.clipboard = true;
            open.shell.ui.system = Box::new(Desktop(open.clipboard()));
        }
        if open.shell.next().is_some_and(|t| t <= Instant::now()) {
            open.shell.tick();
            open.window.request_redraw();
        }
        if open.rest != Rest::New {
            open.show_video();
            open.surface.stay_awake(open.shell.app.is_watched());
        }
        let mut next = open.shell.next();
        if let Rest::Painted(at) = open.rest {
            if at.elapsed() >= QUIET {
                open.surface.rest();
                give_back();
                open.rest = Rest::Resting;
            } else {
                next = Some(next.map_or(at + QUIET, |t| t.min(at + QUIET)));
            }
        }
        events.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// Asks a running brenTV to show its window. One that is about to end does
/// not answer.
fn raise(path: &Path) -> bool {
    let answer = || {
        let mut other = UnixStream::connect(path)?;
        other.set_read_timeout(Some(Duration::from_secs(2)))?;
        other.read_exact(&mut [0])
    };
    answer().is_ok()
}

/// Makes sure that only one program uses the folder: a later one asks it to
/// show its window, and ends.
fn single(folder: &Path) -> Result<Option<UnixListener>> {
    use std::os::fd::IntoRawFd;
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let path = run.map(|run| run.join(format!("{APP}.sock")));
    if path.as_ref().is_some_and(|p| raise(p)) {
        std::process::exit(0);
    }
    let failed = || format!("cannot open the library in {}", folder.display());
    std::fs::create_dir_all(folder).with_context(failed)?;
    // Lists hold addresses with a login in them.
    let _ = std::fs::set_permissions(folder, Permissions::from_mode(0o700));
    let lock = std::fs::File::create(folder.join("lock"))
        .with_context(failed)?
        .into_raw_fd();
    // One that was just closed may still have a recording to finish.
    let until = Instant::now() + Duration::from_secs(300);
    while unsafe { libc::flock(lock, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        if Instant::now() > until {
            bail!("{} is in use by another brenTV", folder.display());
        }
        std::thread::sleep(Duration::from_millis(50));
        if path.as_ref().is_some_and(|p| raise(p)) {
            std::process::exit(0);
        }
    }
    let Some(path) = path else { return Ok(None) };
    let _ = std::fs::remove_file(&path);
    Ok(UnixListener::bind(&path).ok())
}

unsafe extern "C" {
    fn mallopt(what: i32, value: i32) -> i32;
    fn malloc_trim(keep: usize) -> i32;
}

fn give_back() {
    #[cfg(target_env = "gnu")]
    unsafe {
        malloc_trim(0);
    }
}

/// Has all threads share a few heaps, and gives large blocks back when they
/// are freed: less memory, and no page by page growth on the threads.
fn save_memory() {
    const ARENA_MAX: i32 = -8;
    const MMAP_THRESHOLD: i32 = -3;
    #[cfg(target_env = "gnu")]
    unsafe {
        mallopt(ARENA_MAX, 4);
        mallopt(MMAP_THRESHOLD, 256 << 10);
    }
}

fn main() {
    save_memory();
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--version") => return println!("{NAME} {VERSION}"),
        Some("--help") => return println!("Usage: brentv [--list-xtream SOURCE]"),
        Some("--list-xtream") => {
            let data = folder("XDG_DATA_HOME", ".local/share");
            let Some(id) = args.next().and_then(|s| s.parse().ok()) else {
                eprintln!("Usage: brentv --list-xtream SOURCE");
                std::process::exit(2);
            };
            match brentv::store::xtream_list(&data, id) {
                Ok(list) => {
                    let _ = std::io::stdout().write_all(&list);
                }
                Err(e) => {
                    eprintln!("brentv: {e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        _ => {}
    }
    let fail = |e: &dyn std::fmt::Display| -> ! {
        eprintln!("brentv: {e}");
        std::process::exit(1);
    };
    let data = folder("XDG_DATA_HOME", ".local/share");
    let listener = single(&data).unwrap_or_else(|e| fail(&format!("{e:#}")));
    let (sender, size) = channel();
    let ready = std::thread::Builder::new()
        .spawn(move || prepare(data, sender))
        .ok();
    let events = EventLoop::with_user_event().build();
    let events = events.unwrap_or_else(|e| fail(&format!("no Wayland display: {e}")));
    let proxy = events.create_proxy();
    if let Some(listener) = listener {
        let proxy = proxy.clone();
        std::thread::spawn(move || {
            let raised = |other: std::io::Result<UnixStream>| {
                let raised = proxy.send_event(News::Raise).is_ok();
                raised.then(|| other.and_then(|mut other| other.write_all(&[1])))
            };
            listener.incoming().map_while(raised).count()
        });
    }
    let mut program = Program {
        proxy,
        ready,
        size,
        open: None,
        clipboard: false,
    };
    let end = events.run_app(&mut program);
    // The window was closed, or the desktop went away.
    if let Some(mut open) = program.open.take() {
        open.close();
        let Open {
            mut shell,
            video,
            mut ending,
            surface,
            window,
            voice,
            ..
        } = open;
        ending.extend(video.map(Video::end));
        ending.into_iter().for_each(|painter| drop(painter.join()));
        // The clipboard goes with the connection.
        shell.ui.system = Box::new(Desktop(None));
        drop((surface, window, voice));
        shell.app.finish();
    }
    jobs::finish();
    if let Err(e) = end {
        fail(&e);
    }
}

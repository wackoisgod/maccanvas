mod controls;
mod desktop;
mod dialogs;
mod input;
mod model;
#[cfg(test)]
mod tests;
use gpui::{prelude::*, *};
use input::Field;
use maccanvas::error::Error;
use model::Fields;
pub use model::{App, CodecGuide, FileRow, Machine, TrafficBar};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    borrow::Cow,
    cell::RefCell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

pub use gpui::MouseButton as PointerEventButton;
#[derive(PartialEq)]
pub enum PointerEventKind {
    Down,
    Up,
    Move,
    Cancel,
}
pub struct PointerEvent {
    pub kind: PointerEventKind,
    pub button: MouseButton,
}
pub struct WheelEvent {
    pub delta_x: f32,
    pub delta_y: f32,
}
pub enum Video {
    Gpu(Arc<maccanvas::render::gpu::nvdec::Frame>),
    Software(Arc<RenderImage>),
}

pub fn rgba_image(width: u32, height: u32, mut rgba: Vec<u8>) -> Arc<RenderImage> {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let pixels =
        image::RgbaImage::from_raw(width, height, rgba).expect("validated RGBA dimensions");
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

struct Assets;
impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        macro_rules! icons {
            ($($name:literal),*) => {match path {
                $($name=>Some(Cow::Borrowed(&include_bytes!(concat!("../assets/",$name,".svg"))[..])),)*
                _=>None,
            }}
        }
        Ok(icons!(
            "sidebar",
            "audio",
            "check",
            "clipboard",
            "folder",
            "fullscreen",
            "info",
            "refresh",
            "tune"
        ))
    }
    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

struct Viewer {
    app: App,
    focus: FocusHandle,
    logo: Arc<RenderImage>,
    mark: Arc<RenderImage>,
    video: Rc<desktop::Presenter>,
    inputs: Vec<Entity<input::Input>>,
    menu: Option<&'static str>,
    holding: Vec<MouseButton>,
    scroll: ScrollHandle,
    sidebar_width: f32,
    sidebar_time: Instant,
    was_connected: bool,
    was_modal: bool,
    palette: controls::Palette,
}

impl Viewer {
    fn new(app: App, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_window_title("MacCanvas");
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            app.hwnd.set(handle.hwnd.get());
        }
        let guard = app.clone();
        window.on_window_should_close(cx, move |_, _| guard.can_close());
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.observe_window_activation(window, |this, window, _| {
            if !window.is_window_active() {
                this.release();
                this.video.cursor_visible(true);
            }
        })
        .detach();
        let receiver = app.notifications.clone();
        cx.spawn_in(window, async move |view, cx| {
            let period = Duration::from_millis(16);
            let mut deadline = Instant::now();
            loop {
                let timer = cx
                    .background_executor()
                    .timer(deadline.saturating_duration_since(Instant::now()));
                futures::future::select(Box::pin(timer), Box::pin(receiver.recv())).await;
                let tick = Instant::now() >= deadline;
                if tick {
                    deadline = Instant::now() + period;
                }
                let Ok(pending) = view.update_in(cx, |viewer, window, cx| {
                    let app = &viewer.app;
                    if tick {
                        app.tick();
                    } else {
                        app.video_frame_ready();
                    }
                    if app.quit.get() {
                        window.remove_window();
                    }
                    if app.dirty.replace(false) {
                        cx.notify();
                    }
                    app.drag.take()
                }) else {
                    break;
                };
                // OLE enters its own message loop. Don't hold a viewer or session borrow here.
                if let Some(drag) = pending {
                    let result = drag.run();
                    let _ = view.update_in(cx, |viewer, _, _| {
                        viewer.release();
                        if let Err(e) = result {
                            viewer.app.set_error_text(e.to_string().into());
                        }
                    });
                }
            }
        })
        .detach();
        let load_icon = |bytes: &[u8]| {
            let image = image::load_from_memory(bytes)
                .expect("generated icon")
                .into_rgba8();
            rgba_image(image.width(), image.height(), image.into_raw())
        };
        let logo = load_icon(include_bytes!(concat!(env!("OUT_DIR"), "/logo.png")));
        let mark = load_icon(include_bytes!(concat!(env!("OUT_DIR"), "/mark.png")));
        let inputs = Field::ALL
            .iter()
            .map(|field| cx.new(|cx| input::Input::new(*field, app.clone(), cx)))
            .collect();
        Self {
            scroll: ScrollHandle::new(),
            sidebar_width: if app.get_sidebar_open() { 320. } else { 0. },
            sidebar_time: Instant::now(),
            app,
            focus,
            logo,
            mark,
            video: Default::default(),
            inputs,
            menu: None,
            holding: vec![],
            was_connected: false,
            was_modal: false,
            palette: controls::Palette::new(false, true),
        }
    }
    fn release(&mut self) {
        self.holding.clear();
        self.app.release_input();
    }
    fn remote(&self, window: &Window) -> bool {
        self.focus.is_focused(window) && self.app.get_connected() && !self.app.get_modal_open()
    }
    fn key(&mut self, k: &Keystroke, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if down && k.key == "escape" && self.menu.is_some() {
            self.menu = None;
            cx.notify();
            cx.stop_propagation();
        } else if down && k.key == "tab" && !self.remote(window) {
            if k.modifiers.shift {
                window.focus_prev(cx)
            } else {
                window.focus_next(cx)
            }
            cx.stop_propagation();
        } else if down && k.key == "escape" && self.app.get_modal_open() {
            self.close_dialog();
            cx.stop_propagation();
        } else if self.remote(window) && self.app.keyboard_event(k.clone(), down) {
            cx.stop_propagation();
            window.prevent_default();
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let connected = self.app.get_connected();
        let modal = self.app.get_modal_open();
        if connected && !modal && (!self.was_connected || self.was_modal) {
            window.focus(&self.focus, cx);
        }
        if (!connected && self.was_connected) || modal && !self.was_modal {
            self.release();
            self.menu = None;
            window.focus(&self.focus, cx);
        }
        self.was_connected = connected;
        self.was_modal = modal;
        let immersive = connected && self.app.fields.borrow().immersive;
        if window.is_fullscreen() != immersive {
            window.toggle_fullscreen();
        }
        if !connected && self.app.fields.borrow().immersive {
            self.app.edit(|d| d.immersive = false);
        }
        let remote = self.remote(window);
        if self.app.get_canvas_focused() && !remote {
            self.release();
        }
        self.app.set_canvas_focused(remote);
        let d = self.app.fields.borrow();
        self.palette = controls::Palette::new(d.dark_theme, d.glass_enabled);
        let p = self.palette;
        let mut layout = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .font_family("Segoe UI")
            .text_size(px(13.))
            .line_height(px(18.))
            .text_color(p.ink)
            .bg(p.back)
            .track_focus(&self.focus)
            .on_key_down(
                cx.listener(|this, e: &KeyDownEvent, w, cx| this.key(&e.keystroke, true, w, cx)),
            )
            .on_key_up(
                cx.listener(|this, e: &KeyUpEvent, w, cx| this.key(&e.keystroke, false, w, cx)),
            )
            .on_modifiers_changed(cx.listener(|this, e: &ModifiersChangedEvent, w, _| {
                if this.remote(w) {
                    this.app.keyboard_event(
                        Keystroke {
                            modifiers: e.modifiers,
                            key: String::new(),
                            key_char: None,
                        },
                        true,
                    );
                }
            }));
        let mut main = div().flex().flex_1().min_h_0().gap(px(14.));
        if !immersive {
            layout = layout
                .p(px(12.))
                .gap(px(12.))
                .child(self.toolbar(&d, window, cx));
            let target = if d.sidebar_open { 320. } else { 0. };
            if self.sidebar_width != target {
                let elapsed = self.sidebar_time.elapsed().as_secs_f32().min(0.032);
                let step = if d.motion_enabled {
                    elapsed * 1600.
                } else {
                    320.
                };
                self.sidebar_width += (target - self.sidebar_width).clamp(-step, step);
                window.request_animation_frame();
            }
            self.sidebar_time = Instant::now();
            if self.sidebar_width > 0. {
                let sidebar = self.sidebar(&d, cx);
                main = if self.sidebar_width >= 320. {
                    main.child(sidebar)
                } else {
                    main.gap(px(14. * self.sidebar_width / 320.)).child(
                        div()
                            .w(px(self.sidebar_width))
                            .flex_none()
                            .h_full()
                            .overflow_hidden()
                            .opacity((self.sidebar_width / 240.).min(1.))
                            .child(sidebar.h_full()),
                    )
                };
            }
        }
        main = main.child(self.desktop(&d, window, cx));
        layout = layout.child(main);
        if !immersive {
            layout = layout.child(self.footer(&d));
        }
        if d.update_banner && !modal {
            layout = layout.child(self.update_banner(&d, cx));
        }
        if modal {
            layout = layout.child(self.dialog(&d, cx));
        }
        layout
    }
}

pub fn run(app: App) -> maccanvas::error::Result<()> {
    let failure = Rc::new(RefCell::new(None));
    let error = failure.clone();
    let platform = gpui_platform_windows::WindowsPlatform::new(false)
        .map_err(|e| Error::Display(e.to_string()))?;
    Application::with_platform(Rc::new(platform))
        .with_assets(Assets)
        .run(move |cx| {
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            let bounds = Bounds::centered(None, size(px(1240.), px(820.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(820.), px(560.))),
                ..Default::default()
            };
            let opening = cx.open_window(options, move |window, cx| {
                cx.new(|cx| Viewer::new(app, window, cx))
            });
            cx.spawn(async move |cx| {
                if let Err(e) = opening.await {
                    error.replace(Some(Error::Display(e.to_string())));
                    cx.update(|cx| cx.quit());
                } else {
                    cx.update(|cx| cx.activate(true));
                }
            })
            .detach();
        });
    failure.take().map_or(Ok(()), Err)
}

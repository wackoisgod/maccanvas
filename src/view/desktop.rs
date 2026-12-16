use super::App;
use super::controls::*;
use super::*;
use std::cell::{Cell, OnceCell};
use windows::Win32::UI::WindowsAndMessaging::ShowCursor;

#[derive(Default)]
pub(super) struct Presenter {
    token: OnceCell<Arc<RenderImage>>,
    serial: Cell<u64>,
    hidden: Cell<bool>,
    previous: RefCell<Option<Arc<RenderImage>>>,
    previous_cursor: RefCell<Option<Arc<RenderImage>>>,
    fallback: Cell<bool>,
}
impl Drop for Presenter {
    fn drop(&mut self) {
        self.cursor_visible(true);
    }
}
impl Presenter {
    pub fn cursor_visible(&self, visible: bool) {
        if self.hidden.replace(!visible) == visible {
            // SAFETY: balance one hide/show pair on this window's UI thread.
            unsafe {
                ShowCursor(visible);
            }
        }
    }
    fn retain(
        slot: &RefCell<Option<Arc<RenderImage>>>,
        next: Option<Arc<RenderImage>>,
        w: &mut Window,
    ) {
        if let Some(old) = slot.replace(next)
            && slot.borrow().as_ref().is_none_or(|new| old.id != new.id)
        {
            let _ = w.drop_image(old);
        }
    }
    fn paint(&self, app: &App, b: Bounds<Pixels>, w: &mut Window) -> Result<()> {
        let scale = w.scale_factor();
        let size_changed = {
            let mut d = app.fields.borrow_mut();
            let changed = app.scale.replace(scale) != scale
                || d.canvas_width != f32::from(b.size.width)
                || d.canvas_height != f32::from(b.size.height);
            d.canvas_width = b.size.width.into();
            d.canvas_height = b.size.height.into();
            d.canvas_origin_x = b.left().into();
            d.canvas_origin_y = b.top().into();
            changed
        };
        if size_changed {
            app.canvas_resized();
        }
        let d = app.fields.borrow();
        let rect = Bounds::new(
            b.origin + point(px(d.draw_left), px(d.draw_top)),
            size(px(d.draw_width), px(d.draw_height)),
        );
        let radius = if !d.immersive && d.draw_left < 1. && d.draw_top < 1. {
            20.
        } else {
            0.
        };
        let corners = Corners::all(px(radius));
        let video = app.video.borrow();
        let mut software = None;
        let mut import_error = None;
        if let Some(frame) = video.as_ref()
            && d.draw_width > 0.
            && d.draw_height > 0.
        {
            match frame {
                Video::Gpu(frame) => {
                    let token = self.token.get_or_init(|| rgba_image(1, 1, vec![0; 4]));
                    if app.fresh_video.get() {
                        self.serial.set(self.serial.get().wrapping_add(1));
                    }
                    if let Err(e) = gpui_renderer_d3d11::paint_video(
                        w,
                        rect,
                        corners,
                        token.clone(),
                        self.serial.get(),
                        frame.texture(),
                    ) {
                        if !self.fallback.replace(true) {
                            import_error = Some(e);
                        }
                        software = if !app.fresh_video.get() && self.previous.borrow().is_some() {
                            self.previous.borrow().clone()
                        } else {
                            Some(rgba_image(
                                frame.size.width,
                                frame.size.height,
                                frame.read_rgba()?,
                            ))
                        };
                    }
                }
                Video::Software(image) => software = Some(image.clone()),
            }
            if let Some(image) = &software {
                w.paint_image(rect, rect, corners, image.clone(), 0, false)?;
            }
            if app.fresh_video.replace(false) {
                app.presented();
            }
        }
        Self::retain(&self.previous, software, w);
        let cursor = app.cursor.borrow().clone();
        let point_on_mac = rect.contains(&w.mouse_position())
            && !d.modal()
            && w.is_window_active()
            && w.is_window_hovered();
        self.cursor_visible(!point_on_mac || !(d.remote_cursor_ready || d.remote_cursor_hidden));
        if point_on_mac
            && d.remote_cursor_ready
            && let Some(image) = &cursor
        {
            let z = (d.remote_cursor_scale * d.draw_width / d.remote_cursor_frame_width.max(1.))
                .clamp(0.125, 4.);
            let bounds = Bounds::new(
                w.mouse_position()
                    - point(
                        px(z * d.remote_cursor_hotspot_x),
                        px(z * d.remote_cursor_hotspot_y),
                    ),
                size(
                    px(z * d.remote_cursor_width),
                    px(z * d.remote_cursor_height),
                ),
            );
            w.paint_image(
                bounds.intersect(&rect),
                bounds,
                Default::default(),
                image.clone(),
                0,
                false,
            )?;
        }
        Self::retain(&self.previous_cursor, cursor, w);
        drop(d);
        if let Some(error) = import_error {
            app.set_error_text(
                format!("Direct3D texture sharing failed. Using CPU transfer. {error}").into(),
            );
        }
        Ok(())
    }
}

impl Viewer {
    fn local(&self, position: Point<Pixels>) -> (f32, f32) {
        let d = self.app.fields.borrow();
        (
            f32::from(position.x) - d.canvas_origin_x,
            f32::from(position.y) - d.canvas_origin_y,
        )
    }
    fn pointer(&mut self, position: Point<Pixels>, button: MouseButton, kind: PointerEventKind) {
        let (x, y) = self.local(position);
        if kind == PointerEventKind::Down && !self.holding.contains(&button) {
            self.holding.push(button);
        }
        if kind == PointerEventKind::Up {
            if !self.holding.contains(&button) {
                return;
            }
            self.holding.retain(|&b| b != button);
        }
        self.app.pointer_event(x, y, PointerEvent { kind, button });
    }
    fn surface(&self, d: &Fields, cx: &mut Context<Self>) -> Stateful<Div> {
        let presenter = self.video.clone();
        let app = self.app.clone();
        let mut surface = div()
            .id("desktop")
            .role(Role::Group)
            .aria_label("Remote desktop")
            .on_hover(cx.listener(|this, over, w, _| {
                if !over {
                    this.video.cursor_visible(true);
                }
                w.refresh();
            }))
            .absolute()
            .inset_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, w, _| {
                        if let Err(e) = presenter.paint(&app, bounds, w) {
                            app.set_error_text(format!("Direct3D presentation failed. {e}").into());
                        }
                    },
                )
                .size_full(),
            );
        if d.modal() {
            return surface;
        }
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            surface = surface
                .on_mouse_down(
                    button,
                    cx.listener(move |this, e: &MouseDownEvent, w, cx| {
                        w.focus(&this.focus, cx);
                        this.pointer(e.position, button, PointerEventKind::Down);
                    }),
                )
                .on_mouse_up(
                    button,
                    cx.listener(move |this, e: &MouseUpEvent, _, _| {
                        this.pointer(e.position, button, PointerEventKind::Up)
                    }),
                )
                .on_mouse_up_out(
                    button,
                    cx.listener(move |this, e: &MouseUpEvent, _, _| {
                        this.pointer(e.position, button, PointerEventKind::Up)
                    }),
                );
        }
        surface
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, w, _| {
                this.pointer(e.position, MouseButton::Left, PointerEventKind::Move);
                w.refresh();
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, _| {
                let (x, y) = this.local(e.position);
                let delta = e.delta.pixel_delta(px(20.));
                this.app.wheel_event(
                    x,
                    y,
                    WheelEvent {
                        delta_x: delta.x.into(),
                        delta_y: delta.y.into(),
                    },
                );
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, w, _| {
                let (x, y) = this.local(w.mouse_position());
                if let [path] = paths.paths() {
                    this.app.file_drop(path.clone(), x, y);
                } else {
                    this.app.set_error_text("Drop one file at a time.".into());
                }
            }))
    }
    pub(super) fn desktop(&self, d: &Fields, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let mut column = col(10.).flex_1().min_w_0();
        if !d.audit_error.is_empty() {
            column = column.child(
                text(d.audit_error.clone(), 12.)
                    .p(px(12.))
                    .rounded(px(8.))
                    .bg(rgba(0xff3b3010)),
            );
        }
        if !d.error_text.is_empty() {
            column = column.child(
                row(8.)
                    .flex_none()
                    .min_h(px(54.))
                    .rounded(px(8.))
                    .bg(rgba(0xff3b3010))
                    .p(px(12.))
                    .child(text(d.error_text.clone(), 13.).text_color(p.error).flex_1())
                    .child(
                        self.button("dismiss", "Dismiss", true, |a| a.set_error_text("".into())),
                    ),
            );
        }
        let mut area = col(14.)
            .relative()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .bg(if d.connected { black() } else { p.empty })
            .when(!d.immersive, |e| {
                e.rounded(px(20.)).border_1().border_color(p.edge)
            });
        if d.connected {
            area = area.child(self.surface(d, cx));
            if d.immersive {
                area = area
                    .child(
                        row(10.)
                            .absolute()
                            .top(px(12.))
                            .left(px(12.))
                            .h(px(40.))
                            .w(px(310.))
                            .p(px(10.))
                            .rounded(px(10.))
                            .bg(rgba(0x1c1c1ee8))
                            .child(
                                text(format!("{} in", d.download_rate), 12.)
                                    .text_color(rgb(0x64aaff)),
                            )
                            .child(self.traffic(d, 78.))
                            .when(d.show_fps, |e| {
                                e.child(text(d.fps_text.clone(), 12.).text_color(white()))
                            }),
                    )
                    .child(
                        self.button("exit", "Exit full screen", true, |a| {
                            a.edit(|d| d.immersive = false)
                        })
                        .absolute()
                        .top(px(12.))
                        .right(px(12.))
                        .w(px(156.)),
                    );
            }
        } else {
            self.video.cursor_visible(true);
            self.video.fallback.set(false);
            Presenter::retain(&self.video.previous, None, w);
            Presenter::retain(&self.video.previous_cursor, None, w);
            area = area
                .p(px(30.))
                .text_center()
                .child(img(self.logo.clone()).size(px(92.)))
                .child(bold(
                    if d.connecting {
                        "A moment closer."
                    } else {
                        "Your Mac, beautifully in view."
                    },
                    27.,
                ))
                .child(
                    text(
                        if d.connecting {
                            "Verify with Windows Hello if prompted."
                        } else {
                            "Choose a saved Mac or add a new connection."
                        },
                        13.,
                    )
                    .text_color(p.muted),
                )
                .child(
                    self.primary("new", "New connection", !d.connecting, |a| {
                        a.new_machine();
                        a.set_sidebar_open(true);
                    })
                    .w(px(200.))
                    .h(px(36.)),
                )
                .child(
                    text("Sharp scaling. A familiar cursor. Your whole desktop.", 12.)
                        .text_color(p.muted),
                );
        }
        column.child(area).when(!d.immersive, |e| {
            e.child(
                p.note(if d.connected {
                    format!("{}  |  {}", d.desktop_description, d.active_encoding).into()
                } else {
                    d.bandwidth_description.clone()
                })
                .h(px(22.))
                .truncate(),
            )
        })
    }
}

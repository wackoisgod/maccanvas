use super::App;
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub shadow: Hsla,
    pub back: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub edge: Hsla,
    pub panel: Hsla,
    pub input: Hsla,
    pub selection: Hsla,
    pub error: Hsla,
    pub empty: Hsla,
    pub button: Hsla,
}
impl Palette {
    pub fn new(dark: bool, effects: bool) -> Self {
        let color = |light, dark_color| rgba(if dark { dark_color } else { light }).into();
        Self {
            shadow: if effects {
                color(0x00000012, 0x00000066)
            } else {
                transparent_black()
            },
            back: color(0xf2f2f7ff, 0x000000ff),
            ink: color(0x1d1d1fff, 0xf5f5f7ff),
            muted: color(0x636366ff, 0xaeaeb2ff),
            accent: color(0x007affff, 0x0a84ffff),
            edge: if effects {
                color(0xc7c7cc88, 0xffffff22)
            } else {
                color(0xc7c7ccff, 0x48484aff)
            },
            panel: if effects {
                color(0xffffffeb, 0x1c1c1ed9)
            } else {
                color(0xffffffff, 0x1c1c1eff)
            },
            input: color(0xf2f2f7ff, 0x2c2c2eff),
            selection: color(0x007aff14, 0x0a84ff30),
            empty: color(0xffffffd9, 0x111111c9),
            error: color(0xb42318ff, 0xff6961ff),
            button: color(0xffffffeb, 0x2c2c2ecc),
        }
    }
    pub fn panel(self, radius: f32) -> Div {
        div()
            .rounded(px(radius))
            .border_1()
            .border_color(self.edge)
            .bg(self.panel)
            .shadow(vec![BoxShadow {
                inset: false,
                color: self.shadow,
                offset: point(px(0.), px(6.)),
                blur_radius: px(14.),
                spread_radius: px(0.),
            }])
    }
    pub fn note(self, s: impl Into<SharedString>) -> Div {
        text(s, 11.).text_color(self.muted)
    }
}

pub(super) fn row(gap: f32) -> Div {
    div().flex().items_center().gap(px(gap))
}
pub(super) fn col(gap: f32) -> Div {
    div().flex().flex_col().gap(px(gap))
}
pub(super) fn text(s: impl Into<SharedString>, size: f32) -> Div {
    div()
        .text_size(px(size))
        .line_height(px((size * 1.35).round()))
        .child(s.into())
}
pub(super) fn bold(s: impl Into<SharedString>, size: f32) -> Div {
    text(s, size).font_weight(FontWeight::SEMIBOLD)
}
pub(super) fn spacer() -> Div {
    div().flex_1()
}
pub(super) fn icon(name: &'static str, tint: Hsla) -> Svg {
    svg().path(name).text_color(tint).size(px(18.)).flex_none()
}

impl Viewer {
    pub(super) fn field(&self, id: Field) -> Entity<input::Input> {
        self.inputs[id as usize].clone()
    }
    pub(super) fn button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        enabled: bool,
        action: impl Fn(&App) + 'static,
    ) -> Stateful<Div> {
        let p = self.palette;
        let app = self.app.clone();
        let id: SharedString = id.into();
        let name = match id.as_ref() {
            "editor" if label == "All Macs" => "Show saved Macs".into(),
            "save" => "Save machine".into(),
            "Copy Mac" => "Copy Mac text to Windows clipboard".into(),
            "Send Windows" => "Send Windows text to Mac clipboard".into(),
            _ if label.is_empty() => id.clone(),
            _ => label.into(),
        };
        row(7.)
            .id(id.clone())
            .role(Role::Button)
            .aria_label(name)
            .justify_center()
            .rounded(px(12.))
            .h(px(34.))
            .px(px(12.))
            .border_1()
            .border_color(p.edge)
            .bg(p.button)
            .text_size(px(13.))
            .whitespace_nowrap()
            .flex_none()
            .when(!label.is_empty(), |el| el.child(label))
            .when(!enabled, |el| el.opacity(0.38))
            .when(enabled, |el| {
                el.focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| s.border_color(p.accent))
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.82))
                    .active(move |s| s.bg(p.edge))
                    .on_click(move |_, w, _| {
                        action(&app);
                        w.refresh();
                    })
            })
    }
    pub(super) fn primary(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        action: impl Fn(&App) + 'static,
    ) -> Stateful<Div> {
        self.button(id, label, enabled, action)
            .bg(self.palette.accent)
            .text_color(white())
            .font_weight(FontWeight::SEMIBOLD)
    }
    pub(super) fn check(
        &self,
        label: &'static str,
        checked: bool,
        enabled: bool,
        action: impl Fn(&App) + 'static,
    ) -> Stateful<Div> {
        let p = self.palette;
        let app = self.app.clone();
        row(8.)
            .id(label)
            .role(Role::CheckBox)
            .aria_label(if label == "Mute playback" {
                "Mute Mac audio"
            } else {
                label
            })
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .min_h(px(24.))
            .flex_none()
            .child(
                row(0.)
                    .justify_center()
                    .size(px(18.))
                    .flex_none()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(p.edge)
                    .bg(if checked { p.accent } else { p.button })
                    .when(checked, |e| e.child(icon("check", white()).size(px(15.)))),
            )
            .child(text(label, 13.))
            .when(enabled, |e| {
                e.focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .on_click(move |_, w, _| {
                        action(&app);
                        w.refresh();
                    })
            })
            .when(!enabled, |e| e.opacity(0.45))
    }
    pub(super) fn menu(
        &self,
        id: &'static str,
        options: &'static [&'static str],
        selected: i32,
        enabled: bool,
        action: fn(&App, i32),
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let model = self.app.clone();
        let mut menu = col(2.).relative().flex_none().child(
            self.button(id, "", enabled, |_| {})
                .role(Role::ComboBox)
                .aria_value(options.get(selected as usize).copied().unwrap_or_default())
                .aria_expanded(self.menu == Some(id))
                .when(enabled, |e| {
                    e.on_a11y_action(AccessibleAction::SetValue, move |data, _, _| {
                        if let Some(accesskit::ActionData::Value(label)) = data
                            && let Some(i) = options.iter().position(|v| *v == label.as_ref())
                        {
                            action(&model, i as i32);
                        }
                    })
                })
                .px(px(6.))
                .h(px(if id == "Streaming mode" { 36. } else { 28. }))
                .rounded(px(6.))
                .child(options.get(selected as usize).copied().unwrap_or_default())
                .child(spacer())
                .child(
                    text("⌄", 15.)
                        .text_color(white())
                        .bg(p.accent)
                        .rounded(px(5.))
                        .w(px(20.))
                        .text_center(),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if enabled {
                        this.menu = if this.menu == Some(id) {
                            None
                        } else {
                            Some(id)
                        };
                        cx.notify();
                    }
                })),
        );
        if enabled && self.menu == Some(id) {
            let mut list = p
                .panel(8.)
                .flex()
                .flex_col()
                .p(px(4.))
                .gap(px(1.))
                .bg(p.input)
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    cx.notify();
                }));
            for (i, &label) in options.iter().enumerate() {
                list = list.child(
                    self.button(format!("{id}-{i}"), label, true, move |a| {
                        action(a, i as i32)
                    })
                    .h(px(26.))
                    .justify_start()
                    .bg(if i == selected as usize {
                        p.selection
                    } else {
                        transparent_black()
                    })
                    .border_color(transparent_black())
                    .rounded(px(4.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    })),
                );
            }
            menu = menu.child(
                div()
                    .absolute()
                    .top(px(if id == "Streaming mode" { 37. } else { 29. }))
                    .w_full()
                    .child(deferred(list.w_full())),
            );
        }
        menu
    }
    pub(super) fn toolbar(&self, d: &Fields, w: &Window, _: &mut Context<Self>) -> Div {
        let p = self.palette;
        let compact = w.viewport_size().width < px(1140.);
        let tool = |id: &'static str,
                    name: &'static str,
                    label: &'static str,
                    quiet: bool,
                    enabled: bool,
                    action: fn(&App)| {
            self.button(id, "", enabled, action)
                .h(px(40.))
                .px(px(if compact { 9. } else { 12. }))
                .when(quiet, |e| {
                    e.bg(transparent_black()).border_color(transparent_black())
                })
                .child(icon(name, p.ink))
                .when(!compact && !label.is_empty(), |e| e.child(label))
        };
        let copy = d.can_transfer_text();
        let mut bar = p
            .panel(20.)
            .flex()
            .items_center()
            .flex_none()
            .h(px(68.))
            .px(px(13.))
            .gap(px(if compact { 5. } else { 10. }))
            .child(tool(
                "Toggle connections sidebar",
                "sidebar",
                "",
                !d.sidebar_open,
                true,
                |a| {
                    a.edit(|d| d.sidebar_open = !d.sidebar_open);
                    a.save_preferences();
                },
            ))
            .child(img(self.logo.clone()).size(px(40.)))
            .child(
                col(0.)
                    .child(bold("MacCanvas", 19.).font_weight(FontWeight::BOLD))
                    .when(!compact, |e| {
                        e.child(p.note("A little closer to your Mac."))
                    }),
            )
            .child(spacer())
            .child(tool(
                "Stream quality",
                "tune",
                "Quality",
                false,
                true,
                |a| a.set_quality_open(true),
            ))
            .child(tool(
                "Audio playback",
                "audio",
                "",
                d.audio_muted,
                true,
                |a| a.set_audio_open(true),
            ));
        bar = if d.hevc_active {
            bar.child(tool(
                "Shared clipboard",
                "clipboard",
                if d.clipboard_shared {
                    "Clipboard: On"
                } else {
                    "Clipboard: Off"
                },
                false,
                d.connected,
                App::open_clipboard,
            ))
        } else {
            bar.child(tool(
                "Copy Mac",
                "clipboard",
                "Copy Mac",
                false,
                copy,
                App::files_copy_text,
            ))
            .child(tool(
                "Send Windows",
                "clipboard",
                "Send Windows",
                false,
                copy,
                App::files_send_text,
            ))
        };
        bar.child(tool(
            "File transfer",
            "folder",
            "Files",
            !d.files_connected,
            d.connected,
            App::open_files,
        ))
        .child(tool("About MacCanvas", "info", "", true, true, |a| {
            a.edit(|d| d.about_open = true)
        }))
        .child(tool(
            "Refresh",
            "refresh",
            "",
            true,
            d.connected,
            App::refresh_desktop,
        ))
        .child(tool(
            "Full screen",
            "fullscreen",
            "",
            true,
            d.connected,
            |a| a.edit(|d| d.immersive = true),
        ))
        .child(
            self.button(
                "Disconnect",
                if d.connecting { "Cancel" } else { "Disconnect" },
                d.connected || d.connecting,
                App::disconnect_requested,
            )
            .h(px(40.)),
        )
    }
    fn editor(&self, d: &Fields, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let edit = !d.connecting && !d.connected;
        let mut form = col(8.)
            .flex_none()
            .when(d.connected, |e| {
                e.child(p.note("Disconnect before changing this Mac's details."))
            })
            .child(text("Name", 12.))
            .child(self.field(Field::Name))
            .child(text("Host or IP address", 12.))
            .child(self.field(Field::Host))
            .child(
                row(8.)
                    .child(text("Port", 12.).w(px(88.)))
                    .child(spacer())
                    .child(div().w(px(88.)).child(self.field(Field::Port)))
                    .child(spacer()),
            )
            .child(text("Login method", 12.))
            .child(self.menu(
                "Login method",
                &["Mac account", "VNC password"],
                d.auth_mode,
                edit && !d.has_saved,
                |a, i| a.set_auth_mode(i),
                cx,
            ));
        if d.use_saved && d.has_saved {
            form = form.child(
                col(6.)
                    .bg(p.selection)
                    .p(px(12.))
                    .rounded(px(14.))
                    .child(bold("Saved login is locked", 12.).text_color(p.accent))
                    .child(text("Windows Hello is required every time. Saved passwords cannot be displayed.", 12.))
                    .child(
                        self.button("manual", "Enter different credentials", edit, |a| {
                            a.set_use_saved(false)
                        }),
                    ),
            );
        } else {
            if d.auth_mode == 0 {
                form = form
                    .child(text("Mac username", 12.))
                    .child(self.field(Field::User));
            }
            form = form
                .child(text("Password", 12.))
                .child(self.field(Field::Password))
                .child(self.check(
                    if d.has_saved {
                        "Replace saved login after connecting"
                    } else {
                        "Save login in Credential Manager"
                    },
                    d.remember_password,
                    edit,
                    |a| a.edit(|d| d.remember_password = !d.remember_password),
                ));
            if d.has_saved {
                form = form.child(self.button(
                    "saved",
                    "Use Hello-protected saved login",
                    edit,
                    |a| {
                        a.set_username("".into());
                        a.set_password("".into());
                        a.set_use_saved(true);
                    },
                ));
            }
        }
        form.child(self.primary(
            "connect",
            if d.connecting {
                "Connecting..."
            } else if d.use_saved {
                "Unlock & connect"
            } else {
                "Connect to Mac"
            },
            edit && !d.host.is_empty() && (d.use_saved || !d.password.is_empty()),
            App::connect_requested,
        ))
        .child(
            row(8.)
                .child(
                    self.button("save", "Save details", edit, App::save_machine)
                        .flex_1(),
                )
                .child(
                    self.button("remove", "Remove", edit && d.selected >= 0, |a| {
                        a.edit(|d| d.confirm_delete = !d.confirm_delete)
                    })
                    .flex_1(),
                ),
        )
        .when(d.confirm_delete, |e| {
            e.child(text("Remove this Mac and its saved login?", 13.))
                .child(
                    row(8.)
                        .child(
                            self.button("keep", "Keep Mac", true, |a| a.set_confirm_delete(false)),
                        )
                        .child(self.button("delete", "Remove Mac", edit, |a| {
                            a.delete_machine();
                            a.set_confirm_delete(false);
                        })),
                )
        })
    }
    fn machines(&self, d: &Fields) -> Div {
        let p = self.palette;
        let edit = !d.connected && !d.connecting;
        let mut list = col(10.).flex_none().child(self.field(Field::Search));
        if d.machines.is_empty() {
            list = list.child(
                text(
                    if d.machine_filter.is_empty() {
                        "Your Macs, one click away.\nAdd your first Mac to get started."
                    } else {
                        "No Macs match this search."
                    },
                    13.,
                )
                .text_color(p.muted),
            );
        }
        for (i, m) in d.machines.iter().enumerate() {
            let i = i as i32;
            let selected = d.selected == i;
            list = list.child(
                col(5.)
                    .justify_between()
                    .flex_none()
                    .h(px(116.))
                    .p(px(11.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(if selected { p.accent } else { p.edge })
                    .bg(if selected { p.selection } else { p.input })
                    .child(
                        row(0.)
                            .child(img(self.mark.clone()).size(px(24.)))
                            .child(bold(m.name.clone(), 14.).truncate()),
                    )
                    .child(p.note(m.detail.clone()).truncate())
                    .child(
                        row(4.)
                            .child(
                                p.note(if m.saved {
                                    "Hello protected"
                                } else {
                                    "Manual sign-in"
                                })
                                .text_color(p.accent)
                                .flex_1(),
                            )
                            .child(
                                self.button(format!("details-{i}"), "Details", edit, move |a| {
                                    a.select_machine(i)
                                })
                                .px(px(6.))
                                .bg(transparent_black())
                                .border_color(transparent_black()),
                            )
                            .child(
                                self.button(
                                    format!("quick-{i}"),
                                    if m.saved { "Connect" } else { "Open" },
                                    edit,
                                    move |a| a.quick_connect(i),
                                )
                                .h(px(40.))
                                .bg(p.accent)
                                .text_color(white())
                                .font_weight(FontWeight::SEMIBOLD),
                            ),
                    ),
            );
        }
        list.child(self.button("add", "Add a Mac", edit, App::new_machine))
    }
    pub(super) fn sidebar(&self, d: &Fields, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let rule = || div().flex_none().h(px(1.)).bg(p.edge);
        let title = if !d.editor_open {
            "YOUR MACS"
        } else if d.selected >= 0 {
            "MAC DETAILS"
        } else {
            "NEW CONNECTION"
        };
        let body = col(10.)
            .p(px(18.))
            .flex_none()
            .child(
                row(16.)
                    .child(bold(title, 12.).text_color(p.muted).flex_1())
                    .child(
                        self.button(
                            "editor",
                            if d.editor_open { "All Macs" } else { "New" },
                            !d.connecting && (d.editor_open || !d.connected),
                            |a| {
                                a.set_confirm_delete(false);
                                if a.fields.borrow().editor_open {
                                    a.set_editor_open(false);
                                } else {
                                    a.new_machine();
                                }
                            },
                        )
                        .w(px(132.)),
                    ),
            )
            .child(if d.editor_open {
                self.editor(d, cx)
            } else {
                self.machines(d)
            })
            .child(rule())
            .child(self.check(
                "Ctrl shortcuts act as Command",
                d.ctrl_as_command,
                true,
                |a| {
                    a.edit(|d| d.ctrl_as_command = !d.ctrl_as_command);
                    a.save_preferences();
                },
            ))
            .child(p.note("Saved logins always require Windows Hello. Theme follows Windows automatically.").min_h(px(40.)))
            .child(p.note("Use a VPN for remote access. Standard Mac VNC traffic is not encrypted.").min_h(px(38.)))
            .child(rule())
            .child(
                row(8.)
                    .child(p.note(format!("MacCanvas {}", d.app_version)).flex_1())
                    .child(
                        self.button(
                            "updates",
                            if d.update_checking {
                                "Checking..."
                            } else if d.update_available {
                                "Update"
                            } else {
                                "Check updates"
                            },
                            !d.update_checking
                                && !d.update_installing
                                && !d.update_restart_required,
                            App::check_updates,
                        )
                        .flex_1(),
                    ),
            )
            .child(p.note(d.update_status.clone()));
        let scroll = self.scroll.clone();
        let scroll_to = move |position: Point<Pixels>, w: &mut Window| {
            let bounds = scroll.bounds();
            let max = scroll.max_offset().y;
            let h = bounds.size.height;
            if max > px(0.) && h > px(0.) {
                let thumb = h * (h / (h + max));
                let fraction =
                    ((position.y - bounds.top() - thumb / 2.) / (h - thumb)).clamp(0., 1.);
                scroll.set_offset(point(px(0.), -max * fraction));
                w.refresh();
            }
        };
        let click = scroll_to.clone();
        let handle = self.scroll.clone();
        p.panel(20.)
            .relative()
            .w(px(320.))
            .flex_none()
            .overflow_hidden()
            .child(
                div()
                    .id("connections")
                    .track_scroll(&self.scroll)
                    .size_full()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(px(9.))
                    .on_mouse_down(MouseButton::Left, move |e, w, _| click(e.position, w))
                    .on_mouse_move(move |e, w, _| {
                        if e.pressed_button == Some(MouseButton::Left) {
                            scroll_to(e.position, w)
                        }
                    })
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, w, _| {
                                let max = handle.max_offset().y;
                                let h = bounds.size.height;
                                if max > px(0.) && h > px(0.) {
                                    let ratio = h / (h + max);
                                    let top = bounds.top() - handle.offset().y * ratio;
                                    w.paint_quad(
                                        fill(
                                            Bounds::new(
                                                point(bounds.left() + px(1.), top),
                                                size(px(6.), h * ratio),
                                            ),
                                            rgba(0x80808099),
                                        )
                                        .corner_radii(px(3.)),
                                    );
                                }
                            },
                        )
                        .size_full(),
                    ),
            )
    }
    pub(super) fn traffic(&self, d: &Fields, width: f32) -> Div {
        let mut plot = row(0.)
            .w(px(width))
            .h(px(28.))
            .items_end()
            .justify_between();
        for bar in &d.traffic {
            plot = plot.child(
                col(0.)
                    .justify_end()
                    .child(
                        div()
                            .w(px(1.))
                            .h(px(26. * bar.download))
                            .bg(self.palette.accent),
                    )
                    .child(
                        div()
                            .w(px(1.))
                            .h(px(26. * bar.upload))
                            .bg(self.palette.muted),
                    ),
            );
        }
        plot
    }
    pub(super) fn footer(&self, d: &Fields) -> Div {
        let p = self.palette;
        let status = if d.connected && (d.files_connected || d.files_connecting) {
            if d.files_busy {
                &d.files_progress_label
            } else {
                &d.files_status
            }
        } else {
            &d.status
        };
        p.panel(16.)
            .flex()
            .items_center()
            .flex_none()
            .h(px(48.))
            .px(px(20.))
            .gap(px(10.))
            .child(
                div()
                    .size(px(8.))
                    .rounded_full()
                    .bg(rgb(if d.connected {
                        0x30d158
                    } else if d.connecting {
                        0xff9f0a
                    } else {
                        0x8e8e93
                    }))
                    .opacity(if d.connecting && d.pulse { 0.4 } else { 1. }),
            )
            .child(
                text(status.clone(), 12.)
                    .id("status")
                    .role(Role::Label)
                    .aria_label(status.clone())
                    .truncate()
                    .flex_1(),
            )
            .child(self.traffic(d, 100.))
            .child(
                col(1.)
                    .w(px(112.))
                    .child(
                        p.note(format!("IN  {}", d.download_rate))
                            .text_color(p.accent),
                    )
                    .child(p.note(format!("OUT  {}", d.upload_rate))),
            )
            .when(d.show_fps, |e| {
                e.child(
                    text(d.fps_text.clone(), 12.)
                        .font_family("Consolas")
                        .min_w(px(68.)),
                )
            })
    }
}

use super::App;
use super::controls::*;
use super::*;

const MODES: &[&str] = &[
    "HEVC / H.265 - 60 FPS (default)",
    "HEVC / H.265 - 30 FPS",
    "Auto (lossless VNC)",
    "ZRLE (lossless)",
    "Tight (lossless)",
    "Tight + JPEG (lossy)",
    "Hextile (lossless)",
    "Zlib (lossless)",
    "Raw (uncompressed)",
    "RRE (legacy)",
    "CoRRE (legacy)",
];

fn close(a: &App) {
    if a.get_clipboard_open() {
        a.close_clipboard();
    } else if a.get_files_open() {
        a.files_close();
    } else {
        a.edit(|d| {
            d.about_open = false;
            d.audio_open = false;
            d.quality_open = false;
            d.help_open = false;
            d.update_notes_open = false;
        });
    }
}
fn progress(f: f32, color: Hsla) -> Div {
    div()
        .h(px(6.))
        .flex_none()
        .rounded_full()
        .bg(rgba(0x88888833))
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(color)
                .w(relative(f.clamp(0., 1.))),
        )
}

impl Viewer {
    pub(super) fn close_dialog(&mut self) {
        self.menu = None;
        close(&self.app);
    }
    pub(super) fn dialog(&self, d: &Fields, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let (title, width, height, body) = if d.update_installing {
            (
                "Updating MacCanvas",
                460.,
                210.,
                col(16.)
                    .child(progress(d.update_progress, p.accent))
                    .child(text(d.update_status.clone(), 13.))
                    .child(p.note("Keep this window open. MacCanvas will restart when ready.")),
            )
        } else if d.update_notes_open {
            (
                "MacCanvas release notes",
                600.,
                560.,
                col(14.)
                    .child(bold(
                        format!("What's new in MacCanvas {}", d.update_version),
                        18.,
                    ))
                    .child(self.button("github", "View on GitHub", true, |a| a.about_link(2)))
                    .child(text(d.update_notes_text.clone(), 13.))
                    .child(
                        row(10.)
                            .child(self.button("later", "Later", true, |a| {
                                close(a);
                                a.dismiss_update();
                            }))
                            .child(spacer())
                            .child(self.primary(
                                "install",
                                "Update & restart",
                                !d.connected && !d.connecting && !d.update_restart_required,
                                |a| {
                                    close(a);
                                    a.install_update();
                                },
                            )),
                    ),
            )
        } else if d.files_open {
            ("Files", 840., 720., self.ssh(d))
        } else if d.clipboard_open {
            let native = d.hevc_active;
            let mut c = col(12.).child(self.check(
                if native {
                    "Share clipboard with Mac"
                } else {
                    "Share plain text over VNC (not encrypted)"
                },
                d.clipboard_shared,
                true,
                |a| {
                    a.edit(|d| d.clipboard_shared = !d.clipboard_shared);
                    a.clipboard_changed();
                },
            ));
            if native {
                let desc = if !d.clipboard_shared {
                    "Off for all your Macs. Windows and the Mac keep separate clipboards."
                } else if d.ctrl_as_command {
                    "Copy and paste with Ctrl+C and Ctrl+V. Text, links, images, and rich text work both ways."
                } else {
                    "“Ctrl shortcuts act as Command” is off, so Ctrl+V can't paste from Windows. Use the button below. Mac copies still reach Windows automatically."
                };
                c = c.child(text(desc, 13.).text_color(p.muted));
            } else {
                c = c.child(p.note(d.clipboard_mode.clone()));
            }
            if !d.ctrl_as_command {
                c = c.child(self.button(
                    "paste",
                    if native {
                        "Paste Windows clipboard"
                    } else {
                        "Paste Windows text"
                    },
                    d.clipboard_shared,
                    App::paste_windows_text,
                ));
            }
            if !native {
                c = c
                    .child(bold("Encrypted text over SSH", 15.))
                    .child(self.ssh(d));
            }
            (
                "Clipboard",
                if native { 440. } else { 520. },
                if native {
                    if d.ctrl_as_command { 200. } else { 270. }
                } else {
                    590.
                },
                c,
            )
        } else if d.audio_open {
            ("Mac audio", 520., 470., self.audio(d))
        } else if d.about_open {
            ("MacCanvas", 590., 670., self.about(d))
        } else if d.help_open {
            let mut guide =
                col(16.).child(text(d.estimate_context.clone(), 12.).text_color(p.muted));
            for codec in &d.codec_guide {
                guide = guide.child(
                    col(6.)
                        .child(bold(codec.name.clone(), 13.).text_color(p.accent))
                        .child(text(codec.detail.clone(), 12.))
                        .child(p.note(codec.estimate.clone()))
                        .pb(px(10.))
                        .border_b_1()
                        .border_color(p.edge),
                );
            }
            (
                "Compression, explained",
                620.,
                700.,
                guide.child(text("Standard VNC offers CopyRect and a Raw fallback. HEVC uses Apple's High Performance transport with encrypted control, SRTP video and optional audio. Mac account login and UDP on the VNC port and the next port are required.", 12.).text_color(p.muted)),
            )
        } else {
            ("Picture & connection", 620., 700., self.quality(d, cx))
        };
        let mut header = row(12.);
        if d.about_open {
            header = header.child(img(self.logo.clone()).size(px(56.)));
        }
        header = header.child(
            col(1.)
                .flex_1()
                .child(bold(title, 22.))
                .when(d.about_open, |e| {
                    e.child(p.note(format!("Version {}", d.app_version)))
                })
                .when(d.files_open, |e| {
                    e.child(p.note(format!("{}  -  SSH / SFTP", d.files_host)))
                }),
        );
        if !d.update_installing {
            header = header.child(
                self.button(
                    "done",
                    if d.quality_open { "Close" } else { "Done" },
                    true,
                    close,
                )
                .w(px(150.)),
            );
        }
        let mut panel = p
            .panel(24.)
            .flex()
            .flex_col()
            .p(px(23.))
            .gap(px(14.))
            .w(px(width))
            .h(px(height))
            .max_h_full()
            .max_w_full()
            .occlude()
            .child(header);
        if !d.error_text.is_empty() && d.quality_open {
            panel = panel.child(text(d.error_text.clone(), 12.).text_color(p.error));
        }
        panel = panel.child(
            div()
                .id(title)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body.pr(px(8.))),
        );
        if d.quality_open {
            panel = panel.child(
                row(10.)
                    .child(self.button(
                        "defaults",
                        if d.help_open {
                            "Back to quality"
                        } else {
                            "Restore defaults"
                        },
                        true,
                        |a| {
                            if a.fields.borrow().help_open {
                                a.edit(|d| d.help_open = false);
                            } else {
                                a.reset_streaming();
                            }
                        },
                    ))
                    .child(spacer())
                    .when(!d.help_open, |e| {
                        e.child(self.primary(
                            "apply",
                            "Apply",
                            !d.connecting && !d.update_installing && d.audit_error.is_empty(),
                            App::apply_streaming,
                        ))
                    }),
            );
        }
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .occlude()
            .bg(rgba(if d.dark_theme { 0x00000099 } else { 0x00000033 }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .id("backdrop")
                    .on_click(cx.listener(|this, _, _, _| this.close_dialog())),
            )
            .child(panel)
    }
    fn numbered(&self, label: &'static str, field: Field) -> Div {
        row(8.)
            .child(text(label, 13.).flex_1())
            .child(div().w(px(100.)).child(self.field(field)))
    }
    fn slider(
        &self,
        label: &'static str,
        value: f32,
        max: f32,
        enabled: bool,
        change: fn(&App, f32),
    ) -> Stateful<Div> {
        let p = self.palette;
        let area = Rc::new(RefCell::new(Bounds::<Pixels>::default()));
        let measure = area.clone();
        let app = self.app.clone();
        let update = Rc::new(move |x: Pixels| {
            let bounds = area.borrow();
            let ratio = f32::from(x - bounds.left()) / f32::from(bounds.size.width).max(1.);
            change(&app, (ratio.clamp(0., 1.) * max).round());
        });
        let start = update.clone();
        let model = self.app.clone();
        row(12.)
            .id(label)
            .role(Role::Slider)
            .aria_label(if label == "Playback volume" {
                "Audio volume"
            } else {
                label
            })
            .aria_numeric_value(value.into())
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(max.into())
            .aria_numeric_value_step(1.)
            .when(enabled, |e| {
                e.focusable().tab_stop(true).on_a11y_action(
                    AccessibleAction::SetValue,
                    move |data, _, _| {
                        if let Some(accesskit::ActionData::NumericValue(n)) = data
                            && n.is_finite()
                        {
                            change(&model, (*n as f32).round().clamp(0., max));
                        }
                    },
                )
            })
            .flex_none()
            .child(text(
                format!("{label}: {value:.0}{}", if max == 100. { "%" } else { "" }),
                13.,
            ))
            .child(
                row(0.)
                    .relative()
                    .flex_1()
                    .h(px(24.))
                    .opacity(if enabled { 1. } else { 0.4 })
                    .child(progress(value / max, p.accent).w_full())
                    .child(
                        div()
                            .absolute()
                            .left(relative(value / max))
                            .ml(px(-8.))
                            .size(px(16.))
                            .rounded_full()
                            .bg(white())
                            .border_1()
                            .border_color(p.edge)
                            .shadow_sm(),
                    )
                    .child(
                        canvas(
                            move |b, _, _| {
                                measure.replace(b);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .when(enabled, |e| {
                        e.cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |e, _, _| start(e.position.x))
                            .on_mouse_move(move |e, _, _| {
                                if e.pressed_button == Some(MouseButton::Left) {
                                    update(e.position.x)
                                }
                            })
                    }),
            )
    }
    fn quality(&self, d: &Fields, cx: &mut Context<Self>) -> Div {
        let p = self.palette;
        let mut form = col(12.)
            .px(px(4.))
            .child(
                text(
                    "Default: HEVC / H.265 at up to 60 FPS, with adaptive bitrate.",
                    12.,
                )
                .text_color(p.muted),
            )
            .child(text("Streaming mode", 13.))
            .child(self.menu(
                "Streaming mode",
                MODES,
                d.encoding_index,
                true,
                |a, i| {
                    a.set_encoding_index(i);
                    a.quality_changed();
                },
                cx,
            ))
            .child(text(d.encoding_description.clone(), 12.).text_color(p.muted))
            .child(self.button(
                "guide",
                "Compare methods & bandwidth estimates",
                true,
                |a| a.edit(|d| d.help_open = true),
            ));
        if d.encoding_index < 2 {
            form = form
                .child(self.check(
                    "Prefer HEVC 4:2:0 for hardware decoding",
                    d.hevc_420,
                    true,
                    |a| a.edit(|d| d.hevc_420 = !d.hevc_420),
                ))
                .when(d.hevc_420, |e| e.child(p.note("Applying this change reconnects. Compatible GPUs can use the Windows HEVC decoder. Colored text may look softer.")))
                .child(self.check(
                    "Use a 2560 × 1440 virtual display",
                    d.virtual_1440p,
                    true,
                    |a| a.edit(|d| d.virtual_1440p = !d.virtual_1440p),
                ))
                .child(self.check(
                    "Use a manual HEVC bitrate ceiling",
                    d.manual_hevc_bitrate,
                    true,
                    |a| a.edit(|d| d.manual_hevc_bitrate = !d.manual_hevc_bitrate),
                ))
                .when(d.manual_hevc_bitrate, |e| {
                    e.child(self.numbered("HEVC bitrate (Mbps)", Field::Bitrate))
                })
                .child(text("Adaptive bitrate is the default. A manual ceiling requests your chosen Mbps from the Mac. Static screens and encoder limits can lower the actual rate, and bursts may exceed it. Compression, JPEG quality and the VNC bandwidth target do not apply. Apply reconnects when changing transports, HEVC presets, display or the bitrate ceiling. Saved logins require Windows Hello again.", 12.).text_color(p.muted));
        } else {
            form = form
                .child(self.slider(
                    "Compression effort",
                    d.compression_level,
                    9.,
                    d.encoding_index <= 5 || d.encoding_index == 7,
                    App::set_compression_level,
                ))
                .child(p.note("0 = less CPU, potentially more traffic. 9 = more CPU, potentially fewer bytes. This is a server hint."))
                .when(d.encoding_index == 5, |e| {
                    e.child(self.slider(
                        "JPEG quality",
                        d.jpeg_quality,
                        9.,
                        true,
                        App::set_jpeg_quality,
                    ))
                })
                .child(self.check(
                    "Use a manual bandwidth target",
                    d.manual_bandwidth,
                    true,
                    |a| a.edit(|d| d.manual_bandwidth = !d.manual_bandwidth),
                ))
                .when(d.manual_bandwidth, |e| {
                    e.child(self.numbered("Target (Mbps)", Field::Mbps))
                })
                .child(text("Automatic means no bandwidth target. A manual target spaces screen requests based on received bytes. Bursts can exceed it. Apply reconnects automatically when switching to or from HEVC. Other VNC changes apply live.", 12.).text_color(p.muted));
        }
        form.child(self.numbered("Frame rate limit", Field::Fps))
            .child(self.check("Show live FPS counter", d.show_fps, true, |a| {
                a.edit(|d| d.show_fps = !d.show_fps);
                a.save_preferences();
            }))
            .child(p.note("FPS counts unique desktop images submitted for display. An idle desktop correctly reads 0 FPS. Traffic measures VNC, HEVC/audio SRTP and SSH payloads in bits/s, excluding TCP/UDP/VPN overhead."))
    }
    fn about(&self, d: &Fields) -> Div {
        let p = self.palette;
        let link =
            |label: &'static str, i| self.button(label, label, true, move |a| a.about_link(i));
        col(12.)
            .child(bold("Your Mac. Your Windows screen.", 18.))
            .child(text(format!("Built by {}", d.author_name), 13.))
            .child(
                row(10.)
                    .child(link("GitHub profile", 0))
                    .child(link("curl.red", 3)),
            )
            .child(bold("BUILD DETAILS", 12.).text_color(p.muted))
            .child(text(
                format!(
                    "Built: {}\nSource: {}\nTarget: {}\n{}",
                    d.build_date, d.build_revision, d.build_target, d.build_compiler
                ),
                13.,
            ))
            .child(
                row(10.)
                    .child(link("Source code", 1))
                    .child(link("Releases", 2))
                    .child(link("AGPL-3.0 license", 4)),
            )
            .child(p.note("Independent Rust + GPUI viewer. Thanks to the TigerVNC, RealVNC, TightVNC, and original VNC authors for their work on remote desktop protocols."))
            .child(bold("LOCAL SECURITY AUDIT", 12.).text_color(p.muted))
            .child(p.note(d.log_path.clone()))
            .child(self.button("logs", "Open log folder", true, App::open_logs))
    }
    fn audio(&self, d: &Fields) -> Div {
        let p = self.palette;
        let available = !d.connected || d.hevc_active;
        col(12.)
            .child(text(d.audio_status.clone(), 13.))
            .when(!available, |e| e.child(p.note("Standard VNC does not carry audio. Choose HEVC / H.265 in Quality to hear your Mac.")))
            .when(d.audio_codec_missing, |e| {
                e.child(p.note("Audio uses an optional, separately licensed AAC converter. Enabling audio downloads and verifies it from the official release. No system codec extension is installed.")).child(self.primary(
                    "enable",
                    if d.audio_installing {
                        "Downloading audio..."
                    } else {
                        "Enable audio"
                    },
                    !d.audio_installing,
                    App::audio_install,
                ))
            })
            .child(self.check("Mute playback", d.audio_muted, available, |a| {
                a.edit(|d| d.audio_muted = !d.audio_muted);
                a.audio_changed();
            }))
            .child(self.slider(
                "Playback volume",
                d.audio_volume,
                100.,
                available,
                |a, v| {
                    a.set_audio_volume(v);
                    a.audio_changed();
                },
            ))
            .child(p.note("Playback follows your Windows output device. These controls do not change the Mac's volume. No microphone audio is captured or sent."))
            .when(d.connected && available && !d.audio_codec_missing, |e| {
                e.child(self.button(
                    "retry",
                    "Retry audio",
                    !d.audio_installing,
                    App::audio_retry,
                ))
            })
            .child(p.note("Enabling or retrying audio reconnects an active HEVC stream automatically. Saved logins require Windows Hello again."))
    }
    fn ssh(&self, d: &Fields) -> Div {
        let p = self.palette;
        let idle = !d.files_busy && !d.files_connecting;
        let mut body = col(12.).when(!d.files_error.is_empty(), |e| {
            e.child(text(d.files_error.clone(), 12.).text_color(p.error))
        });
        if d.files_key_pending {
            return body
                .child(bold("Verify this Mac's SSH host key", 17.))
                .child(text(
                    format!(
                        "{}:{}  -  {}",
                        d.files_host, d.files_port, d.files_key_algorithm
                    ),
                    13.,
                ))
                .child(bold(d.files_fingerprint.clone(), 13.).font_family("Consolas"))
                .child(text("Compare this fingerprint on the Mac before trusting it. A changed key is always blocked. No saved password is read or sent before the key is accepted. On the Mac, run", 13.))
                .child(text(d.files_key_command.clone(), 12.).font_family("Consolas"))
                .child(
                    row(8.)
                        .child(self.button("reject", "Reject", true, |a| a.files_approve(false)))
                        .child(self.primary("trust", "Trust key & continue", true, |a| {
                            a.files_approve(true)
                        })),
                );
        }
        if !d.files_connected {
            body = body
                .child(text("On your Mac: System Settings > General > Sharing > Remote Login. Allow your Mac account.", 13.))
                .child(self.numbered("SSH port", Field::SshPort))
                .when(d.files_has_saved, |e| {
                    e.child(self.check(
                        "Use saved Mac login (Windows Hello required)",
                        d.files_use_saved,
                        idle,
                        |a| {
                            a.edit(|d| {
                                d.files_use_saved = !d.files_use_saved;
                                d.files_username = "".into();
                                d.files_password = "".into();
                            })
                        },
                    ))
                });
            if d.files_use_saved {
                body = body.child(p.note("Your saved login stays locked in Windows Credential Manager. Approve Windows Hello after SSH host verification."));
            } else {
                body = body
                    .child(text("Mac account short username", 12.))
                    .child(self.field(Field::SshUser))
                    .child(text("Mac account password", 12.))
                    .child(self.field(Field::SshPassword))
                    .child(p.note(
                        "This password is used only for this SSH connection and is not saved.",
                    ));
            }
            body = body
                .child(self.primary(
                    "ssh-connect",
                    if d.files_connecting {
                        "Verifying SSH..."
                    } else {
                        "Connect securely"
                    },
                    idle,
                    App::files_connect,
                ))
                .when(d.files_connecting, |e| {
                    e.child(self.button("cancel", "Cancel", true, App::files_disconnect))
                });
        } else if d.clipboard_open {
            body = body.child(
                row(6.)
                    .child(self.button("ssh-copy", "Copy Mac text", idle, App::files_copy_text))
                    .child(self.button("ssh-send", "Send Windows text", idle, App::files_send_text))
                    .child(self.button(
                        "ssh-stop",
                        if idle { "Disconnect" } else { "Cancel" },
                        true,
                        if idle {
                            App::files_disconnect as fn(&App)
                        } else {
                            App::files_cancel
                        },
                    )),
            );
        } else {
            body = body.child(
                row(8.)
                    .child(self.button("up", "Up", idle && d.files_directory_ready, App::files_up))
                    .child(div().flex_1().child(self.field(Field::Path)))
                    .child(self.button("browse", "Go", idle, App::files_browse))
                    .child(self.button("ssh-stop", "Disconnect SSH", idle, App::files_disconnect)),
            );
            let app = self.app.clone();
            let palette = p;
            let entries = uniform_list("entries", d.file_entries.len(), cx_file_rows(app, palette))
                .h(px(338.))
                .w_full();
            if d.file_entries.is_empty() {
                body = body.child(
                    text(
                        if d.files_directory_ready {
                            "This folder is empty."
                        } else {
                            "Enter a Mac folder path to browse."
                        },
                        13.,
                    )
                    .text_color(p.muted),
                );
            } else {
                body = body.child(entries);
            }
            body = body
                .child(
                    row(8.)
                        .child(div().flex_1().child(self.field(Field::Upload)))
                        .child(self.primary(
                            "upload",
                            "Send a file...",
                            idle && d.files_directory_ready,
                            App::files_upload,
                        )),
                )
                .child(p.note("Single files only. Existing files are never replaced. Uploads are verified by reading them back before the final file is created."));
            if d.files_busy {
                body = body
                    .child(progress(d.files_progress, p.accent))
                    .child(text(d.files_progress_label.clone(), 13.))
                    .child(self.button("cancel", "Cancel operation", true, App::files_cancel));
            }
        }
        body.child(p.note(d.files_status.clone()))
    }
    pub(super) fn update_banner(&self, d: &Fields, _: &mut Context<Self>) -> Div {
        let title = if d.update_restart_required {
            "Restart required".to_owned()
        } else if d.update_available {
            format!("MacCanvas {} is ready", d.update_version)
        } else {
            "Update check".to_owned()
        };
        self.palette
            .panel(20.)
            .absolute()
            .right(px(24.))
            .top(px(92.))
            .w(px(390.))
            .flex()
            .flex_col()
            .p(px(16.))
            .gap(px(10.))
            .occlude()
            .child(bold(title, 16.))
            .child(text(d.update_status.clone(), 12.))
            .when(d.connected, |e| e.child(self.palette.note("Disconnect when you're ready to install and restart. Your saved Macs and logins will stay.")))
            .child(
                row(8.)
                    .child(self.button("later", "Later", true, App::dismiss_update))
                    .when(d.update_available && !d.update_notes_text.is_empty(), |e| {
                        e.child(self.button("notes", "What's new", true, |a| {
                            a.set_update_notes_open(true)
                        }))
                    })
                    .child(spacer())
                    .child(self.primary(
                        "update",
                        if d.update_restart_required {
                            "Restart needed"
                        } else if d.update_available {
                            "Update & restart"
                        } else {
                            "Retry"
                        },
                        !d.update_checking
                            && !d.connected
                            && !d.connecting
                            && !d.update_restart_required,
                        |a| {
                            if a.fields.borrow().update_available {
                                a.install_update();
                            } else {
                                a.check_updates();
                            }
                        },
                    )),
            )
    }
}

fn cx_file_rows(
    app: App,
    p: Palette,
) -> impl Fn(std::ops::Range<usize>, &mut Window, &mut gpui::App) -> Vec<Div> {
    move |range, _, _| {
        let d = app.fields.borrow();
        range
            .map(|index| {
                let file = &d.file_entries[index];
                let a = app.clone();
                let enabled = !d.files_busy && (file.directory || file.regular);
                let label = if file.directory {
                    "Open"
                } else if file.regular {
                    "Receive"
                } else {
                    "Not a file"
                };
                row(10.)
                    .h(px(48.))
                    .border_b_1()
                    .border_color(p.edge)
                    .child(
                        col(2.)
                            .flex_1()
                            .min_w_0()
                            .child(text(file.name.clone(), 13.).truncate())
                            .child(p.note(file.detail.clone())),
                    )
                    .child(
                        row(0.)
                            .id(("entry", index))
                            .justify_center()
                            .h(px(32.))
                            .w(px(100.))
                            .bg(p.button)
                            .border_1()
                            .border_color(p.edge)
                            .rounded(px(10.))
                            .when(enabled, |e| {
                                e.cursor_pointer()
                                    .on_click(move |_, _, _| a.files_entry(index as i32))
                            })
                            .when(!enabled, |e| e.opacity(0.4))
                            .child(label),
                    )
            })
            .collect()
    }
}

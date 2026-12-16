use super::App;
use super::*;
use std::ops::Range;

macro_rules! fields {
    ($($name:ident => $key:ident, $placeholder:literal;)*) => {
        #[derive(Clone,Copy,PartialEq)]
        pub(super) enum Field {$($name,)*}
        impl Field {
            pub const ALL:&[Self]=&[$(Self::$name,)*];
            fn value(self,d:&Fields)->SharedString{match self {$(Self::$name=>d.$key.clone(),)*}}
            fn set(self,d:&mut Fields,text:SharedString){match self {$(Self::$name=>d.$key=text,)*}}
            fn placeholder(self)->&'static str{match self {$(Self::$name=>$placeholder,)*}}
        }
    }
}
fields! {
    Search=>machine_filter,"Search by name or address";
    Name=>machine_name,"Mac mini";
    Host=>host,"192.168.1.50";
    Port=>port,"5900";
    User=>username,"Your macOS account";
    Password=>password,"Enter your password";
    SshUser=>files_username,"Your macOS account";
    SshPassword=>files_password,"Enter your password";
    SshPort=>files_port,"22";
    Path=>files_path,"Remote folder";
    Upload=>files_upload_name,"Filename on Mac";
    Fps=>max_fps,"60";
    Mbps=>target_mbps,"10";
    Bitrate=>hevc_mbps,"60";
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Self::Name => "Machine name",
            Self::Search => "Search saved Macs",
            Self::Host => "Mac address",
            Self::Port => "VNC port",
            Self::User => "Mac username",
            Self::Password => "Mac password",
            Self::SshUser => "SSH Mac username",
            Self::SshPassword => "SSH Mac password",
            Self::SshPort => "SSH port",
            Self::Path => "Mac folder",
            Self::Upload => "Upload file name",
            Self::Fps => "Maximum FPS",
            Self::Mbps => "Bandwidth target Mbps",
            Self::Bitrate => "HEVC bitrate Mbps",
        }
    }
    fn secret(self) -> bool {
        matches!(self, Self::Password | Self::SshPassword)
    }
    fn enabled(self, d: &Fields) -> bool {
        let editable =
            !d.connected && !d.connecting && !d.modal() && d.sidebar_open && d.editor_open;
        let ssh = (d.files_open || d.clipboard_open)
            && !d.files_busy
            && !d.files_key_pending
            && !d.files_connecting;
        match self {
            Self::Host | Self::Port => editable && !d.has_saved,
            Self::Name => editable,
            Self::User | Self::Password => editable && !d.use_saved,
            Self::Search => !d.modal() && !d.editor_open && d.sidebar_open,
            Self::SshPort => ssh && !d.files_connected,
            Self::SshUser | Self::SshPassword => ssh && !d.files_connected && !d.files_use_saved,
            Self::Path | Self::Upload => ssh && d.files_connected && d.files_open,
            _ => d.quality_open && !d.help_open,
        }
    }
}

// Store selection in UTF-16 units to match Windows text services. Convert to
// UTF-8 only when slicing, including when a surrogate pair straddles a boundary.
fn byte(s: &str, offset: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        n += c.len_utf16();
        if n > offset {
            return i;
        }
    }
    s.len()
}
fn slice(s: &str, r: Range<usize>) -> Range<usize> {
    byte(s, r.start)..byte(s, r.end)
}

pub(super) struct Input {
    app: App,
    field: Field,
    focus: FocusHandle,
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
    layout: Option<(ShapedLine, Point<Pixels>)>,
}
impl Input {
    pub fn new(field: Field, app: App, cx: &mut Context<Self>) -> Self {
        Self {
            app,
            field,
            focus: cx.focus_handle().tab_stop(true),
            anchor: 0,
            caret: 0,
            marked: None,
            layout: None,
        }
    }
    fn text(&self) -> SharedString {
        self.field.value(&self.app.fields.borrow())
    }
    fn range(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    fn index(&self, x: Pixels) -> usize {
        let Some((line, origin)) = &self.layout else {
            return 0;
        };
        line.text[..line.closest_index_for_x(x - origin.x)]
            .encode_utf16()
            .count()
            .min(self.text().encode_utf16().count())
    }
    fn replace(
        &mut self,
        range: Option<Range<usize>>,
        insert: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.field.enabled(&self.app.fields.borrow()) {
            return;
        }
        let mut s = self.text().to_string();
        let r = range.or(self.marked.take()).unwrap_or_else(|| self.range());
        let target = slice(&s, r);
        let clean = insert.replace(['\r', '\n', '\0'], "");
        self.caret = s[..target.start].encode_utf16().count() + clean.encode_utf16().count();
        self.anchor = self.caret;
        s.replace_range(target, &clean);
        self.app.edit(|d| self.field.set(d, s.into()));
        if self.field == Field::Search {
            self.app.filter_machines();
        }
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let s = self.text();
        let m = e.keystroke.modifiers;
        let n = s.encode_utf16().count();
        let i = byte(&s, self.caret);
        let prev = self
            .caret
            .saturating_sub(s[..i].chars().next_back().map_or(0, char::len_utf16));
        let next = (self.caret + s[i..].chars().next().map_or(0, char::len_utf16)).min(n);
        let key = e.keystroke.key.as_str();
        match (m.control, key) {
            (true, "a") => {
                self.anchor = 0;
                self.caret = n;
            }
            (true, "c" | "x") => {
                if !self.field.secret() && !self.range().is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        s[slice(&s, self.range())].to_string(),
                    ));
                    if key == "x" {
                        self.replace(None, "", w, cx);
                    }
                }
            }
            (true, "v") => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.replace(None, &text, w, cx);
                }
            }
            (_, "backspace" | "delete") => {
                if self.range().is_empty() {
                    self.anchor = if key == "backspace" { prev } else { next };
                }
                self.replace(None, "", w, cx);
            }
            (_, "left" | "right" | "home" | "end") => {
                self.caret = match key {
                    "home" => 0,
                    "end" => n,
                    "left" if !m.shift && self.anchor != self.caret => self.range().start,
                    "right" if !m.shift && self.anchor != self.caret => self.range().end,
                    "left" => prev,
                    _ => next,
                };
                if !m.shift {
                    self.anchor = self.caret;
                }
            }
            (_, "tab") => {
                if m.shift {
                    w.focus_prev(cx)
                } else {
                    w.focus_next(cx)
                }
            }
            (_, "enter") => match self.field {
                Field::Path => self.app.files_browse(),
                Field::Password | Field::User | Field::Host => self.app.connect_requested(),
                Field::SshPassword | Field::SshUser => self.app.files_connect(),
                _ => {}
            },
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }
}

impl EntityInputHandler for Input {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range(),
            reversed: self.anchor > self.caret,
        })
    }
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        if self.field.secret() {
            return None;
        }
        let s = self.text();
        let b = slice(&s, r);
        *actual = Some(s[..b.start].encode_utf16().count()..s[..b.end].encode_utf16().count());
        Some(s[b].into())
    }
    fn set_selected_text_range(&mut self, r: Range<usize>, _: &mut Window, cx: &mut Context<Self>) {
        self.anchor = r.start;
        self.caret = r.end;
        cx.notify();
    }
    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.text().encode_utf16().count())
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone()
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        s: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(r, s, w, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        s: &str,
        selected: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(r, s, w, cx);
        let start = self.caret.saturating_sub(s.encode_utf16().count());
        if !s.is_empty() {
            self.marked = Some(start..self.caret);
        }
        if let Some(r) = selected {
            self.anchor = (start + r.start).min(self.caret);
            self.caret = (start + r.end).min(self.caret);
        }
    }
    fn bounds_for_range(
        &mut self,
        r: Range<usize>,
        b: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, origin) = self.layout.as_ref()?;
        let x = |i| origin.x + line.x_for_index(byte(&line.text, i));
        Some(Bounds::from_corners(
            point(x(r.start), b.top()),
            point(x(r.end), b.bottom()),
        ))
    }
    fn selection_bounds_for_range(
        &mut self,
        r: Range<usize>,
        b: Bounds<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(r, b, w, cx).into_iter().collect()
    }
    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.index(p.x))
    }
}
impl Render for Input {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let value = self.text();
        let n = value.encode_utf16().count();
        self.anchor = self.anchor.min(n);
        self.caret = self.caret.min(n);
        let d = self.app.fields.borrow();
        let p = controls::Palette::new(d.dark_theme, d.glass_enabled);
        let enabled = self.field.enabled(&d);
        let focused = enabled && self.focus.is_focused(w);
        let display = if n == 0 {
            self.field.placeholder().into()
        } else if self.field.secret() {
            "•".repeat(n).into()
        } else {
            value
        };
        let entity = cx.entity();
        let focus = self.focus.clone();
        let cursor = self.caret;
        let r = self.range();
        let mut control = div()
            .id(self.field.label())
            .role(if self.field.secret() {
                Role::PasswordInput
            } else {
                Role::TextInput
            })
            .aria_label(self.field.label())
            .aria_placeholder(self.field.placeholder())
            .when(!self.field.secret(), |e| e.aria_value(self.text()))
            .w_full()
            .h(px(if self.field == Field::Search {
                34.
            } else {
                23.
            }))
            .flex_none()
            .overflow_hidden()
            .px(px(4.))
            .border_1()
            .border_color(if focused { p.accent } else { p.edge })
            .bg(p.input)
            .opacity(if enabled { 1. } else { 0.5 });
        if enabled {
            let editor = entity.clone();
            control = control
                .track_focus(&focus)
                .on_a11y_action(AccessibleAction::SetValue, move |data, w, cx| {
                    if let Some(accesskit::ActionData::Value(value)) = data {
                        editor.update(cx, |this, cx| {
                            this.replace(Some(0..usize::MAX), value.as_ref(), w, cx)
                        });
                    }
                })
                .cursor(CursorStyle::IBeam)
                .on_key_down(cx.listener(Self::key))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &MouseDownEvent, w, cx| {
                        w.focus(&this.focus, cx);
                        this.caret = this.index(e.position.x);
                        if !e.modifiers.shift {
                            this.anchor = this.caret;
                        }
                        if e.click_count > 1 {
                            this.anchor = 0;
                            this.caret = this.text().encode_utf16().count();
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, w, cx| {
                    if this.focus.is_focused(w) && e.pressed_button == Some(MouseButton::Left) {
                        this.caret = this.index(e.position.x);
                        cx.notify();
                    }
                }));
        }
        control.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, w, cx| {
                    if focused {
                        w.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                    }
                    let style = w.text_style();
                    let run = TextRun {
                        len: display.len(),
                        font: style.font(),
                        color: if n == 0 { p.muted } else { p.ink },
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let line = w.text_system().shape_line(display, px(14.), &[run], None);
                    let caret = line.x_for_index(byte(&line.text, cursor));
                    let offset = if focused {
                        (caret - bounds.size.width + px(2.)).max(px(0.))
                    } else {
                        px(0.)
                    };
                    let origin = point(
                        bounds.left() - offset,
                        bounds.top() + (bounds.size.height - px(18.)) / 2.,
                    );
                    if focused {
                        let left = line.x_for_index(byte(&line.text, r.start));
                        let right = line.x_for_index(byte(&line.text, r.end));
                        w.paint_quad(fill(
                            Bounds::new(
                                point(origin.x + left, origin.y),
                                size((right - left).max(px(1.)), px(18.)),
                            ),
                            if r.is_empty() {
                                p.accent
                            } else {
                                rgba(0x007aff44).into()
                            },
                        ));
                    }
                    let _ = line.paint(origin, px(18.), TextAlign::Left, None, w, cx);
                    entity.update(cx, |this, _| this.layout = Some((line, origin)));
                },
            )
            .size_full(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::slice;
    #[test]
    fn windows_selection_obeys_unicode_boundaries() {
        let text = "a🚀文";
        assert_eq!(&text[slice(text, 1..3)], "🚀");
        assert_eq!(&text[slice(text, 2..12)], "🚀文");
    }
}

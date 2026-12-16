use super::{PointerEvent, Video, WheelEvent};
use gpui::SharedString;
use maccanvas::drag_out::NativeDrag;
use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
};

#[derive(Clone, PartialEq)]
pub struct Machine {
    pub name: SharedString,
    pub detail: SharedString,
    pub saved: bool,
}
#[derive(Clone, PartialEq)]
pub struct FileRow {
    pub name: SharedString,
    pub detail: SharedString,
    pub directory: bool,
    pub regular: bool,
}
#[derive(Clone, PartialEq)]
pub struct CodecGuide {
    pub name: SharedString,
    pub detail: SharedString,
    pub estimate: SharedString,
}
#[derive(Clone, Default, PartialEq)]
pub struct TrafficBar {
    pub download: f32,
    pub upload: f32,
}

#[derive(Clone)]
pub struct App(Rc<Model>);
pub struct WeakApp(Weak<Model>);
impl WeakApp {
    pub fn upgrade(&self) -> Option<App> {
        self.0.upgrade().map(App)
    }
}
impl std::ops::Deref for App {
    type Target = Model;
    fn deref(&self) -> &Model {
        &self.0
    }
}

macro_rules! properties {
    ($($name:ident : $ty:ty = $value:expr $(, get $get:ident)? $(, set $set:ident)?;)*) => {
        pub struct Fields {$(pub $name:$ty,)*}
        impl Default for Fields {
            fn default()->Self {Self {$($name:$value,)*}}
        }
        impl App {
            $(
                $(pub fn $get(&self)->$ty {self.fields.borrow().$name.clone()})?
                $(pub fn $set(&self, value:$ty) {
                    let mut fields=self.fields.borrow_mut();
                    if fields.$name!=value {
                        fields.$name=value;
                        self.dirty.set(true);
                    }
                })?
            )*
        }
    };
}

properties! {
    machine_name: SharedString = Default::default(), get get_machine_name, set set_machine_name;
    host: SharedString = Default::default(), get get_host, set set_host;
    port: SharedString = "5900".into(), get get_port, set set_port;
    username: SharedString = Default::default(), get get_username, set set_username;
    password: SharedString = Default::default(), get get_password, set set_password;
    auth_mode: i32 = 0, get get_auth_mode, set set_auth_mode;
    remember_password: bool = false, get get_remember_password, set set_remember_password;
    use_saved: bool = false, get get_use_saved, set set_use_saved;
    has_saved: bool = false, get get_has_saved, set set_has_saved;
    ctrl_as_command: bool = true, get get_ctrl_as_command, set set_ctrl_as_command;
    dark_theme: bool = false, set set_dark_theme;
    motion_enabled: bool = true, set set_motion_enabled;
    glass_enabled: bool = true, set set_glass_enabled;
    sidebar_open: bool = true, get get_sidebar_open, set set_sidebar_open;
    editor_open: bool = true, set set_editor_open;
    show_fps: bool = true, get get_show_fps, set set_show_fps;
    machine_filter: SharedString = Default::default(), get get_machine_filter;
    machines: Vec<Machine> = Default::default(), set set_machines;
    selected: i32 = -1, set set_selected;
    connected: bool = false, get get_connected, set set_connected;
    connecting: bool = false, get get_connecting, set set_connecting;
    immersive: bool = false;
    pulse: bool = false, get get_pulse, set set_pulse;
    app_version: SharedString = Default::default(), set set_app_version;
    build_date: SharedString = Default::default(), set set_build_date;
    build_revision: SharedString = Default::default(), set set_build_revision;
    build_target: SharedString = Default::default(), set set_build_target;
    build_compiler: SharedString = Default::default(), set set_build_compiler;
    author_name: SharedString = Default::default(), set set_author_name;
    log_path: SharedString = Default::default(), set set_log_path;
    audit_error: SharedString = Default::default(), set set_audit_error;
    about_open: bool = false;
    clipboard_open: bool = false, get get_clipboard_open, set set_clipboard_open;
    clipboard_shared: bool = false, get get_clipboard_shared, set set_clipboard_shared;
    clipboard_mode: SharedString = "Standard VNC: Latin-1 compatibility mode.".into(), set set_clipboard_mode;
    files_open: bool = false, get get_files_open, set set_files_open;
    files_host: SharedString = Default::default(), set set_files_host;
    files_port: SharedString = "22".into(), get get_files_port, set set_files_port;
    files_username: SharedString = Default::default(), get get_files_username, set set_files_username;
    files_password: SharedString = Default::default(), get get_files_password, set set_files_password;
    files_has_saved: bool = Default::default(), set set_files_has_saved;
    files_use_saved: bool = Default::default(), get get_files_use_saved, set set_files_use_saved;
    files_connected: bool = Default::default(), get get_files_connected, set set_files_connected;
    hevc_active: bool = Default::default(), get get_hevc_active, set set_hevc_active;
    audio_open: bool = false, set set_audio_open;
    audio_muted: bool = false, get get_audio_muted, set set_audio_muted;
    audio_volume: f32 = 100.0, get get_audio_volume, set set_audio_volume;
    audio_codec_missing: bool = false, set set_audio_codec_missing;
    audio_installing: bool = false, set set_audio_installing;
    audio_status: SharedString = "Audio is available with HEVC.".into(), set set_audio_status;
    files_directory_ready: bool = Default::default(), set set_files_directory_ready;
    files_connecting: bool = Default::default(), get get_files_connecting, set set_files_connecting;
    files_busy: bool = Default::default(), get get_files_busy, set set_files_busy;
    files_key_pending: bool = Default::default(), get get_files_key_pending, set set_files_key_pending;
    files_fingerprint: SharedString = Default::default(), set set_files_fingerprint;
    files_key_algorithm: SharedString = Default::default(), set set_files_key_algorithm;
    files_key_command: SharedString = Default::default(), set set_files_key_command;
    files_path: SharedString = Default::default(), get get_files_path, set set_files_path;
    files_upload_name: SharedString = Default::default(), get get_files_upload_name;
    file_entries: Vec<FileRow> = Default::default(), set set_file_entries;
    files_status: SharedString = Default::default(), set set_files_status;
    files_error: SharedString = Default::default(), set set_files_error;
    files_progress_label: SharedString = Default::default(), set set_files_progress_label;
    files_progress: f32 = Default::default(), set set_files_progress;
    canvas_focused: bool = Default::default(), get get_canvas_focused, set set_canvas_focused;
    update_checking: bool = false, set set_update_checking;
    update_available: bool = false, set set_update_available;
    update_installing: bool = false, set set_update_installing;
    update_restart_required: bool = false, set set_update_restart_required;
    update_banner: bool = false, set set_update_banner;
    update_status: SharedString = "Checking for updates on launch...".into(), set set_update_status;
    update_version: SharedString = Default::default(), set set_update_version;
    update_notes_text: SharedString = Default::default(), set set_update_notes_text;
    update_notes_open: bool = false, set set_update_notes_open;
    update_progress: f32 = Default::default(), set set_update_progress;
    status: SharedString = "Ready to connect".into(), set set_status;
    error_text: SharedString = Default::default(), set set_error_text;
    desktop_description: SharedString = Default::default(), set set_desktop_description;
    draw_left: f32 = Default::default(), set set_draw_left;
    draw_top: f32 = Default::default(), set set_draw_top;
    draw_width: f32 = Default::default(), set set_draw_width;
    draw_height: f32 = Default::default(), set set_draw_height;
    download_rate: SharedString = "0.0 kbps".into(), set set_download_rate;
    upload_rate: SharedString = "0.0 kbps".into(), set set_upload_rate;
    fps_text: SharedString = "0 FPS".into(), set set_fps_text;
    traffic: Vec<TrafficBar> = Default::default(), set set_traffic;
    active_encoding: SharedString = "Waiting for pixels".into(), set set_active_encoding;
    encoding_index: i32 = 0, get get_encoding_index, set set_encoding_index;
    compression_level: f32 = 6.0, get get_compression_level, set set_compression_level;
    jpeg_quality: f32 = 8.0, get get_jpeg_quality, set set_jpeg_quality;
    manual_bandwidth: bool = false, get get_manual_bandwidth, set set_manual_bandwidth;
    target_mbps: SharedString = "10".into(), get get_target_mbps, set set_target_mbps;
    manual_hevc_bitrate: bool = false, get get_manual_hevc_bitrate, set set_manual_hevc_bitrate;
    virtual_1440p: bool = false, get get_virtual_1440p, set set_virtual_1440p;
    hevc_420: bool = false, get get_hevc_420, set set_hevc_420;
    hevc_mbps: SharedString = "60".into(), get get_hevc_mbps, set set_hevc_mbps;
    max_fps: SharedString = "60".into(), get get_max_fps, set set_max_fps;
    encoding_description: SharedString = Default::default(), set set_encoding_description;
    bandwidth_description: SharedString = "Default: HEVC / H.265, adaptive bitrate, up to 60 FPS.".into(), set set_bandwidth_description;
    codec_guide: Vec<CodecGuide> = Default::default(), set set_codec_guide;
    estimate_context: SharedString = Default::default(), set set_estimate_context;
    quality_open: bool = false, get get_quality_open, set set_quality_open;
    help_open: bool = false;
    confirm_delete: bool = false, set set_confirm_delete;
    canvas_width: f32 = Default::default(), get get_canvas_width;
    canvas_origin_x: f32 = Default::default();
    canvas_origin_y: f32 = Default::default();
    canvas_height: f32 = Default::default(), get get_canvas_height;
    remote_cursor_ready: bool = false, set set_remote_cursor_ready;
    remote_cursor_hidden: bool = false, set set_remote_cursor_hidden;
    remote_cursor_width: f32 = Default::default(), set set_remote_cursor_width;
    remote_cursor_height: f32 = Default::default(), set set_remote_cursor_height;
    remote_cursor_hotspot_x: f32 = Default::default(), set set_remote_cursor_hotspot_x;
    remote_cursor_hotspot_y: f32 = Default::default(), set set_remote_cursor_hotspot_y;
    remote_cursor_scale: f32 = 1.0, set set_remote_cursor_scale;
    remote_cursor_frame_width: f32 = 1.0, set set_remote_cursor_frame_width;
}

macro_rules! bindings {
    ($($action:ident, $bind:ident ($($arg:ident:$ty:ty),*) $(-> $out:ty)?;)*) => {
        pub struct Model {
            pub fields:RefCell<Fields>,
            pub dirty:Cell<bool>,pub fresh_video:Cell<bool>,
            pub hwnd:Cell<isize>,
            pub scale:Cell<f32>,
            pub quit:Cell<bool>,
            pub wake:async_channel::Sender<()>,
            pub notifications:async_channel::Receiver<()>,
            pub video:RefCell<Option<Video>>,
            pub cursor:RefCell<Option<Arc<gpui::RenderImage>>>,
            pub drag:RefCell<Option<NativeDrag>>,
            $($action:OnceCell<Box<dyn Fn($($ty),*) $(-> $out)?>>,)*
        }
        impl App {
            pub fn new()->Self {
                let (wake, notifications)=async_channel::bounded(1);
                Self(Rc::new(Model {
                    fields:RefCell::default(),dirty:Cell::new(true),fresh_video:Cell::new(false),hwnd:Cell::new(0),scale:Cell::new(1.0),
                    quit:Cell::new(false), wake, notifications,video:RefCell::default(),cursor:RefCell::default(),drag:RefCell::default(),
                    $($action:OnceCell::new(),)*
                }))
            }
            $(
                pub fn $bind(&self, handler:impl Fn($($ty),*) $(-> $out)? + 'static) {
                    assert!(self.$action.set(Box::new(handler)).is_ok());
                }
                pub fn $action(&self,$($arg:$ty),*) $(-> $out)? {
                    self.$action.get().expect(stringify!($action))($($arg),*)
                }
            )*
        }
    };
}

bindings! {
    about_link, on_about_link(index:i32);
    apply_streaming, on_apply_streaming();
    audio_changed, on_audio_changed();
    audio_install, on_audio_install();
    audio_retry, on_audio_retry();
    can_close, on_can_close() -> bool;
    canvas_resized, on_canvas_resized();
    check_updates, on_check_updates();
    clipboard_changed, on_clipboard_changed();
    close_clipboard, on_close_clipboard();
    connect_requested, on_connect_requested();
    delete_machine, on_delete_machine();
    disconnect_requested, on_disconnect_requested();
    dismiss_update, on_dismiss_update();
    file_drop, on_file_drop(path:PathBuf, x:f32, y:f32);
    files_approve, on_files_approve(accepted:bool);
    files_browse, on_files_browse();
    files_cancel, on_files_cancel();
    files_close, on_files_close();
    files_connect, on_files_connect();
    files_copy_text, on_files_copy_text();
    files_disconnect, on_files_disconnect();
    files_entry, on_files_entry(index:i32);
    files_send_text, on_files_send_text();
    files_up, on_files_up();
    files_upload, on_files_upload();
    filter_machines, on_filter_machines();
    install_update, on_install_update();
    keyboard_event, on_keyboard_event(event:gpui::Keystroke,down:bool) -> bool;
    new_machine, on_new_machine();
    open_clipboard, on_open_clipboard();
    open_files, on_open_files();
    open_logs, on_open_logs();
    paste_windows_text, on_paste_windows_text();
    pointer_event, on_pointer_event(x:f32,y:f32,event:PointerEvent);
    presented, on_presented();
    quality_changed, on_quality_changed();
    quick_connect, on_quick_connect(index:i32);
    refresh_desktop, on_refresh_desktop();
    release_input, on_release_input();
    reset_streaming, on_reset_streaming();
    save_machine, on_save_machine();
    save_preferences, on_save_preferences();
    select_machine, on_select_machine(index:i32);
    tick, on_tick();
    video_frame_ready, on_video_frame_ready();
    wheel_event, on_wheel_event(x:f32,y:f32,event:WheelEvent);
}
impl Fields {
    pub fn can_transfer_text(&self) -> bool {
        self.connected && !self.files_busy && !self.files_connecting && !self.files_key_pending
    }
    pub fn modal(&self) -> bool {
        self.quality_open
            || self.help_open
            || self.about_open
            || self.clipboard_open
            || self.files_open
            || self.audio_open
            || self.update_installing
            || self.update_notes_open
    }
}

impl App {
    pub fn as_weak(&self) -> WeakApp {
        WeakApp(Rc::downgrade(&self.0))
    }
    pub fn get_modal_open(&self) -> bool {
        self.fields.borrow().modal()
    }
    pub fn edit(&self, update: impl FnOnce(&mut Fields)) {
        update(&mut self.fields.borrow_mut());
        self.dirty.set(true);
    }
}

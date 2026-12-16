use super::App;
use super::{Duration, Instant, Rc, Video, run};
use maccanvas::{
    geometry::{Extent, Viewport},
    render::gpu,
};
use std::cell::Cell;

#[test]
#[ignore = "opens a GPUI window, requires a Windows HEVC decoder and a D3D11 NV12 GPU"]
fn direct3d_window_displays_hardware_frames() {
    let size = Extent::new(2560, 1440).unwrap();
    // Media Foundation uses MTA. GPUI initializes OLE on the UI thread.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        let (mut decoder, adapter) = gpu::Decoder::main_420(size).unwrap();
        println!("Hardware presentation test on {adapter}");
        let sample = include_bytes!("../../crates/native-hevc/tests/data/quadrants420_1440p.hevc");
        for i in 0..120 {
            let frames = decoder.push(sample, i * 166_667).unwrap();
            assert_eq!(frames.len(), 1);
            if tx.send(frames[0].clone()).is_err() {
                break;
            }
        }
    });
    let app = App::new();
    app.edit(|d| {
        d.sidebar_open = false;
        d.connected = true;
        d.hevc_active = true;
        d.desktop_description = "2560 x 1440".into();
        d.active_encoding = "HEVC / H.265 | D3D11 4:2:0".into();
        d.status = "Hardware presentation test".into();
    });
    let weak = app.as_weak();
    app.on_canvas_resized(move || {
        let a = weak.upgrade().unwrap();
        let v = Viewport::fit(
            size,
            a.get_canvas_width(),
            a.get_canvas_height(),
            a.scale.get(),
        )
        .unwrap();
        a.set_draw_left(v.left);
        a.set_draw_top(v.top);
        a.set_draw_width(v.width);
        a.set_draw_height(v.height);
    });
    app.on_can_close(|| true);
    app.on_release_input(|| {});
    app.on_pointer_event(|_, _, _| {});
    app.on_keyboard_event(|_, _| false);
    app.on_wheel_event(|_, _, _| {});
    app.on_video_frame_ready(|| {});
    let displayed = Rc::new(Cell::new(0));
    let count = displayed.clone();
    app.on_presented(move || count.set(count.get() + 1));
    let weak = app.as_weak();
    let start = Instant::now();

    app.on_tick(move || {
        let a = weak.upgrade().unwrap();

        if start.elapsed() > Duration::from_secs(6) || !a.fields.borrow().error_text.is_empty() {
            a.quit.set(true);
        } else if let Ok(frame) = rx.try_recv() {
            a.video.replace(Some(Video::Gpu(frame)));
            a.fresh_video.set(true);
            a.dirty.set(true);
        }
    });
    run(app.clone()).unwrap();

    let d = app.fields.borrow();
    assert!(d.error_text.is_empty(), "{}", d.error_text);
    assert!(
        displayed.get() > 1,
        "No consecutive shared frames were painted"
    );
    println!(
        "{}: {} unique frames submitted for display",
        d.status,
        displayed.get()
    );
    drop(d);
    drop(app);
    worker.join().unwrap();
}

#[test]
fn clipboard_actions_are_independent_and_busy_blocks_transfer() {
    let app = App::new();
    let counts = Rc::new(Cell::new((0, 0)));
    let copy = counts.clone();
    let send = counts.clone();
    app.on_files_copy_text(move || copy.set((copy.get().0 + 1, copy.get().1)));
    app.on_files_send_text(move || send.set((send.get().0, send.get().1 + 1)));
    assert!(!app.fields.borrow().can_transfer_text());
    app.set_connected(true);
    assert!(app.fields.borrow().can_transfer_text());
    app.files_copy_text();
    assert_eq!(counts.get(), (1, 0));
    app.files_send_text();
    assert_eq!(counts.get(), (1, 1));
    app.set_files_busy(true);
    assert!(!app.fields.borrow().can_transfer_text());
    app.set_files_busy(false);
    app.set_files_key_pending(true);
    assert!(!app.fields.borrow().can_transfer_text());
}

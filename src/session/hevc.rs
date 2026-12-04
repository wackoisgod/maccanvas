use std::{
    sync::{
        Arc,
        atomic::Ordering,
        mpsc::{Receiver, Sender, TryRecvError},
    },
    thread,
    time::Duration,
};

use serde_json::json;

use crate::{
    apple_hps,
    audit::Level,
    credentials::{self, AuditedConsent, AuditedVault, CredentialStore},
    error::{Error, Result},
    protocol,
    telemetry::{Counters, Metered},
};

use super::{Control, Event, Frames, Request, WriterCommand, connect_with_retry};

pub(super) fn run(
    request: Request,
    incoming: Receiver<WriterCommand>,
    events: &Sender<(u64, Event)>,
    frames: &Frames,
    control: &Arc<Control>,
    counters: Arc<Counters>,
) -> Result<()> {
    let Some(((mut client, first_frame), credentials)) = connect_with_retry(
        &request.audit,
        events,
        request.generation,
        control,
        || {
            credentials::resolve(
                request.profile.id,
                request.credentials,
                &AuditedConsent {
                    scope: &request.audit,
                    window: request.window,
                },
                &AuditedVault {
                    scope: &request.audit,
                },
            )
        },
        |credentials| {
            let stream = protocol::connect(&request.profile)?;
            request.audit.critical(
                "network.connection.established",
                Level::Info,
                json!({
                    "server.socket.address":stream.peer_addr()?.ip().to_string(),
                    "server.socket.port":stream.peer_addr()?.port(),
                    "client.socket.address":stream.local_addr()?.ip().to_string(),
                    "client.socket.port":stream.local_addr()?.port(),
                    "network.protocol.name":"apple_screen_sharing","media.codec.requested":"hevc",
                }),
            )?;
            *control
                .socket
                .lock()
                .map_err(|_| Error::Protocol("Connection control is unavailable".into()))? =
                Some(stream.try_clone()?);
            if control.cancelled.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            request.audit.critical(
                "security.authentication.started",
                Level::Info,
                json!({"network.protocol.name":"apple_screen_sharing","rfb.security.type":33}),
            )?;
            let stream = Metered {
                inner: stream,
                counters: counters.clone(),
            };
            let mut client = apple_hps::Client::open(
                stream,
                credentials,
                request.streaming,
                request.audit.clone(),
                request.audio,
                request.window != 0,
            )?;
            loop {
                if control.cancelled.load(Ordering::Acquire) {
                    return Err(Error::Cancelled);
                }
                if let Some(frame) = client.poll()? {
                    return Ok((client, frame));
                }
                thread::sleep(Duration::from_millis(2));
            }
        },
    )?
    else {
        return Ok(());
    };
    let mut first_frame = Some(first_frame);
    let mut profile = Some(request.profile);
    let mut credentials = Some(credentials);
    while !control.cancelled.load(Ordering::Acquire) {
        if let Some(warning) = client.take_virtual_warning() {
            events
                .send((request.generation, Event::Warning(warning)))
                .map_err(|_| Error::Protocol("Connection window closed".into()))?;
        }
        while let Some(status) = client.audio_status()? {
            events
                .send((request.generation, Event::Audio(status)))
                .map_err(|_| Error::Protocol("Connection window closed".into()))?;
        }
        for _ in 0..128 {
            match incoming.try_recv() {
                Ok(WriterCommand::Input(command)) => client.input(command)?,
                Ok(WriterCommand::DropFile { path, x, y }) => client.drop_file(&path, x, y)?,
                Ok(WriterCommand::ExportDrag { request, x, y }) => {
                    client.export_drag(request, x, y)?
                }
                Ok(WriterCommand::ClipboardEnabled(enabled)) => client.share_clipboard(enabled)?,
                Ok(WriterCommand::ClipboardLocal(content)) => {
                    match client.send_clipboard(&content) {
                        Ok(()) => {
                            let mut attributes = content.audit("windows_to_mac");
                            attributes["network.encrypted"] = json!(true);
                            request
                                .audit
                                .event("clipboard.sent", Level::Info, attributes)?;
                        }
                        Err(Error::Clipboard(message)) => events
                            .send((request.generation, Event::Warning(message)))
                            .map_err(|_| Error::Protocol("Connection window closed".into()))?,
                        Err(error) => return Err(error),
                    }
                }
                Ok(WriterCommand::ClipboardServer(_) | WriterCommand::Complete { .. }) => (),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        let frame = match first_frame.take() {
            Some(frame) => Some(frame),
            None => match client.poll() {
                Ok(frame) => frame,
                Err(_) if control.cancelled.load(Ordering::Acquire) => return Ok(()),
                Err(error) => return Err(error),
            },
        };
        if let Some(content) = client.take_clipboard() {
            let mut pending = control
                .clipboard_text
                .lock()
                .map_err(|_| Error::Clipboard("Clipboard queue is unavailable".into()))?;
            if control.clipboard_enabled.load(Ordering::Acquire) {
                let mut attributes = content.audit("mac_to_windows");
                attributes["network.encrypted"] = json!(true);
                request
                    .audit
                    .event("clipboard.received", Level::Info, attributes)?;
                *pending = Some(content);
            }
        }
        if let Some(status) = client.take_file_status() {
            events
                .send((request.generation, Event::FileTransfer(status)))
                .map_err(|_| Error::Protocol("Connection window closed".into()))?;
        }
        if let Some(active) = client.take_remote_drag() {
            events
                .send((request.generation, Event::RemoteFileDrag(active)))
                .map_err(|_| Error::Protocol("Connection window closed".into()))?;
        }
        if let Some((update, point_scale)) = client.cursor_status() {
            events
                .send((
                    request.generation,
                    Event::Cursor {
                        update,
                        point_scale,
                    },
                ))
                .map_err(|_| Error::Protocol("Connection window closed".into()))?;
        }
        if let Some(frame) = frame {
            if let Some(mut connected) = profile.take() {
                let mut credentials_saved = false;
                if request.remember
                    && let Some(credentials) = &credentials
                {
                    match (AuditedVault {
                        scope: &request.audit,
                    })
                    .save(connected.id, credentials)
                    {
                        Ok(()) => {
                            connected.has_saved_credentials = true;
                            credentials_saved = true;
                        }
                        Err(error) => events
                            .send((
                                request.generation,
                                Event::Warning(format!(
                                    "Connected, but the password was not saved: {error}"
                                )),
                            ))
                            .map_err(|_| Error::Protocol("Connection window closed".into()))?,
                    }
                }
                credentials.take();
                request.audit.critical(
                    "media.hevc.first_frame",
                    Level::Info,
                    json!({
                        "media.codec.name":"hevc","media.width":frame.size().width,
                        "media.height":frame.size().height,"network.encrypted":true,
                    }),
                )?;
                events
                    .send((
                        request.generation,
                        Event::Connected {
                            profile: connected,
                            server_name: client.info.name.clone(),
                            credentials_saved,
                        },
                    ))
                    .map_err(|_| Error::Protocol("Connection window closed".into()))?;
            }
            match frame {
                apple_hps::Frame::Software(frame) => {
                    control
                        .gpu_frame
                        .lock()
                        .map_err(|_| Error::Display("GPU frame queue is unavailable".into()))?
                        .take();
                    *frames
                        .lock()
                        .map_err(|_| Error::Display("Frame queue is unavailable".into()))? =
                        Some(Arc::new(frame));
                }
                apple_hps::Frame::Gpu(frame) => {
                    frames
                        .lock()
                        .map_err(|_| Error::Display("Frame queue is unavailable".into()))?
                        .take();
                    *control
                        .gpu_frame
                        .lock()
                        .map_err(|_| Error::Display("GPU frame queue is unavailable".into()))? =
                        Some(frame);
                }
            }
            let notifier = control
                .frame_notifier
                .lock()
                .map_err(|_| Error::Display("Frame notification is unavailable".into()))?
                .clone();
            if let Some(notifier) = notifier {
                notifier();
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

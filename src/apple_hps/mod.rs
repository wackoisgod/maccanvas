//! Native Apple High Performance transport, ported from iShareScreen (AGPL-3.0-or-later).
mod archive;
mod audio;
mod bplist;
mod control;
mod crypto;
pub mod cursor;
mod file_transfer;
mod offers;
mod pasteboard;
mod rtp;
mod software;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{SocketAddr, TcpStream, UdpSocket},
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use serde_json::json;
use socket2::SockRef;
use zeroize::Zeroizing;

use crate::{
    audio::{Settings as AudioSettings, Status as AudioStatus},
    audit::{Level, Scope},
    auth::Credentials,
    error::{Error, Result},
    framebuffer::Framebuffer,
    geometry::Extent,
    input::Command,
    protocol::ServerInfo,
    streaming::{Encoding, StreamSettings},
    telemetry::{Counters, Metered},
};

use control::{Channel, Notice};
use crypto::{Packet, Srtcp, Srtp, SrtpSender};
use offers::Offers;
use rtp::Assembler;
use software::SoftwareDecoder;

pub const COUNTER_ENCODING: i32 = -26_500;

#[derive(Clone, Copy)]
enum VirtualDisplay {
    Physical,
    Queued,
    Requested { since: Instant, layout_seen: bool },
    Active,
}

pub enum Frame {
    Software(crate::session::SoftwareFrame),
    Gpu(Arc<crate::render::gpu::nvdec::Frame>),
}

impl Frame {
    pub fn size(&self) -> Extent {
        match self {
            Self::Software(frame) => frame.source,
            Self::Gpu(frame) => frame.size,
        }
    }
}

fn failed(message: impl std::fmt::Display) -> Error {
    Error::Protocol(format!("HEVC screen sharing: {message}"))
}

fn bind_udp(address: SocketAddr) -> Result<UdpSocket> {
    let socket = UdpSocket::bind(address).map_err(|error| {
        failed(format!(
            "cannot bind UDP port {}: {error}. Close other HEVC viewers using this port.",
            address.port()
        ))
    })?;
    SockRef::from(&socket).set_recv_buffer_size(4 * 1024 * 1024)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

fn send_udp(
    socket: &UdpSocket,
    peer: SocketAddr,
    packet: &[u8],
    counters: &Counters,
) -> Result<()> {
    let count = socket.send_to(packet, peer)?;
    if count != packet.len() {
        return Err(failed("UDP feedback was only partially sent"));
    }
    counters.sent.fetch_add(count as u64, Ordering::Relaxed);
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum VideoAction {
    Wait,
    Recover,
    Reconnect,
}

#[derive(Default)]
struct VideoWatchdog {
    waiting_since: Option<Instant>,
    last_packet: Option<Instant>,
}

impl VideoWatchdog {
    fn packet(&mut self, now: Instant) {
        if self
            .last_packet
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(1))
            && self.waiting_since.is_some()
        {
            // A quiet desktop must get a fresh recovery window when video resumes.
            self.waiting_since = Some(now);
        }
        self.last_packet = Some(now);
    }

    fn expect_picture(&mut self, now: Instant) {
        self.waiting_since.get_or_insert(now);
    }

    fn decoded(&mut self) {
        self.waiting_since = None;
    }

    fn action(&self, now: Instant) -> VideoAction {
        if self
            .last_packet
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(1))
        {
            return VideoAction::Wait;
        }
        match self
            .waiting_since
            .map(|since| now.saturating_duration_since(since))
        {
            Some(wait) if wait > Duration::from_secs(30) => VideoAction::Reconnect,
            Some(wait) if wait > Duration::from_secs(10) => VideoAction::Recover,
            _ => VideoAction::Wait,
        }
    }
}

pub struct Client {
    pub info: ServerInfo,
    audio: Option<audio::Service>,
    audio_pending: VecDeque<AudioStatus>,
    audio_settings: AudioSettings,
    converter: Option<PathBuf>,
    channel: Channel,
    control_socket: UdpSocket,
    video_socket: UdpSocket,
    control_peer: SocketAddr,
    video_peer: SocketAddr,
    offers: Offers,
    configuration: Zeroizing<Vec<u8>>,
    receiver: Srtp,
    feedback: Srtcp,
    audio_feedback: Option<Srtcp>,
    heartbeat: SrtpSender,
    software: Option<SoftwareDecoder>,
    software_backend: software::Backend,
    hardware: Option<crate::render::gpu::Decoder>,
    hevc_420: bool,
    hardware_errors: u8,
    assembler: Assembler,
    counters: Arc<Counters>,
    scope: Scope,
    scaled: Extent,
    backing: Extent,
    encoded: Extent,
    virtual_display: VirtualDisplay,
    virtual_warning: Option<String>,
    early: VecDeque<Vec<u8>>,
    candidates: Vec<Packet>,
    candidate_bytes: usize,
    counts: HashMap<u32, usize>,
    selection_at: Instant,
    selected: Option<u32>,
    highest: u64,
    need_keyframe: bool,
    last_feedback: Instant,
    last_fir: Instant,
    last_nack: Instant,
    last_frame: Instant,
    pacer: crate::render::Pacer<Frame>,
    watchdog: VideoWatchdog,
    started: Instant,
    fps_ceiling: u16,
    hevc_bitrate_bps: u32,
    last_recovery: Instant,
    decoded: u64,
    software_decoded: u64,
    software_decode_micros: u64,
    software_overloads: u64,
    software_waiting_for_keyframe: bool,
    rejected: u64,
    warned: HashSet<i32>,
    alternate_bank: bool,
    video_started: Instant,
    last_stats: Instant,
    authenticated: u64,
    nal_types: HashMap<u8, u64>,
}

impl Client {
    pub fn share_clipboard(&mut self, enabled: bool) -> Result<()> {
        self.channel.share_clipboard(enabled)
    }

    pub fn send_clipboard(&mut self, content: &crate::clipboard::Content) -> Result<()> {
        self.channel.send_clipboard(content)
    }

    pub fn take_clipboard(&mut self) -> Option<crate::clipboard::Content> {
        self.channel.take_clipboard()
    }

    pub(crate) fn drop_file(&mut self, path: &std::path::Path, x: u16, y: u16) -> Result<()> {
        self.channel.drop_file(path, x, y, self.backing)?;
        self.record_file_audit()
    }

    pub(crate) fn take_file_status(&mut self) -> Option<String> {
        self.channel.files.status.take()
    }

    pub(crate) fn export_drag(
        &mut self,
        request: crate::drag_out::ExportRequest,
        x: u16,
        y: u16,
    ) -> Result<()> {
        self.channel.export_drag(request, x, y, self.backing)?;
        self.record_file_audit()
    }

    /// Persist transfer receipts before any more file data crosses the connection.
    fn record_file_audit(&mut self) -> Result<()> {
        for (name, level, attributes) in self.channel.files.audit.drain(..) {
            self.scope.critical(name, level, attributes)?;
        }
        Ok(())
    }

    pub(crate) fn take_remote_drag(&mut self) -> Option<Option<String>> {
        self.channel.files.drag_changed.take()
    }

    pub fn open(
        mut stream: Metered<TcpStream>,
        credentials: &Credentials,
        settings: StreamSettings,
        scope: Scope,
        audio_settings: AudioSettings,
        prefer_hardware: bool,
    ) -> Result<Self> {
        settings.validate()?;
        if !settings.encoding.is_hevc() {
            return Err(failed("choose an HEVC streaming preset"));
        }
        let software_backend = software::Backend::selected();
        let automatic = settings.hevc_hardware_420.is_none()
            && prefer_hardware
            && crate::render::gpu::automatic_hevc_420();
        let mut hardware = None;
        if settings.hevc_hardware_420.unwrap_or(automatic) {
            match crate::render::gpu::Decoder::hevc_420() {
                Ok((decoder, name)) => {
                    scope.event("media.hevc.hardware.selected", Level::Info,
                        json!({"media.decoder":"d3d11va","media.chroma":"4:2:0","media.decoder.automatic":automatic,"gpu.adapter.name":name}))?;
                    hardware = Some(decoder);
                }
                Err(error) if automatic => scope.event(
                    "media.hevc.hardware.unavailable", Level::Info,
                    json!({"media.decoder":"d3d11va","media.chroma":"4:2:0","error.message":error.to_string()}),
                )?,
                Err(error) => return Err(error),
            }
        }
        let hevc_420 = hardware.is_some();
        if !hevc_420 {
            software_backend.check()?;
        }
        let sixty_fps = settings.encoding == Encoding::Hevc60;
        let peer = stream.inner.peer_addr()?;
        let local = stream.inner.local_addr()?;
        let video_port = peer
            .port()
            .checked_add(1)
            .ok_or_else(|| failed("HEVC requires a control port below 65535"))?;
        let control_peer = peer;
        let video_peer = SocketAddr::new(peer.ip(), video_port);
        let control_socket = bind_udp(SocketAddr::new(local.ip(), peer.port()))?;
        let video_socket = bind_udp(SocketAddr::new(local.ip(), video_port))?;
        let counters = stream.counters.clone();
        let key = control::authenticate(&mut stream, credentials)?;
        scope.critical("security.authentication.completed",Level::Info,json!({
            "event.outcome":"success","rfb.security.type":33,"rfb.authentication.variant":"rsa1",
            "rfb.protocol.version":"003.889",
        }))?;
        let (mut channel, info) = Channel::bootstrap(stream, &key)?;
        if settings.virtual_1440p && !channel.virtual_display_supported {
            return Err(Error::Configuration(
                "This Mac does not advertise virtual displays. Turn off the 1440p option in Quality to share its physical screen.".into(),
            ));
        }
        drop(key);
        scope.critical(
            "media.hevc.control.ready",
            Level::Info,
            json!({"network.encrypted":true,"media.physical.width":info.size.width,"media.physical.height":info.size.height}),
        )?;
        audio_settings.validate()?;
        let mut audio_pending = VecDeque::new();
        let converter = match crate::audio::codec_available() {
            Ok(path) => {
                if path.is_none() {
                    audio_pending.push_back(AudioStatus::CodecMissing(
                        "Enable audio to install the optional codec component.".into(),
                    ));
                }
                path
            }
            Err(error) => {
                scope.critical(
                    "media.audio.component.rejected",
                    Level::Error,
                    crate::audit::error_attributes(&error),
                )?;
                audio_pending.push_back(AudioStatus::CodecMissing(error.to_string()));
                None
            }
        };
        let offers = if hevc_420 {
            Offers::hevc_420(converter.is_some(), settings.hevc_bitrate_bps)?
        } else {
            Offers::new(converter.is_some(), settings.hevc_bitrate_bps)?
        };
        let configuration = offers.configuration(sixty_fps)?;
        scope.critical("media.hevc.offer.requested",Level::Info,json!({"media.codec.name":"hevc","media.tiles_per_frame":1,"media.chroma.requested":if hevc_420 {"4:2:0"} else {"4:4:4"},"media.requested_fps":if sixty_fps{60}else{30},"media.bitrate.requested_bps":settings.hevc_bitrate_bps}))?;
        let mut early = VecDeque::new();
        let mut early_bytes = 0;
        let mut buffer = [0; 65_536];
        let mut last_punch = Instant::now() - Duration::from_secs(1);
        let mut last_startup_report = last_punch;
        let mut feedback = Srtcp::new(&offers.video_send);
        let mut audio_feedback = hevc_420.then(|| Srtcp::new(&offers.audio_send));
        let (canvas, layout) = control::wait_canvas(&mut channel, &configuration, || {
            if last_punch.elapsed() >= Duration::from_millis(100) {
                send_udp(&control_socket, control_peer, &[0], &counters)?;
                send_udp(&video_socket, video_peer, &[0], &counters)?;
                last_punch = Instant::now();
            }
            if let Some(audio_feedback) = &mut audio_feedback
                && last_startup_report.elapsed() >= Duration::from_secs(1)
            {
                let rr = audio_feedback.protect(&rtp::report(offers.audio_ssrc, None))?;
                send_udp(&control_socket, control_peer, &rr, &counters)?;
                let mut report = rtp::sender_report(offers.video_ssrc)?;
                report.extend_from_slice(&rtp::report(offers.video_ssrc, None));
                let rr = feedback.protect(&report)?;
                send_udp(&video_socket, video_peer, &rr, &counters)?;
                last_startup_report = Instant::now();
            }
            for _ in 0..256 {
                match video_socket.recv_from(&mut buffer) {
                    Ok((length, sender)) if sender == video_peer => {
                        counters
                            .received
                            .fetch_add(length as u64, Ordering::Relaxed);
                        if early_bytes + length > 4 * 1024 * 1024 {
                            return Err(failed("startup media burst exceeded its buffer limit"));
                        }
                        early.push_back(buffer[..length].to_vec());
                        early_bytes += length;
                    }
                    Ok(_) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(())
        })?;
        if canvas.width * canvas.height > 16_777_216 {
            return Err(failed("negotiated HEVC canvas exceeds the pixel limit"));
        }
        let (scaled, backing) = layout.unwrap_or((info.size, canvas));
        channel.send(&control::refresh(backing))?;
        scope.critical(
            "media.hevc.transport.ready",
            Level::Info,
            json!({
                "media.codec.requested":"hevc","media.transport":"srtp","network.encrypted":true,
                "media.security.profile":"AES_CM_256_HMAC_SHA1_80","media.tiles.requested":1,
                "media.width":canvas.width,"media.height":canvas.height,
                "media.requested_fps":if sixty_fps {60} else {30},
                "server.video.port":video_port,"server.control.port":peer.port(),
                "media.decoder":if hevc_420 {"d3d11va"} else {software_backend.name()},"media.curtain":false,
            }),
        )?;
        let receiver = Srtp::new(&offers.video_receive);
        let heartbeat = SrtpSender::new(&offers.audio_send, offers.audio_ssrc);
        if !hevc_420 && prefer_hardware && crate::render::gpu::hardware_enabled()? {
            match crate::render::gpu::candidates() {
                Ok(candidates) => {
                    for candidate in candidates {
                        match crate::render::gpu::Decoder::new(&candidate, canvas) {
                            Ok(selected) => {
                                scope.event("media.hevc.hardware.selected", Level::Info,
                                    json!({"media.decoder":candidate.backend.name(),"gpu.adapter.name":candidate.name}))?;
                                hardware = Some(selected);
                                break;
                            }
                            Err(error) => scope.event("media.hevc.hardware.unavailable", Level::Info,
                                json!({"media.decoder":candidate.backend.name(),"gpu.adapter.name":candidate.name,"error.message":error.to_string()}))?,
                        }
                    }
                }
                Err(error) => scope.event(
                    "media.hevc.hardware.unavailable",
                    Level::Info,
                    json!({"error.message":error.to_string()}),
                )?,
            }
        }
        let now = Instant::now();
        let mut client = Self {
            info,
            audio: None,
            audio_pending,
            audio_settings,
            converter,
            channel,
            control_socket,
            video_socket,
            control_peer,
            video_peer,
            offers,
            configuration,
            receiver,
            feedback,
            audio_feedback,
            heartbeat,
            software: None,
            software_backend,
            hardware,
            hevc_420,
            hardware_errors: 0,
            assembler: if hevc_420 {
                Assembler::without_donl()
            } else {
                Assembler::new()
            },
            counters,
            scope,
            scaled,
            backing,
            encoded: canvas,
            virtual_display: if settings.virtual_1440p {
                VirtualDisplay::Queued
            } else {
                VirtualDisplay::Physical
            },
            virtual_warning: None,
            early,
            candidates: Vec::new(),
            candidate_bytes: 0,
            counts: HashMap::new(),
            selection_at: now + Duration::from_millis(400),
            selected: None,
            highest: 0,
            need_keyframe: true,
            last_feedback: now - Duration::from_secs(1),
            last_fir: now - Duration::from_secs(1),
            last_nack: now,
            last_frame: now,
            pacer: crate::render::Pacer::new(settings.max_fps.min(settings.encoding.fps_ceiling())),
            watchdog: VideoWatchdog::default(),
            started: now,
            fps_ceiling: if sixty_fps { 60 } else { 30 },
            hevc_bitrate_bps: settings.hevc_bitrate_bps,
            last_recovery: now - Duration::from_secs(1),
            decoded: 0,
            software_decoded: 0,
            software_decode_micros: 0,
            software_overloads: 0,
            software_waiting_for_keyframe: false,
            rejected: 0,
            warned: HashSet::new(),
            alternate_bank: false,
            video_started: now,
            last_stats: now,
            authenticated: 0,
            nal_types: HashMap::new(),
        };
        client.start_audio()?;
        Ok(client)
    }

    fn start_audio(&mut self) -> Result<()> {
        self.audio.take();
        let Some(converter) = &self.converter else {
            return Ok(());
        };
        match audio::Service::start(
            &self.control_socket,
            self.control_peer,
            &self.offers.audio_receive,
            self.audio_settings,
            self.counters.clone(),
            self.scope.clone(),
            converter,
        ) {
            Ok(service) => {
                self.audio = Some(service);
                self.audio_pending.push_back(AudioStatus::Waiting);
            }
            Err(error) => {
                self.scope.critical(
                    "media.audio.failed",
                    Level::Error,
                    crate::audit::error_attributes(&error),
                )?;
                self.audio_pending
                    .push_back(AudioStatus::Unavailable(error.to_string()));
            }
        }
        Ok(())
    }

    pub fn audio_status(&mut self) -> Result<Option<AudioStatus>> {
        if let Some(status) = self.audio_pending.pop_front() {
            return Ok(Some(status));
        }
        match self.audio.as_mut().map(audio::Service::status).transpose() {
            Ok(status) => Ok(status.flatten()),
            Err(error) => {
                self.audio.take();
                self.scope.critical(
                    "media.audio.failed",
                    Level::Error,
                    crate::audit::error_attributes(&error),
                )?;
                Ok(Some(AudioStatus::Unavailable(error.to_string())))
            }
        }
    }

    pub fn cursor_status(&mut self) -> Option<(cursor::Update, f32)> {
        self.channel
            .take_cursor()
            .map(|cursor| (cursor, self.backing.width as f32 / self.scaled.width as f32))
    }

    pub fn input(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Audio(settings) => {
                settings.validate()?;
                self.audio_settings = settings;
                if let Some(service) = &self.audio
                    && let Err(error) = service.configure(settings)
                {
                    self.scope.critical(
                        "media.audio.failed",
                        Level::Error,
                        crate::audit::error_attributes(&error),
                    )?;
                    self.audio_pending
                        .push_back(AudioStatus::Unavailable(error.to_string()));
                }
                Ok(())
            }
            Command::Refresh { .. } => self.request_keyframe(),
            Command::Configure(settings) => {
                settings.validate()?;
                if !settings.encoding.is_hevc()
                    || settings.encoding.fps_ceiling() != self.fps_ceiling
                    || settings.hevc_bitrate_bps != self.hevc_bitrate_bps
                {
                    return Err(failed(
                        "reconnect before changing the HEVC preset, bitrate ceiling or transport",
                    ));
                }
                self.pacer.set_fps(settings.max_fps.min(self.fps_ceiling));
                Ok(())
            }
            _ if matches!(
                self.virtual_display,
                VirtualDisplay::Requested {
                    layout_seen: true,
                    ..
                }
            ) =>
            {
                Ok(())
            }
            other => self.channel.input(other, self.scaled, self.backing),
        }
    }

    pub fn request_keyframe(&mut self) -> Result<()> {
        let Some(ssrc) = self.selected else {
            return Ok(());
        };
        if self.last_fir.elapsed() < Duration::from_millis(300) {
            return Ok(());
        }
        let mut feedback = rtp::report(self.offers.video_ssrc, Some((ssrc, self.highest)));
        feedback.extend_from_slice(&rtp::fir(ssrc));
        let protected = self.feedback.protect(&feedback)?;
        send_udp(
            &self.control_socket,
            self.control_peer,
            &protected,
            &self.counters,
        )?;
        self.last_fir = Instant::now();
        Ok(())
    }

    fn recovery(&mut self, reason: &str) -> Result<()> {
        self.watchdog.expect_picture(Instant::now());
        self.need_keyframe = true;
        self.pacer.clear();
        self.software_waiting_for_keyframe = false;
        if let Some(software) = &self.software {
            software.reset()?;
        }
        if self.hevc_420
            && let Some(hardware) = self.hardware.as_mut()
        {
            hardware.reset()?;
        }
        if self.last_recovery.elapsed() < Duration::from_millis(300) {
            return Ok(());
        }
        self.last_recovery = Instant::now();
        self.scope.event(
            "media.hevc.recovery.requested",
            Level::Warn,
            json!({"media.recovery.reason":reason}),
        )?;
        if !self.hevc_420
            && let Some(hardware) = self.hardware.as_mut()
            && let Err(error) = hardware.reset()
        {
            self.scope.event(
                "media.hevc.hardware.fallback",
                Level::Warn,
                json!({"media.decoder":self.software_backend.name(),"error.message":error.to_string()}),
            )?;
            self.hardware = None;
        }
        self.need_keyframe = true;
        self.request_keyframe()
    }

    fn media(&mut self, data: &[u8], now: Instant) -> Result<()> {
        let Some(packet) = self.receiver.receive(data)? else {
            self.rejected = self.rejected.saturating_add(1);
            return Ok(());
        };
        self.authenticated += 1;
        if let Some(first) = packet.payload.first() {
            *self.nal_types.entry((first >> 1) & 63).or_default() += 1;
            let hevc_kind = (first >> 1) & 63;
            let avc_kind = first & 31;
            if *first == 0x92 || (hevc_kind > 49 && matches!(avc_kind, 5 | 7 | 8 | 28)) {
                if self.hevc_420 || self.decoded != 0 || self.alternate_bank {
                    return Err(failed(
                        "the Mac selected H.264 instead of the required HEVC stream",
                    ));
                }
                return self.alternate_proposal(now);
            }
        }
        self.watchdog.packet(now);
        if let Some(selected) = self.selected {
            if packet.ssrc == selected {
                self.highest = self.highest.max(packet.index);
                self.assembler.push(packet, now)?;
            } else if self.hevc_420
                && packet
                    .payload
                    .first()
                    .is_some_and(|byte| matches!((byte >> 1) & 63, 32..=34 | 48))
            {
                self.selected = Some(packet.ssrc);
                self.highest = packet.index;
                self.assembler.reset();
                self.assembler.push(packet, now)?;
                self.recovery("HEVC 4:2:0 encoder restarted")?;
            } else if self.last_frame.elapsed() > Duration::from_secs(2) {
                self.selected = None;
                self.selection_at = now + Duration::from_millis(400);
                self.candidates.clear();
                self.counts.clear();
                self.candidate_bytes = 0;
                self.assembler.reset();
                self.recovery("server media stream changed")?;
            }
        } else {
            *self.counts.entry(packet.ssrc).or_default() += packet.payload.len();
            if self.candidate_bytes + packet.payload.len() > 8 * 1024 * 1024
                || self.candidates.len() >= 16_384
            {
                return Err(failed("initial HEVC stream selection exceeded its limit"));
            }
            self.candidate_bytes += packet.payload.len();
            self.candidates.push(packet);
        }
        Ok(())
    }

    fn alternate_proposal(&mut self, now: Instant) -> Result<()> {
        self.scope.critical("media.hevc.offer.renegotiated",Level::Info,json!({
            "media.codec.requested":"hevc","media.codec.observed":"h264","media.proposal.bank":123,
        }))?;
        self.audio.take();
        self.offers = Offers::with_bank(true, self.converter.is_some(), self.hevc_bitrate_bps)?;
        self.configuration = self.offers.configuration(self.fps_ceiling == 60)?;
        self.receiver = Srtp::new(&self.offers.video_receive);
        self.feedback = Srtcp::new(&self.offers.video_send);
        self.heartbeat = SrtpSender::new(&self.offers.audio_send, self.offers.audio_ssrc);
        if let Some(software) = &self.software {
            software.reset()?;
        }
        self.assembler.reset();
        self.software_waiting_for_keyframe = false;
        self.selected = None;
        self.candidates.clear();
        self.counts.clear();
        self.candidate_bytes = 0;
        self.selection_at = now + Duration::from_millis(400);
        self.need_keyframe = true;
        self.watchdog = VideoWatchdog::default();
        self.alternate_bank = true;
        self.video_started = now;
        self.channel.send(&self.configuration)?;
        self.start_audio()
    }

    fn decode_video(&mut self, unit: rtp::Unit) -> Result<()> {
        if let Some(hardware) = self.hardware.as_mut() {
            match hardware.push(&unit.annex_b, unit.timestamp) {
                Ok(frames) => {
                    if !frames.is_empty() && self.hevc_420 {
                        self.hardware_errors = 0;
                        if self.decoded == 0 {
                            self.scope.event("media.hevc.hardware.confirmed", Level::Info,
                                json!({"media.decoder":"d3d11va","media.chroma":"4:2:0","media.surface":"nv12"}))?;
                        }
                    }
                    self.counters
                        .video_decoded
                        .fetch_add(frames.len() as u64, Ordering::Relaxed);
                    for frame in frames {
                        self.publish_frame(Frame::Gpu(frame))?;
                    }
                    return Ok(());
                }
                Err(error) if self.hevc_420 => {
                    self.hardware_errors += 1;
                    if self.hardware_errors >= 3 {
                        return Err(failed(format!(
                            "HEVC 4:2:0 hardware decoding failed: {error}. Choose Standard HEVC in Quality to reconnect."
                        )));
                    }
                    self.recovery(&error.to_string())?;
                    return Ok(());
                }
                Err(error) => {
                    self.scope.event(
                        "media.hevc.hardware.fallback",
                        Level::Warn,
                        json!({"media.decoder":self.software_backend.name(),"error.message":error.to_string()}),
                    )?;
                    self.hardware = None;
                    self.need_keyframe = !unit.random_access;
                    if self.need_keyframe {
                        self.request_keyframe()?;
                        return Ok(());
                    }
                }
            }
        }
        if self.software.is_none() {
            self.software = Some(SoftwareDecoder::new(
                self.software_backend,
                self.counters.clone(),
            )?);
        }
        let software = self
            .software
            .as_ref()
            .expect("initialized software decoder");
        if unit.random_access && self.software_waiting_for_keyframe {
            software.reset()?;
            self.software_waiting_for_keyframe = false;
        }
        if !software.queue(unit)? {
            self.software_overloads += 1;
            // The queued pictures still form a valid chain. Keep playing them
            // while asking the Mac for a new reference after the dropped unit.
            self.software_waiting_for_keyframe = true;
            self.need_keyframe = true;
            self.request_keyframe()?;
        }
        Ok(())
    }

    fn publish_frame(&mut self, frame: Frame) -> Result<()> {
        let size = frame.size();
        if size != self.encoded {
            if matches!(
                self.virtual_display,
                VirtualDisplay::Requested {
                    layout_seen: true,
                    ..
                }
            ) {
                // The old capture can still deliver a final picture around the re-offer.
                return Ok(());
            }
            return Err(failed(format!(
                "decoded picture {}x{} does not match the negotiated {}x{} canvas",
                size.width, size.height, self.encoded.width, self.encoded.height
            )));
        }
        self.backing = size;
        self.decoded += 1;
        self.last_frame = Instant::now();
        self.watchdog.decoded();
        self.counters
            .encoding
            .store(COUNTER_ENCODING, Ordering::Relaxed);
        let decoder = if matches!(&frame, Frame::Gpu(_)) {
            self.hardware
                .as_ref()
                .map_or(0, |decoder| decoder.counter())
        } else {
            self.software_backend.counter()
        };
        self.counters.decoder.store(decoder, Ordering::Relaxed);
        self.pacer.submit(frame);
        if size == control::VIRTUAL_1440P
            && matches!(self.virtual_display, VirtualDisplay::Requested { .. })
        {
            self.virtual_display = VirtualDisplay::Active;
            self.scope.event(
                "media.hevc.virtual_display.active",
                Level::Info,
                json!({"media.width":size.width,"media.height":size.height}),
            )?;
        }
        Ok(())
    }

    fn read_software_frame(&mut self) -> Result<()> {
        let Some(software) = &self.software else {
            return Ok(());
        };
        let Some(output) = software.take()? else {
            return Ok(());
        };
        self.software_decoded += output.decoded;
        self.software_decode_micros += output.decode_micros;
        let picture = match output.frame {
            Ok(frame) => frame,
            Err(error) => {
                self.scope.event(
                    "media.hevc.decode.failed",
                    Level::Warn,
                    json!({"error.type":"hevc_decode","media.decoder":self.software_backend.name(),"error.message":error.to_string()}),
                )?;
                self.recovery("HEVC decoder requested a new reference picture")?;
                if self.decoded == 0 && self.started.elapsed() > Duration::from_secs(12) {
                    return Err(failed(format!(
                        "could not decode the Mac's HEVC stream: {error}"
                    )));
                }
                return Ok(());
            }
        };
        let source = Extent::new(picture.frame.source.0, picture.frame.source.1)?;
        let frame = picture.frame.decoded;
        let size = Extent::new(frame.width, frame.height)?;
        if frame.rgba.len() != size.bytes() {
            return Err(failed("decoder returned an invalid RGBA frame"));
        }
        self.publish_frame(Frame::Software(crate::session::SoftwareFrame {
            image: Arc::new(Framebuffer {
                size,
                rgba: frame.rgba,
            }),
            source,
            assembled_at: picture.assembled_at,
        }))?;
        self.decoded += output.decoded.saturating_sub(1);
        Ok(())
    }

    pub fn take_virtual_warning(&mut self) -> Option<String> {
        self.virtual_warning.take()
    }

    pub fn poll(&mut self) -> Result<Option<Frame>> {
        let now = Instant::now();
        match self.virtual_display {
            VirtualDisplay::Queued if self.decoded != 0 => {
                // Start from a live High Performance session before sending the
                // in-band display command, as the reference client does.
                self.channel
                    .send(&control::virtual_display_configuration())?;
                self.virtual_display = VirtualDisplay::Requested {
                    since: now,
                    layout_seen: false,
                };
                self.scope.event("media.hevc.virtual_display.requested", Level::Info,
                    json!({"media.width":control::VIRTUAL_1440P.width,"media.height":control::VIRTUAL_1440P.height}))?;
            }
            VirtualDisplay::Requested { since, layout_seen }
                if now.saturating_duration_since(since) >= Duration::from_secs(8) =>
            {
                if layout_seen || self.last_frame.elapsed() > Duration::from_secs(3) {
                    return Err(Error::Configuration(
                        "The Mac did not start streaming the 1440p virtual desktop. Turn off the preset in Quality to reconnect to its physical screen.".into(),
                    ));
                }
                self.virtual_display = VirtualDisplay::Physical;
                let problem = "The Mac kept streaming its physical screen after the 1440p request.";
                self.scope.event(
                    "media.hevc.virtual_display.unavailable",
                    Level::Warn,
                    json!({"error.message":problem}),
                )?;
                self.virtual_warning = Some(problem.into());
            }
            _ => (),
        }
        let stats_interval = if self.decoded == 0 { 3 } else { 5 };
        if self.last_stats.elapsed() >= Duration::from_secs(stats_interval) {
            self.scope.event("media.hevc.status",Level::Info,json!({
                "media.packets.authenticated":self.authenticated,"media.packets.ignored":self.rejected,
                "media.nal.packet_types":self.nal_types,"media.frames.decoded":self.decoded,
                "media.software.decoder":self.software_backend.name(),
                "media.software.frames":self.software_decoded,"media.software.decode_us":self.software_decode_micros,
                "media.software.queue_overloads":self.software_overloads,
                "media.pending.groups":self.assembler.pending(),"media.rtp.donl":self.assembler.donl(),"media.keyframe.required":self.need_keyframe,
                "media.selected.ssrc":self.selected,"media.proposal.bank":if self.alternate_bank{123}else{100},
            }))?;
            self.last_stats = now;
        }
        for notice in self.channel.poll()? {
            match notice {
                Notice::Canvas(size)
                    if size != control::VIRTUAL_1440P
                        && matches!(
                            self.virtual_display,
                            VirtualDisplay::Requested {
                                layout_seen: true,
                                ..
                            }
                        ) => {}
                Notice::Canvas(size) if self.encoded != size => {
                    self.encoded = size;
                    self.recovery("Mac video canvas changed")?;
                }
                Notice::Canvas(_) => (),
                Notice::Layout { scaled, backing } => {
                    let changed = self.backing != backing;
                    let mut virtual_ack = false;
                    if let VirtualDisplay::Requested { layout_seen, .. } = &mut self.virtual_display
                        && backing == control::VIRTUAL_1440P
                        && !*layout_seen
                    {
                        *layout_seen = true;
                        virtual_ack = true;
                    }
                    if backing != control::VIRTUAL_1440P
                        && matches!(
                            self.virtual_display,
                            VirtualDisplay::Requested {
                                layout_seen: true,
                                ..
                            }
                        )
                    {
                        continue;
                    }
                    self.scaled = scaled;
                    self.backing = backing;
                    if virtual_ack {
                        self.encoded = backing;
                        self.configuration = self.offers.configuration(self.fps_ceiling == 60)?;
                    }
                    if changed || virtual_ack {
                        self.channel.send(&self.configuration)?;
                        self.receiver.reset();
                        self.selected = None;
                        self.selection_at = now + Duration::from_millis(400);
                        self.candidates.clear();
                        self.counts.clear();
                        self.candidate_bytes = 0;
                        self.assembler.reset();
                        self.recovery("Mac display geometry changed")?;
                        self.scope.event(
                            "media.hevc.geometry.changed",
                            Level::Info,
                            json!({
                                "media.width":backing.width,"media.height":backing.height,
                                "rfb.input.width":scaled.width,"rfb.input.height":scaled.height,
                            }),
                        )?;
                    }
                    self.channel.send(&control::refresh(backing))?;
                }
                Notice::Unsupported(encoding) if self.warned.insert(encoding) => {
                    self.scope.event(
                        "media.control.ignored",
                        Level::Warn,
                        json!({"rfb.control.encoding":encoding}),
                    )?;
                }
                Notice::Unsupported(_) => (),
            }
        }
        self.record_file_audit()?;
        while let Some(packet) = self.early.pop_front() {
            self.media(&packet, now)?;
        }
        let mut units = self.assembler.ready(now)?;
        let mut buffer = [0; 65_536];
        for _ in 0..1024 {
            if !units.is_empty() {
                break;
            }
            match self.video_socket.recv_from(&mut buffer) {
                Ok((length, peer)) if peer == self.video_peer => {
                    self.counters
                        .received
                        .fetch_add(length as u64, Ordering::Relaxed);
                    if length >= 2 && !(192..=223).contains(&buffer[1]) {
                        self.media(&buffer[..length], now)?;
                    }
                }
                Ok(_) => (),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                Err(error) => return Err(error.into()),
            }
            units.extend(self.assembler.ready(Instant::now())?);
        }
        if self.audio.as_ref().is_none_or(|audio| !audio.receiving()) {
            for _ in 0..128 {
                match self.control_socket.recv_from(&mut buffer) {
                    Ok((length, peer)) if peer == self.control_peer => {
                        self.counters
                            .received
                            .fetch_add(length as u64, Ordering::Relaxed);
                    }
                    Ok(_) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if self.selected.is_none() && now >= self.selection_at && !self.counts.is_empty() {
            let mut ids: Vec<_> = self.counts.keys().copied().collect();
            ids.sort_unstable();
            let mut cohorts: Vec<Vec<u32>> = Vec::new();
            for id in ids {
                if let Some(cohort) = cohorts.last_mut()
                    && cohort.len() < 4
                    && cohort
                        .last()
                        .is_some_and(|last| last.checked_add(1) == Some(id))
                {
                    cohort.push(id);
                } else {
                    cohorts.push(vec![id]);
                }
            }
            let cohort = cohorts
                .iter()
                .max_by_key(|group| group.iter().map(|id| self.counts[id]).sum::<usize>())
                .expect("nonempty streams");
            let selected = cohort[0];
            self.scope.event(
                "media.hevc.ssrc.selected",
                Level::Info,
                json!({
                    "media.selected.ssrc":selected,"media.stream.cohort":cohort,
                    "media.stream.packet_bytes":self.counts,
                }),
            )?;
            self.selected = Some(selected);
            let mut candidates: Vec<_> = self
                .candidates
                .drain(..)
                .filter(|packet| packet.ssrc == selected)
                .collect();
            candidates.sort_by_key(|packet| packet.index);
            for packet in candidates {
                self.highest = self.highest.max(packet.index);
                self.assembler.push(packet, now)?;
            }
            self.candidate_bytes = 0;
            self.request_keyframe()?;
        }
        if self.last_feedback.elapsed() >= Duration::from_secs(1) {
            send_udp(&self.video_socket, self.video_peer, &[0], &self.counters)?;
            self.channel.send(&[3, 1, 0, 0, 0, 0, 0, 1, 0, 1])?;
            let mut report = rtp::sender_report(self.offers.video_ssrc)?;
            report.extend_from_slice(&rtp::report(
                self.offers.video_ssrc,
                self.selected.map(|ssrc| (ssrc, self.highest)),
            ));
            let protected = self.feedback.protect(&report)?;
            let heartbeat = if let Some(audio_feedback) = &mut self.audio_feedback {
                send_udp(
                    &self.video_socket,
                    self.video_peer,
                    &protected,
                    &self.counters,
                )?;
                audio_feedback.protect(&rtp::report(self.offers.audio_ssrc, None))?
            } else {
                send_udp(
                    &self.control_socket,
                    self.control_peer,
                    &protected,
                    &self.counters,
                )?;
                self.heartbeat
                    .heartbeat((self.started.elapsed().as_millis() as u32).wrapping_mul(90))?
            };
            send_udp(
                &self.control_socket,
                self.control_peer,
                &heartbeat,
                &self.counters,
            )?;
            self.last_feedback = now;
        }
        let missing = self.assembler.missing(now);
        if !missing.is_empty() && self.last_nack.elapsed() > Duration::from_millis(20) {
            if let Some(selected) = self.selected {
                let mut packet =
                    rtp::report(self.offers.video_ssrc, Some((selected, self.highest)));
                packet.extend_from_slice(&rtp::nack(self.offers.video_ssrc, selected, &missing));
                let protected = self.feedback.protect(&packet)?;
                send_udp(
                    &self.control_socket,
                    self.control_peer,
                    &protected,
                    &self.counters,
                )?;
            }
            self.last_nack = now;
        }
        units.extend(self.assembler.ready(Instant::now())?);
        if let Some(loss) = self.assembler.take_loss() {
            self.scope.event(
                "media.hevc.rtp.loss",
                Level::Warn,
                json!({"media.rtp.loss":&loss}),
            )?;
            self.recovery(&loss.reason)?;
        }
        self.read_software_frame()?;
        self.counters
            .video_assembled
            .fetch_add(units.len() as u64, Ordering::Relaxed);
        for unit in units {
            self.watchdog.expect_picture(now);
            if self.need_keyframe && !unit.random_access {
                continue;
            }
            if unit.random_access {
                self.need_keyframe = false;
            }
            self.decode_video(unit)?;
        }
        if self.need_keyframe {
            self.request_keyframe()?;
        }
        if self.decoded == 0 && self.video_started.elapsed() > Duration::from_secs(20) {
            return Err(Error::ConnectionLost(
                "no decodable HEVC video arrived. Check UDP ports 5900/5901, the Mac's High Performance support, and its active desktop.".into(),
            ));
        }
        if self.decoded != 0 {
            match self.watchdog.action(now) {
                VideoAction::Wait => (),
                VideoAction::Recover => {
                    self.recovery("HEVC video is arriving without a complete picture")?;
                }
                VideoAction::Reconnect => {
                    return Err(Error::ConnectionLost(
                        "HEVC video could not recover a complete picture".into(),
                    ));
                }
            }
        }
        Ok(self.pacer.take(Instant::now()))
    }
}

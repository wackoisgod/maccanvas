//! Apple Screen Sharing file transfers on the authenticated control channel.
//! Wire layout informed by rootshell-vnc (MIT, see THIRD_PARTY_NOTICES.txt).

use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
    time::{Duration, Instant},
};

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use url::Url;

use crate::{audit::Level, drag_out::ExportRequest};

use super::archive::{self, append_bytes};

const DRAG_OUT: u8 = 0x0e;
pub(super) const UPLOAD_REQUEST: u8 = 0x1e;
pub(super) const DRAG: u8 = 0x20;
pub(super) const COPY: u8 = 0x22;
const START_DOWNLOAD: u16 = 1;
const START_UPLOAD: u16 = 2;
const STOP: u16 = 5;
const SUMMARY: u16 = 0x64;
const ITEM: u16 = 0x65;
const DATA: u16 = 0x66;
const COMPRESSED_DATA: u16 = 0x67;
const END: u16 = 0x68;
const COMPLETE: u16 = 0xc8;
const PROGRESS: u16 = 0x12c;
const FILE_URL: &[u8] = b"public.file-url";
const MAX_COPY: usize = 1 << 20;
const MAX_SCRAP: usize = 16 << 20;
const MAX_FILE: u64 = 1 << 30;
const CHUNK: usize = 32 << 10;
const OFFER_TIMEOUT: Duration = Duration::from_secs(10);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Default)]
pub(super) struct Capabilities {
    pub upload: bool,
    pub download: bool,
}

impl Capabilities {
    pub fn parse(name_field: &[u8]) -> Self {
        if name_field.len() < 22 || !name_field.starts_with(&[0, 0]) {
            return Self::default();
        }
        let supports =
            |command: u8| name_field[6 + usize::from(command / 8)] & (0x80 >> (command % 8)) != 0;
        let copy = supports(DRAG) && supports(COPY);
        Self {
            upload: copy && supports(UPLOAD_REQUEST),
            download: copy && supports(DRAG_OUT),
        }
    }
}

pub(super) struct Transfer {
    capabilities: Capabilities,
    phase: Option<Phase>,
    deadline: Instant,
    pub status: Option<String>,
    left_held: bool,
    remote_drag: Option<String>,
    pub drag_changed: Option<Option<String>>,
    /// Transfer receipts for the session's audit log, drained by the client.
    pub audit: Vec<(&'static str, Level, Value)>,
}

enum Phase {
    Offered {
        id: u32,
        upload: Upload,
    },
    Sending {
        id: u32,
        upload: Upload,
    },
    Confirming {
        id: u32,
        upload: Upload,
    },
    Requested {
        request: ExportRequest,
        expected_path: String,
    },
    AwaitingExplorer {
        request: ExportRequest,
        path: String,
    },
    Receiving {
        id: u32,
        download: Download,
    },
}

struct Upload {
    file: File,
    source: String,
    name: String,
    destination: Option<String>,
    total: u64,
    remaining: u64,
    digest: Sha256,
}

struct Download {
    request: ExportRequest,
    path: String,
    item: Option<DownloadItem>,
    inflater: Decompress,
}

struct DownloadItem {
    temporary: NamedTempFile,
    size: u64,
    remaining: u64,
    digest: Sha256,
}

impl Transfer {
    pub fn new(capabilities: Capabilities) -> Self {
        Self {
            capabilities,
            phase: None,
            deadline: Instant::now(),
            status: None,
            left_held: false,
            remote_drag: None,
            drag_changed: None,
            audit: Vec::new(),
        }
    }

    pub fn offer(&mut self, path: &Path) -> Option<Vec<u8>> {
        if !self.capabilities.upload {
            self.status = Some("This Mac does not advertise Screen Sharing uploads.".into());
            return None;
        }
        if self.busy() {
            return None;
        }
        let result = (|| -> io::Result<_> {
            let upload = Upload::open(path)?;
            let id = rand::random::<u32>().max(1);
            let offer = drag_offer(id, &upload.name)?;
            let attributes = upload.attributes();
            self.set_phase(Phase::Offered { id, upload }, OFFER_TIMEOUT);
            Ok((offer, attributes))
        })();
        match result {
            Ok((offer, attributes)) => {
                self.audit
                    .push(("file.transfer.requested", Level::Info, attributes));
                self.status = Some("Waiting for the Mac to accept the file…".into());
                Some(offer)
            }
            Err(error) => {
                self.status = Some(format!("Could not start upload. {error}"));
                None
            }
        }
    }

    pub fn request_export(&mut self, request: ExportRequest) -> Option<Vec<u8>> {
        let expected_path = self.remote_drag.as_ref()?;
        if !self.capabilities.download || drag_name(expected_path) != Some(request.name.as_str()) {
            return None;
        }
        let expected_path = expected_path.clone();
        if self.busy() {
            return None;
        }
        self.set_phase(
            Phase::Requested {
                request,
                expected_path,
            },
            OFFER_TIMEOUT,
        );
        self.status = Some("Waiting for the file from the Mac…".into());
        let mut request = vec![DRAG_OUT, 0, 0, 0];
        request.extend_from_slice(&rand::random::<u32>().max(1).to_be_bytes());
        Some(request)
    }

    pub fn pointer(&mut self, buttons: u8) {
        self.left_held = buttons & 1 != 0;
        if !self.left_held {
            self.set_remote_drag(None);
        }
    }

    fn set_remote_drag(&mut self, path: Option<String>) {
        if self.remote_drag != path {
            self.drag_changed = Some(path.as_deref().and_then(drag_name).map(str::to_owned));
            self.remote_drag = path;
        }
    }

    fn busy(&mut self) -> bool {
        if self.phase.is_some() {
            self.status = Some("A file transfer is already in progress.".into());
        }
        self.phase.is_some()
    }

    fn set_phase(&mut self, phase: Phase, timeout: Duration) {
        self.phase = Some(phase);
        self.deadline = Instant::now() + timeout;
    }

    pub fn tick(&mut self, can_send_data: bool) -> Vec<Vec<u8>> {
        if matches!(&self.phase, Some(
            Phase::Requested { request, .. } | Phase::AwaitingExplorer { request, .. }
            | Phase::Receiving { download: Download { request, .. }, .. }
        ) if request.is_cancelled())
        {
            return self.fail("Windows file drag canceled.");
        }
        if self.phase.is_some() && Instant::now() >= self.deadline {
            let message = match self.phase.as_ref() {
                Some(Phase::Offered { .. }) => {
                    "The Mac did not accept the drop. Try the desktop or a Finder folder."
                }
                Some(Phase::Requested { .. }) => {
                    "The Mac did not send a file. Drag a file from Finder into Explorer."
                }
                Some(Phase::AwaitingExplorer { .. }) => {
                    "Explorer did not request the file in time."
                }
                _ => "File transfer timed out.",
            };
            return self.fail(message);
        }
        if !can_send_data {
            return Vec::new();
        }
        if matches!(&self.phase, Some(Phase::AwaitingExplorer { request, .. }) if request.is_requested())
        {
            let Some(Phase::AwaitingExplorer { request, path }) = self.phase.take() else {
                unreachable!("checked the pending Explorer export above");
            };
            return self.start_download(request, &path);
        }
        let Some(Phase::Sending { id, upload }) = self.phase.as_mut() else {
            return Vec::new();
        };
        let id = *id;
        if upload.remaining == 0 {
            let Some(Phase::Sending { upload, .. }) = self.phase.take() else {
                unreachable!("checked the active upload above");
            };
            self.set_phase(Phase::Confirming { id, upload }, TRANSFER_TIMEOUT);
            return vec![copy(END, id, &[])];
        }
        match upload.chunk() {
            Ok(data) => {
                self.deadline = Instant::now() + TRANSFER_TIMEOUT;
                vec![copy(DATA, id, &data)]
            }
            Err(error) => self.fail(&format!("Could not read the dropped file. {error}")),
        }
    }

    pub fn receive(&mut self, packet: &[u8]) -> Vec<Vec<u8>> {
        match packet[0] {
            UPLOAD_REQUEST => self.accept_upload(packet),
            DRAG => self.accept_download(packet),
            COPY => self.receive_copy(packet),
            _ => Vec::new(),
        }
    }

    fn accept_upload(&mut self, packet: &[u8]) -> Vec<Vec<u8>> {
        let Some(Phase::Offered { id, .. }) = self.phase else {
            return Vec::new();
        };
        if be32(packet, 4) != Some(id) {
            return Vec::new();
        }
        let path = &packet[12..];
        if !valid_remote_path(path) {
            return self.fail("The Mac returned an invalid destination.");
        }
        let Some(Phase::Offered { mut upload, .. }) = self.phase.take() else {
            unreachable!("the upload offer was just matched");
        };
        upload.destination = Some(String::from_utf8_lossy(path).into_owned());
        let mut summary = vec![0; 8];
        for value in [upload.total, upload.total, 1, 1, 0] {
            summary.extend_from_slice(&value.to_be_bytes());
        }
        summary.extend_from_slice(&[0; 4]);
        let packets = vec![
            start(START_UPLOAD, id, path),
            copy(SUMMARY, id, &summary),
            copy(ITEM, id, &upload.item()),
        ];
        self.set_phase(Phase::Sending { id, upload }, TRANSFER_TIMEOUT);
        self.status = Some("Sending file to the Mac…".into());
        packets
    }

    fn accept_download(&mut self, packet: &[u8]) -> Vec<Vec<u8>> {
        if self.capabilities.download && self.phase.is_none() && self.left_held {
            if let Ok(Some(path)) = dragged_path(packet)
                && drag_name(&path).is_some()
            {
                self.set_remote_drag(Some(path));
            }
            return Vec::new();
        }
        let Some(Phase::Requested { expected_path, .. }) = &self.phase else {
            return Vec::new();
        };
        if Instant::now() >= self.deadline {
            return Vec::new();
        }
        // The Mac picks the reply handle. Only a recent, explicit local drop opens this window.
        let path = match dragged_path(packet) {
            Ok(Some(path)) => path,
            Ok(None) => return Vec::new(),
            Err(error) => return self.fail(&error.to_string()),
        };
        if *expected_path != path {
            return Vec::new();
        }
        let Some(Phase::Requested { request, .. }) = self.phase.take() else {
            unreachable!("the download request was just matched");
        };
        self.set_phase(Phase::AwaitingExplorer { request, path }, TRANSFER_TIMEOUT);
        Vec::new()
    }

    fn start_download(&mut self, request: ExportRequest, path: &str) -> Vec<Vec<u8>> {
        let id = rand::random::<u32>().max(1);
        let download = Download {
            request,
            path: path.into(),
            item: None,
            inflater: Decompress::new(true),
        };
        self.audit.push((
            "file.transfer.requested",
            Level::Info,
            download.attributes(),
        ));
        self.set_phase(Phase::Receiving { id, download }, TRANSFER_TIMEOUT);
        self.status = Some("Receiving file from the Mac…".into());
        vec![start(START_DOWNLOAD, id, path.as_bytes())]
    }

    fn receive_copy(&mut self, packet: &[u8]) -> Vec<Vec<u8>> {
        let command = be16(packet, 8).expect("validated copy header");
        let session = be32(packet, 10).expect("validated copy header");
        let body = &packet[14..];
        match self.phase.as_mut() {
            Some(Phase::Sending { id, .. } | Phase::Confirming { id, .. }) if *id == session => {
                if command == COMPLETE {
                    let status = be16(body, 0).map(|value| value as i16);
                    if status == Some(0) && matches!(self.phase, Some(Phase::Confirming { .. })) {
                        let Some(Phase::Confirming { upload, .. }) = self.phase.take() else {
                            unreachable!("the upload confirmation was just matched");
                        };
                        let mut attributes = upload.attributes();
                        attributes["file.destination.directory"] = json!(upload.destination);
                        attributes["file.hash.sha256"] =
                            json!(format!("{:x}", upload.digest.finalize()));
                        attributes["event.outcome"] = json!("success");
                        self.audit
                            .push(("file.transfer.completed", Level::Info, attributes));
                        self.status = Some("File sent to the Mac.".into());
                    } else {
                        return self.fail(&format!(
                            "The Mac could not save the file (status {}).",
                            status.unwrap_or(-1)
                        ));
                    }
                } else if command == PROGRESS {
                    self.deadline = Instant::now() + TRANSFER_TIMEOUT;
                }
            }
            Some(Phase::Receiving { id, download }) if *id == session => {
                match download.receive(command, body) {
                    Ok(Some(item)) => {
                        let Some(Phase::Receiving { download, .. }) = self.phase.take() else {
                            unreachable!("download just received its final item");
                        };
                        let mut attributes = download.attributes();
                        attributes["file.path"] = json!(item.temporary.path().to_string_lossy());
                        attributes["file.size"] = json!(item.size);
                        attributes["file.hash.sha256"] =
                            json!(format!("{:x}", item.digest.finalize()));
                        attributes["event.outcome"] = json!("success");
                        self.audit
                            .push(("file.transfer.completed", Level::Info, attributes));
                        download.request.complete(item.temporary);
                        self.status = Some("File ready for Explorer.".into());
                    }
                    Ok(None) => {
                        self.deadline = Instant::now() + TRANSFER_TIMEOUT;
                        if command == ITEM
                            && let Some(item) = &download.item
                        {
                            self.audit.push((
                                "file.temporary.created",
                                Level::Info,
                                json!({
                                    "file.path":item.temporary.path().to_string_lossy(),
                                    "file.transfer.direction":"download",
                                }),
                            ));
                        }
                    }
                    Err(error) => {
                        return self.fail(&format!("Could not download the file. {error}"));
                    }
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn fail(&mut self, message: &str) -> Vec<Vec<u8>> {
        self.status = Some(message.into());
        let (id, mut attributes, cancelled) = match self.phase.take() {
            Some(Phase::Offered { upload, .. }) => (None, upload.attributes(), false),
            Some(Phase::Sending { id, upload } | Phase::Confirming { id, upload }) => {
                (Some(id), upload.attributes(), false)
            }
            Some(Phase::Receiving { id, download }) => (
                Some(id),
                download.attributes(),
                download.request.is_cancelled(),
            ),
            // Nothing was requested from the Mac before Explorer asked for the file.
            _ => return Vec::new(),
        };
        let (name, level) = if cancelled {
            attributes["event.outcome"] = json!("cancelled");
            ("file.transfer.cancelled", Level::Info)
        } else {
            attributes["event.outcome"] = json!("failure");
            attributes["error.type"] = json!("file_transfer");
            attributes["error.message"] = json!(message);
            ("file.transfer.failed", Level::Error)
        };
        self.audit.push((name, level, attributes));
        id.map(|id| vec![copy(STOP, id, &[])]).unwrap_or_default()
    }
}

impl Upload {
    fn open(path: &Path) -> io::Result<Self> {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty() && name.len() <= 1024)
            .ok_or_else(|| invalid("The file name is too long or cannot be encoded."))?;
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            File::options()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(path)?
        };
        #[cfg(not(windows))]
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(invalid(
                    "Drop a regular file instead of a link or cloud placeholder.",
                ));
            }
        }
        if !metadata.is_file() {
            return Err(invalid("Drop a regular file. Folders are not supported."));
        }
        let total = metadata.len();
        if total > MAX_FILE {
            return Err(invalid("Files must be 1 GiB or smaller."));
        }
        Ok(Self {
            file,
            source: path.to_string_lossy().into_owned(),
            name: name.into(),
            destination: None,
            total,
            remaining: total,
            digest: Sha256::new(),
        })
    }

    fn attributes(&self) -> Value {
        json!({
            "file.transfer.direction":"upload","file.source.path":self.source,
            "file.size":self.total,"network.encrypted":true,
            "network.protocol.name":"apple_screen_sharing",
        })
    }

    fn item(&self) -> Vec<u8> {
        let mut body = vec![0; 104];
        body[0] = 1;
        body[42..50].copy_from_slice(&self.total.to_be_bytes());
        body[94..96].copy_from_slice(&0o100644_u16.to_be_bytes());
        body[100..102].copy_from_slice(&(self.name.len() as u16).to_be_bytes());
        body.extend_from_slice(self.name.as_bytes());
        body.push(0);
        body
    }

    fn chunk(&mut self) -> io::Result<Vec<u8>> {
        let size = self.remaining.min(CHUNK as u64) as usize;
        let mut body = vec![0; size + 4];
        body[..4].copy_from_slice(&(size as u32).to_be_bytes());
        self.file.read_exact(&mut body[4..])?;
        self.digest.update(&body[4..]);
        self.remaining -= size as u64;
        Ok(body)
    }
}

impl Download {
    fn attributes(&self) -> Value {
        json!({
            "file.transfer.direction":"download","file.source.path":self.path,
            "network.encrypted":true,"network.protocol.name":"apple_screen_sharing",
        })
    }

    fn receive(&mut self, command: u16, body: &[u8]) -> io::Result<Option<DownloadItem>> {
        match command {
            SUMMARY => {
                if be64(body, 24) != Some(1) || be64(body, 40) != Some(0) {
                    return Err(invalid("Drag one regular file from the Mac."));
                }
                if be64(body, 8).is_none_or(|size| size > MAX_FILE) {
                    return Err(invalid("Files must be 1 GiB or smaller."));
                }
            }
            ITEM => {
                if self.item.is_some() || body.first() != Some(&1) || be16(body, 92) != Some(0) {
                    return Err(invalid("Drag one regular file from the Mac."));
                }
                if be64(body, 34) != Some(0) {
                    return Err(invalid("This Mac file uses a resource fork."));
                }
                let size = be64(body, 42)
                    .filter(|size| *size <= MAX_FILE)
                    .ok_or_else(|| invalid("Invalid file size."))?;
                let name_len = usize::from(be16(body, 100).unwrap_or(0));
                let name = body
                    .get(104..104 + name_len)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .filter(|name| safe_windows_name(name))
                    .ok_or_else(|| invalid("The file name cannot be saved on Windows."))?;
                if name != self.request.name {
                    return Err(invalid("The Mac changed the dragged filename."));
                }
                self.item = Some(DownloadItem {
                    temporary: NamedTempFile::new()?,
                    size,
                    remaining: size,
                    digest: Sha256::new(),
                });
            }
            DATA => self.write(packet_data(body, 0)?)?,
            COMPRESSED_DATA => {
                let size = be32(body, 2)
                    .filter(|size| *size <= 4 * MAX_COPY as u32)
                    .ok_or_else(|| invalid("Invalid compressed file chunk size."))?;
                if self
                    .item
                    .as_ref()
                    .is_none_or(|item| u64::from(size) > item.remaining)
                {
                    return Err(invalid("The Mac sent more data than the file contains."));
                }
                let data = inflate(&mut self.inflater, packet_data(body, 6)?, size as usize)?;
                self.write(&data)?;
            }
            END => {
                if !(body.is_empty() || body.get(..4) == Some(&[0; 4])) {
                    return Err(invalid("The Mac reported a file transfer error."));
                }
                let item = self
                    .item
                    .take()
                    .filter(|item| item.remaining == 0)
                    .ok_or_else(|| invalid("The Mac sent an incomplete file."))?;
                return Ok(Some(item));
            }
            _ => {}
        }
        Ok(None)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let item = self
            .item
            .as_mut()
            .ok_or_else(|| invalid("The Mac sent data before the file header."))?;
        let remaining = item
            .remaining
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| invalid("The Mac sent more data than the file contains."))?;
        item.temporary.write_all(bytes)?;
        item.digest.update(bytes);
        item.remaining = remaining;
        Ok(())
    }
}

fn safe_windows_name(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.encode_utf16().count() > 240
        || name
            .chars()
            .any(|ch| ch.is_control() || bidi_control(ch) || "<>:\"/\\|?*".contains(ch))
    {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        base.strip_prefix(prefix)
            .is_some_and(|suffix| suffix.chars().count() == 1 && "0123456789¹²³".contains(suffix))
    })
}

/// Directional formatting can disguise an extension, so "invoice\u{202e}fdp.exe"
/// is displayed as "invoiceexe.pdf".
fn bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

fn valid_remote_path(path: &[u8]) -> bool {
    path.starts_with(b"/") && !path.contains(&0) && std::str::from_utf8(path).is_ok()
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn be16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn be32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn be64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn packet_data(bytes: &[u8], offset: usize) -> io::Result<&[u8]> {
    let count = be32(bytes, offset).ok_or_else(|| invalid("Missing file chunk length."))? as usize;
    let data = &bytes[offset + 4..];
    if count != data.len() {
        return Err(invalid("Invalid file chunk length."));
    }
    Ok(data)
}

fn inflate(inflater: &mut Decompress, bytes: &[u8], size: usize) -> io::Result<Vec<u8>> {
    let mut result = vec![0; size + 1];
    let input_before = inflater.total_in();
    let output_before = inflater.total_out();
    inflater
        .decompress(bytes, &mut result, FlushDecompress::Sync)
        .map_err(io::Error::other)?;
    if inflater.total_in() - input_before != bytes.len() as u64
        || inflater.total_out() - output_before != size as u64
    {
        return Err(invalid("Invalid decompressed length."));
    }
    result.truncate(size);
    Ok(result)
}

pub(super) fn drag_offer(id: u32, name: &str) -> io::Result<Vec<u8>> {
    let mut url = Url::parse("file:///tmp/").expect("valid file URL");
    url.path_segments_mut()
        .expect("hierarchical file URL")
        .pop_if_empty()
        .push(name);
    let mut scrap = Vec::new();
    scrap.extend_from_slice(&1_u32.to_be_bytes());
    append_bytes(&mut scrap, FILE_URL);
    scrap.extend_from_slice(&0_u32.to_be_bytes());
    scrap.extend_from_slice(&1_u32.to_be_bytes());
    append_bytes(&mut scrap, b"com.apple.ostype");
    append_bytes(&mut scrap, b"furl");
    append_bytes(&mut scrap, url.as_str().as_bytes());
    let mut compressed = Vec::with_capacity(scrap.len() + 128);
    let mut compressor = Compress::new(Compression::fast(), true);
    compressor
        .compress_vec(&scrap, &mut compressed, FlushCompress::Sync)
        .map_err(io::Error::other)?;
    if compressor.total_in() != scrap.len() as u64 {
        return Err(invalid("Could not pack the file drop."));
    }
    let mut packet = vec![DRAG, 0, 0, 0];
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&(scrap.len() as u32).to_be_bytes());
    append_bytes(&mut packet, &compressed);
    Ok(packet)
}

fn drag_name(path: &str) -> Option<&str> {
    path.rsplit('/')
        .next()
        .filter(|name| safe_windows_name(name))
}

fn dragged_path(packet: &[u8]) -> io::Result<Option<String>> {
    let size = be32(packet, 8).expect("validated drag header") as usize;
    let scrap = inflate(&mut Decompress::new(true), &packet[16..], size)?;
    let mut cursor = scrap.as_slice();
    let mut path = None;
    let invalid_archive = || invalid("Invalid Mac file drag.");
    while !cursor.is_empty() {
        let flavors = archive::count(&mut cursor).ok_or_else(invalid_archive)?;
        for _ in 0..flavors {
            let (kind, value) = archive::flavor(&mut cursor, |_| {}).ok_or_else(invalid_archive)?;
            if kind != FILE_URL {
                continue;
            }
            if path.is_some() {
                return Err(invalid("Drag one regular file from the Mac."));
            }
            let url = std::str::from_utf8(value)
                .ok()
                .and_then(|value| Url::parse(value.trim_end_matches('\0')).ok())
                .filter(|url| url.scheme() == "file" && url.host_str().is_none())
                .ok_or_else(|| invalid("The Mac did not offer a local file."))?;
            let remote = percent_encoding::percent_decode_str(url.path())
                .decode_utf8()
                .map_err(|_| invalid("The Mac offered an invalid file path."))?;
            if !valid_remote_path(remote.as_bytes()) || remote.len() > 1279 {
                return Err(invalid("The Mac offered an invalid file path."));
            }
            path = Some(remote.into_owned());
        }
    }
    Ok(path)
}

fn start(command: u16, id: u32, path: &[u8]) -> Vec<u8> {
    let mut body = vec![0; 6];
    body[3] = u8::from(command == START_DOWNLOAD);
    append_bytes(&mut body, path);
    body.push(0);
    copy(command, id, &body)
}

fn copy(command: u16, id: u32, body: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(14 + body.len());
    packet.extend_from_slice(&[COPY, 0]);
    packet.extend_from_slice(&(8 + body.len() as u32).to_be_bytes());
    packet.extend_from_slice(&1_u16.to_be_bytes());
    packet.extend_from_slice(&command.to_be_bytes());
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(body);
    packet
}

/// Validate a file message header before using it to reassemble encrypted records.
pub(super) fn packet_size(bytes: &[u8]) -> Option<usize> {
    match *bytes.first()? {
        UPLOAD_REQUEST => {
            let length = be32(bytes, 8)? as usize;
            ((1..=65_536).contains(&length) && bytes.get(12).is_none_or(|&byte| byte == b'/'))
                .then_some(12 + length)
        }
        DRAG if bytes.starts_with(&[DRAG, 0, 0, 0]) => {
            let expanded = be32(bytes, 8)? as usize;
            let compressed = be32(bytes, 12)? as usize;
            ((1..=MAX_SCRAP).contains(&expanded)
                && (1..=expanded + 1024).contains(&compressed)
                && bytes.get(16).is_none_or(|&byte| byte == 0x78))
            .then_some(16 + compressed)
        }
        COPY if bytes.get(1) == Some(&0) && be16(bytes, 6) == Some(1) => {
            let length = be32(bytes, 2)? as usize;
            ((8..=MAX_COPY).contains(&length)
                && matches!(
                    be16(bytes, 8)?,
                    SUMMARY | ITEM | DATA | COMPRESSED_DATA | END | COMPLETE | PROGRESS
                ))
            .then_some(6 + length)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn explorer_export_waits_for_the_drop_target_to_request_contents() {
        let mut transfer = Transfer::new(Capabilities {
            download: true,
            upload: false,
        });
        let offer = drag_offer(42, "Mac.txt").unwrap();
        transfer.pointer(1);
        assert!(transfer.receive(&offer).is_empty());
        let (request, _file) = ExportRequest::new("Mac.txt".into());
        let requested = request.request_signal();
        assert!(transfer.request_export(request).is_some());
        transfer.pointer(0);
        assert!(transfer.receive(&offer).is_empty());
        assert!(transfer.tick(true).is_empty());

        requested.store(true, Ordering::Release);
        assert!(transfer.tick(false).is_empty());
        let packets = transfer.tick(true);
        assert_eq!(packets.len(), 1);
        assert_eq!(be16(&packets[0], 8), Some(START_DOWNLOAD));
        assert_eq!(&packets[0][24..], b"/tmp/Mac.txt\0");
        assert!(transfer.tick(true).is_empty());
    }

    #[test]
    fn downloads_cannot_escape_the_destination_or_name_windows_devices() {
        for name in [
            "",
            ".",
            "..",
            "../Mac.txt",
            "nested\\Mac.txt",
            "Mac.txt:stream",
            "Mac.txt.",
            "Mac.txt ",
            "NUL.txt",
            "con .txt",
            "LPT².txt",
            "COM1",
            "CONIN$",
            "x\0y",
            "invoice\u{202e}fdp.exe",
            "Mac\u{2067}.txt",
            "Mac\u{200f}.txt",
        ] {
            assert!(!safe_windows_name(name), "accepted {name:?}");
        }
        assert!(safe_windows_name("Mac report € – 東京.txt"));
    }

    #[test]
    fn failed_download_removes_its_partial_file() {
        let (request, _file) = ExportRequest::new("Mac.txt".into());
        let mut download = Download {
            request,
            path: "/tmp/Mac.txt".into(),
            item: None,
            inflater: Decompress::new(true),
        };
        let mut item = vec![0; 104];
        item[0] = 1;
        item[42..50].copy_from_slice(&2_u64.to_be_bytes());
        item[100..102].copy_from_slice(&7_u16.to_be_bytes());
        item.extend_from_slice(b"Mac.txt\0");
        download.receive(ITEM, &item).unwrap();
        let path = download.item.as_ref().unwrap().temporary.path().to_owned();
        assert!(path.exists());
        download.receive(DATA, &[0, 0, 0, 1, b'a']).unwrap();
        assert!(download.receive(END, &[0; 4]).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn unaccepted_drop_leaves_requested_and_failed_receipts() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Windows.txt");
        std::fs::write(&path, b"Windows file").unwrap();
        let mut transfer = Transfer::new(Capabilities {
            upload: true,
            download: false,
        });
        assert!(transfer.offer(&path).is_some());
        transfer.deadline = Instant::now();
        assert!(transfer.tick(true).is_empty());
        let names: Vec<_> = transfer.audit.iter().map(|(name, ..)| *name).collect();
        assert_eq!(names, ["file.transfer.requested", "file.transfer.failed"]);
        let failed = &transfer.audit[1].2;
        assert_eq!(failed["file.transfer.direction"], "upload");
        assert_eq!(failed["file.source.path"], path.to_string_lossy().as_ref());
        assert_eq!(failed["file.size"], 12);
        assert_eq!(failed["event.outcome"], "failure");
    }
}

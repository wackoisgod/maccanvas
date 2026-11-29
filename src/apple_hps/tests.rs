use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use flate2::{Compression, write::ZlibEncoder};
use plist::{Dictionary, Value};
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, pkcs8::EncodePublicKey};
use serde_json::json;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    audit::Audit,
    auth::Credentials,
    credentials::CredentialSource,
    input::Command,
    profiles::{AuthMode, Profile},
    session::{Event, Request, Session},
    streaming::{Encoding, StreamSettings},
};

use super::crypto::{Records, SrtpSender};

static PEER_TEST: Mutex<()> = Mutex::new(());

const SAMPLE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "\\crates\\native-hevc\\tests\\data\\pattern444.hevc"
));

const CLIP_RTF: &[u8] = b"{\\rtf1\\ansi \\b Styled clipboard fixture\\b0 }";

fn clipboard_png() -> &'static [u8] {
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
    use std::sync::OnceLock;

    static PNG: OnceLock<Vec<u8>> = OnceLock::new();
    PNG.get_or_init(|| {
        // Incompressible pixels force uploads to span encrypted records.
        let mut state = 0x1234_abcd_u32;
        let image: Vec<_> = (0..192 * 128 * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&image, 192, 128, ExtendedColorType::Rgba8)
            .unwrap();
        png
    })
}

fn clipboard_fixture(text: &str) -> crate::clipboard::Content {
    crate::clipboard::Content {
        text: Some(Zeroizing::new(text.into())),
        png: Some(Zeroizing::new(clipboard_png().to_vec())),
        rtf: Some(Zeroizing::new(CLIP_RTF.to_vec())),
    }
}

fn read_u32(stream: &mut impl Read) -> u32 {
    let mut bytes = [0; 4];
    stream.read_exact(&mut bytes).unwrap();
    u32::from_be_bytes(bytes)
}

fn read_record(stream: &mut TcpStream, cipher: &mut Records) -> Vec<u8> {
    let mut length = [0; 2];
    stream.read_exact(&mut length).unwrap();
    let mut data = vec![0; usize::from(u16::from_be_bytes(length))];
    stream.read_exact(&mut data).unwrap();
    cipher.decrypt(&data).unwrap().to_vec()
}

fn nals(data: &[u8]) -> Vec<&[u8]> {
    let mut offsets = Vec::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        let length = if data[index..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if data[index..].starts_with(&[0, 0, 1]) {
            3
        } else {
            index += 1;
            continue;
        };
        offsets.push((index, index + length));
        index += length;
    }
    offsets
        .iter()
        .enumerate()
        .map(|(index, (_, begin))| {
            &data[*begin..offsets.get(index + 1).map_or(data.len(), |(end, _)| *end)]
        })
        .collect()
}

fn media_payloads() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for (don, nal) in nals(SAMPLE).into_iter().enumerate() {
        assert!(nal.len() >= 2);
        if nal.len() < 1000 {
            let mut payload = nal[..2].to_vec();
            payload.extend_from_slice(&(don as u16).to_be_bytes());
            payload.extend_from_slice(&nal[2..]);
            out.push(payload);
        } else {
            let chunks: Vec<_> = nal[2..].chunks(900).collect();
            for (index, chunk) in chunks.iter().enumerate() {
                let mut payload = vec![
                    (nal[0] & 0x81) | (49 << 1),
                    nal[1],
                    ((nal[0] >> 1) & 63)
                        | if index == 0 { 128 } else { 0 }
                        | if index + 1 == chunks.len() { 64 } else { 0 },
                ];
                payload.extend_from_slice(&(don as u16).to_be_bytes());
                payload.extend_from_slice(chunk);
                out.push(payload);
            }
        }
    }
    out
}

fn media_answer() -> Vec<u8> {
    let mut encoded = ZlibEncoder::new(Vec::new(), Compression::default());
    encoded
        .write_all(&[0x2a, 6, 0x20, 64, 0x28, 48, 0x30, 1])
        .unwrap();
    let mut dictionary = Dictionary::new();
    dictionary.insert(
        "avcMediaStreamNegotiatorMediaBlob".into(),
        Value::Data(encoded.finish().unwrap()),
    );
    let mut plist = Vec::new();
    Value::Dictionary(dictionary)
        .to_writer_binary(&mut plist)
        .unwrap();
    let mut combined = super::offers::Offers::new(false, 0).unwrap().audio;
    combined.extend_from_slice(&[17; 92]);
    combined.extend_from_slice(&plist);
    plist = combined;
    let mut message = vec![0, 0, 0, 3];
    message.extend_from_slice(&[0; 8]);
    message.extend_from_slice(&1105_i32.to_be_bytes());
    message.extend_from_slice(&20_u16.to_be_bytes());
    let mut layout = vec![0; 20];
    layout[..2].copy_from_slice(&1_u16.to_be_bytes());
    layout[2..4].copy_from_slice(&32_u16.to_be_bytes());
    layout[4..6].copy_from_slice(&24_u16.to_be_bytes());
    layout[6..8].copy_from_slice(&64_u16.to_be_bytes());
    layout[8..10].copy_from_slice(&48_u16.to_be_bytes());
    message.extend_from_slice(&layout);
    message.extend_from_slice(&[0; 8]);
    message.extend_from_slice(&1010_i32.to_be_bytes());
    message.extend_from_slice(&(plist.len() as u16).to_be_bytes());
    message.extend_from_slice(&plist);
    let mut cursor = ZlibEncoder::new(Vec::new(), Compression::default());
    cursor.write_all(&[3, 2, 1, 0, 255]).unwrap();
    let cursor = cursor.finish().unwrap();
    message.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 1]);
    message.extend_from_slice(&1104_i32.to_be_bytes());
    message.extend_from_slice(&1000_u32.to_be_bytes());
    message.extend_from_slice(&(cursor.len() as u32).to_be_bytes());
    message.extend_from_slice(&cursor);
    message
}

#[test]
fn encrypted_apple_peer_decodes_real_hevc_and_preserves_input_and_hello_gates() {
    encrypted_apple_peer(false, 0, false);
}

#[test]
fn unexpected_hevc_control_disconnect_requests_automatic_reconnect() {
    encrypted_apple_peer(true, 0, false);
}

#[test]
fn cold_hevc_connection_retries_before_showing_an_error() {
    encrypted_apple_peer(false, 2, false);
}

const DROP_FILE: &[u8] = b"The encrypted Windows file contents.";
const FETCH_FILE: &[u8] = b"The encrypted Mac file contents.";

#[test]
fn encrypted_apple_file_drag_round_trips() {
    encrypted_apple_peer(false, 0, true);
}

fn bind_loopback_peer() -> (TcpListener, UdpSocket, UdpSocket, u16) {
    let mut last_error = None;
    for _ in 0..128 {
        let control = UdpSocket::bind(("127.0.0.2", 0)).unwrap();
        let port = control.local_addr().unwrap().port();
        let Some(video_port) = port.checked_add(1) else {
            continue;
        };
        // Let Windows select a usable UDP port. The TCP ephemeral allocator
        // can select ports from a range Windows has reserved for UDP.
        match UdpSocket::bind(("127.0.0.2", video_port)).and_then(|video| {
            TcpListener::bind(("127.0.0.2", port)).map(|listener| (listener, video))
        }) {
            Ok((listener, video)) => return (listener, video, control, port),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                last_error = Some(error);
            }
            Err(error) => panic!("Could not bind Apple Screen Sharing test media: {error}"),
        }
    }
    panic!("Could not reserve Apple Screen Sharing test ports: {last_error:?}");
}

fn encrypted_apple_peer(drop_connection: bool, startup_failures: usize, test_files: bool) {
    let _peer_test = PEER_TEST.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut audit = Audit::start(directory.path().join("audit")).unwrap();
    let (listener, video_socket, control_socket, port) = bind_loopback_peer();
    let (observed, received) = mpsc::channel();
    let (shutdown, shutdown_requested) = mpsc::channel();
    let private = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap();
    let public = private.to_public_key().to_public_key_der().unwrap();
    let server = thread::spawn(move || {
        for _ in 0..startup_failures {
            let (socket, _) = listener.accept().unwrap();
            drop(socket);
        }
        let (mut socket, peer) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        socket.write_all(b"RFB 003.889\n").unwrap();
        let mut banner = [0; 12];
        socket.read_exact(&mut banner).unwrap();
        assert_eq!(&banner, b"RFB 003.889\n");
        socket.write_all(&[1, 33]).unwrap();
        let mut initial = [0; 15];
        socket.read_exact(&mut initial).unwrap();
        assert_eq!(
            &initial,
            b"\x21\x00\x00\x00\x0a\x01\x00RSA1\x00\x00\x00\x00"
        );
        let mut key_packet = vec![0, 0];
        key_packet.extend_from_slice(&(public.as_ref().len() as u32).to_be_bytes());
        key_packet.extend_from_slice(public.as_ref());
        socket
            .write_all(&(key_packet.len() as u32).to_be_bytes())
            .unwrap();
        socket.write_all(&key_packet).unwrap();
        let size = read_u32(&mut socket) as usize;
        assert_eq!(size, 394);
        let mut response = vec![0; size];
        socket.read_exact(&mut response).unwrap();
        let shared = private.decrypt(Pkcs1v15Encrypt, &response[138..]).unwrap();
        let wrap: [u8; 16] = shared.try_into().unwrap();
        let mut plaintext = response[8..136].to_vec();
        let aes = aes::Aes128::new((&wrap).into());
        for block in plaintext.as_chunks_mut::<16>().0 {
            aes.decrypt_block(block.into());
        }
        assert_eq!(
            plaintext[..64].split(|byte| *byte == 0).next().unwrap(),
            b"fixture"
        );
        assert_eq!(
            plaintext[64..].split(|byte| *byte == 0).next().unwrap(),
            b"FixtureOnly"
        );
        socket.write_all(&[0; 8]).unwrap();
        let mut init = [0];
        socket.read_exact(&mut init).unwrap();
        assert_eq!(init, [0xc1]);
        let mut info = Vec::new();
        info.extend_from_slice(&64_u16.to_be_bytes());
        info.extend_from_slice(&48_u16.to_be_bytes());
        info.extend_from_slice(&crate::protocol::PIXEL_FORMAT);
        let name = "HEVC \u{2019} fixture";
        let mut extended_name = vec![0; 22];
        extended_name[5..11].copy_from_slice(&[0x02, 0x80, 0xff, 0x81, 0x7f, 0xfe]);
        if test_files {
            extended_name[7] |= 0x02; // drag-out
            extended_name[9] |= 0x02; // upload destination
            extended_name[10] |= 0xa0; // drag archive and file stream
        }
        extended_name.extend_from_slice(name.as_bytes());
        info.extend_from_slice(&(extended_name.len() as u32).to_be_bytes());
        info.extend_from_slice(&extended_name);
        socket.write_all(&info).unwrap();
        let mut prelude = [0; 78];
        socket.read_exact(&mut prelude).unwrap();
        assert_eq!(&prelude[..4], &[0x21, 0, 0, 62]);
        assert_eq!(prelude[38] & 0xa0, 0xa0);
        let mut encodings = [0; 4];
        socket.read_exact(&mut encodings).unwrap();
        let mut methods =
            vec![0; usize::from(u16::from_be_bytes([encodings[2], encodings[3]])) * 4];
        socket.read_exact(&mut methods).unwrap();
        let mut rekey = [0; 36];
        rekey[3] = 1;
        rekey[4..20].fill(21);
        rekey[20..36].fill(31);
        for block in rekey[4..].as_chunks_mut::<16>().0 {
            aes.encrypt_block(block.into());
        }
        let mut record = vec![0, 0, 0, 1];
        record.extend_from_slice(&[0; 8]);
        record.extend_from_slice(&1103_i32.to_be_bytes());
        record.extend_from_slice(&rekey);
        socket.write_all(&record).unwrap();
        let mut cipher = Records::new(&wrap, &rekey).unwrap();
        let mut toggle = [0; 8];
        socket.read_exact(&mut toggle).unwrap();
        assert_eq!(toggle, [0x12, 0, 0, 2, 0, 1, 0, 0]);
        assert_eq!(read_record(&mut socket, &mut cipher)[0], 2);
        let offer = read_record(&mut socket, &mut cipher);
        assert_eq!(offer[0], 0x1c);
        let audio_key: [u8; 46] = offer[0x52..0x80].try_into().unwrap();
        let audio_length = usize::from(u16::from_be_bytes([offer[10], offer[11]]));
        let video_offset = 0x80 + audio_length;
        let media_key: [u8; 46] = offer[video_offset + 46..video_offset + 92]
            .try_into()
            .unwrap();
        socket
            .write_all(&cipher.encrypt(&media_answer()).unwrap())
            .unwrap();
        let payloads = media_payloads();
        let mut encryption = SrtpSender::new(&media_key, 0x1234);
        for (index, payload) in payloads.iter().enumerate() {
            let wire = encryption
                .packet(payload, 123456, 100, index + 1 == payloads.len())
                .unwrap();
            video_socket.send_to(&wire, (peer.ip(), port + 1)).unwrap();
        }
        let mut audio_sender = SrtpSender::new(&audio_key, 0x5678);
        let mut audio = &include_bytes!("../../tests/data/apple-aac-eld-stereo.aaceld")[..];
        let mut timestamp = 0u32;
        while !audio.is_empty() {
            let size = usize::from(u16::from_be_bytes([audio[0], audio[1]]));
            let wire = audio_sender
                .packet(&audio[2..size + 2], timestamp, 101, false)
                .unwrap();
            control_socket.send_to(&wire, (peer.ip(), port)).unwrap();
            audio = &audio[size + 2..];
            timestamp += 900;
        }
        let mut pointer = false;
        let mut key = false;
        let mut wheel = Vec::new();
        let mut clipboard_sent = false;
        while !(pointer && key && wheel.len() == 10 && clipboard_sent) {
            let message = read_record(&mut socket, &mut cipher);
            match message.first() {
                Some(0x15) if message.get(3) == Some(&1) => {
                    assert_eq!(message, super::pasteboard::monitor(true));
                    let change = cipher.encrypt(&[0x14, 0, 0, 4, 0, 1, 0, 2]).unwrap();
                    socket.write_all(&change).unwrap();
                }
                Some(0x0b) => {
                    assert_eq!(message, super::pasteboard::FETCH);
                    let pasteboard = super::pasteboard::send_content(&clipboard_fixture(
                        "https://example.test/mac?label=東京",
                    ))
                    .unwrap();
                    for part in pasteboard.chunks(60_000) {
                        socket.write_all(&cipher.encrypt(part).unwrap()).unwrap();
                    }
                }
                Some(0x1f) => {
                    let mut pasteboard = super::pasteboard::Incoming::default();
                    assert!(pasteboard.push(&message, true).is_none());
                    assert!(pasteboard.in_progress());
                    let content = loop {
                        if let Some(content) =
                            pasteboard.push(&read_record(&mut socket, &mut cipher), true)
                        {
                            break content;
                        }
                        assert!(pasteboard.in_progress());
                    };
                    assert_eq!(
                        &*content.text.unwrap(),
                        "https://example.test/windows?label=Café"
                    );
                    assert_eq!(&*content.png.unwrap(), clipboard_png());
                    assert_eq!(&*content.rtf.unwrap(), CLIP_RTF);
                    clipboard_sent = true;
                }
                Some(0x10) => {
                    assert_eq!(message.len(), 18);
                    let mut block: [u8; 16] = message[2..].try_into().unwrap();
                    aes::Aes128::new((&[21; 16]).into()).decrypt_block((&mut block).into());
                    assert_eq!(block[10], 0xff);
                    assert_eq!(&block[12..], &[0, 32, 0, 24]);
                    if pointer {
                        wheel.push(block[11]);
                    } else {
                        assert_eq!(block[11], 2);
                        pointer = true;
                    }
                }
                Some(4) => {
                    assert_eq!(message, [4, 0, 0, 0, 0, 0, 0xff, 0xeb]);
                    key = true;
                }
                _ => (),
            }
        }
        assert_eq!(wheel, [10, 2, 10, 2, 10, 2, 34, 2, 34, 2]);
        video_socket.set_nonblocking(true).unwrap();
        let mut keepalive = [0; 4];
        loop {
            match video_socket.recv_from(&mut keepalive) {
                Ok(_) => (),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("Cannot drain startup video keepalives: {error}"),
            }
        }
        video_socket.set_nonblocking(false).unwrap();
        video_socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        for _ in 0..2 {
            let (length, sender) = video_socket.recv_from(&mut keepalive).unwrap();
            assert_eq!(sender, std::net::SocketAddr::new(peer.ip(), port + 1));
            assert_eq!(&keepalive[..length], &[0]);
        }
        observed.send(()).unwrap();
        if test_files {
            exchange_files(&mut socket, &mut cipher);
        }
        if shutdown_requested
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
        {
            return;
        }
        let mut tail = [0];
        let _ = socket.read(&mut tail);
    });
    let (events, receiver) = mpsc::channel();
    let frames = Arc::new(Mutex::new(None));
    let session = Session::start(
        Request {
            profile: Profile {
                id: Uuid::new_v4(),
                name: "HEVC test".into(),
                host: "127.0.0.2".into(),
                port,
                authentication: AuthMode::MacLogin,
                has_saved_credentials: false,
            },
            credentials: CredentialSource::Manual(Credentials::new(
                "fixture".into(),
                "FixtureOnly".into(),
            )),
            streaming: StreamSettings {
                encoding: Encoding::Hevc30,
                hevc_bitrate_bps: 125_500_000,
                ..Default::default()
            },
            audio: crate::audio::Settings {
                muted: true,
                ..Default::default()
            },
            remember: false,
            window: 0,
            generation: 1,
            audit: audit.audit().scope(json!({"test.fixture":"hevc"})),
            clipboard: true,
        },
        events,
        frames.clone(),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut cursor_seen = false;
    let mut retries = Vec::new();
    loop {
        match receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .1
        {
            Event::Retrying { attempt, delay } if !delay.is_zero() => {
                retries.push((attempt, delay));
            }
            Event::Cursor {
                update: super::cursor::Update::Image(cursor),
                point_scale,
            } => {
                assert_eq!(cursor.rgba, [1, 2, 3, 255]);
                assert_eq!(point_scale, 2.0);
                cursor_seen = true;
            }
            Event::Connected {
                server_name,
                credentials_saved,
                ..
            } => {
                assert_eq!(server_name, "HEVC \u{2019} fixture");
                assert!(!credentials_saved);
                break;
            }
            Event::Error(error) => panic!("HEVC fixture failed: {error}"),
            _ => (),
        }
    }
    assert!(
        cursor_seen,
        "The initial cursor must survive negotiation and reach the UI event queue"
    );
    assert_eq!(
        retries,
        (0..startup_failures)
            .map(|retry| (retry + 2, Duration::from_secs(1 << retry)))
            .collect::<Vec<_>>(),
    );
    let frame = loop {
        if let Some(frame) = frames.lock().unwrap().clone() {
            break frame;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!((frame.size.width, frame.size.height), (64, 48));
    assert_eq!(&frame.rgba[..4], &[0, 42, 0, 255]);
    assert_eq!(
        session
            .counters
            .encoding
            .load(std::sync::atomic::Ordering::Relaxed),
        super::COUNTER_ENCODING
    );
    assert!(session.clipboard_utf8());
    let clipboard = loop {
        if let Some(text) = session.take_clipboard().unwrap() {
            break text;
        }
        assert!(
            Instant::now() < deadline,
            "The encrypted Mac clipboard was not delivered"
        );
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        &*clipboard.text.unwrap(),
        "https://example.test/mac?label=東京"
    );
    assert_eq!(&*clipboard.png.unwrap(), clipboard_png());
    assert_eq!(&*clipboard.rtf.unwrap(), CLIP_RTF);
    session
        .send_clipboard_content(clipboard_fixture("https://example.test/windows?label=Café"))
        .unwrap();
    let live_settings = StreamSettings {
        encoding: Encoding::Hevc30,
        hevc_bitrate_bps: 125_500_000,
        max_fps: 20,
        ..Default::default()
    };
    assert!(!session.requires_reconnect(live_settings));
    session.send(Command::Configure(live_settings)).unwrap();
    let changed_bitrate = StreamSettings {
        hevc_bitrate_bps: 125_500_001,
        ..live_settings
    };
    assert!(session.requires_reconnect(changed_bitrate));
    assert!(session.send(Command::Configure(changed_bitrate)).is_err());
    assert!(
        session
            .send(Command::Configure(StreamSettings {
                encoding: Encoding::Auto,
                ..Default::default()
            }))
            .is_err()
    );
    session
        .send(Command::Pointer {
            x: 32,
            y: 24,
            buttons: 4,
        })
        .unwrap();
    session
        .send(Command::Scroll {
            x: 32,
            y: 24,
            buttons: 4,
            steps: crate::input::ScrollSteps::new(2, 3).unwrap(),
        })
        .unwrap();
    session
        .send(Command::Key {
            keysym: 0xffeb,
            down: false,
        })
        .unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!session.is_closed());
    if test_files {
        let upload = directory.path().join("Résumé test.txt");
        std::fs::write(&upload, DROP_FILE).unwrap();
        session.drop_file(upload, 32, 24).unwrap();
        wait_for_file_status(&receiver, "File sent to the Mac.");
        let download = directory.path().join("Downloads");
        std::fs::create_dir(&download).unwrap();
        std::fs::write(download.join("Mac.txt"), "existing").unwrap();
        session
            .send(Command::Pointer {
                x: 32,
                y: 24,
                buttons: 1,
            })
            .unwrap();
        let drag_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(
                receiver
                    .recv_timeout(drag_deadline.saturating_duration_since(Instant::now()))
                    .unwrap()
                    .1,
                Event::RemoteFileDrag(Some(_))
            ) {
                break;
            }
        }
        session.request_file(download.clone()).unwrap();
        session
            .send(Command::Pointer {
                x: 32,
                y: 24,
                buttons: 0,
            })
            .unwrap();
        wait_for_file_status(&receiver, "Saved Mac (1).txt in Windows Downloads.");
        assert_eq!(
            std::fs::read(download.join("Mac (1).txt")).unwrap(),
            FETCH_FILE
        );
        assert_eq!(
            std::fs::read(download.join("Mac.txt")).unwrap(),
            b"existing"
        );
        session
            .send(Command::Pointer {
                x: 32,
                y: 24,
                buttons: 1,
            })
            .unwrap();
        let drag_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Event::RemoteFileDrag(Some(name)) = receiver
                .recv_timeout(drag_deadline.saturating_duration_since(Instant::now()))
                .unwrap()
                .1
            {
                assert_eq!(name, "Mac.txt");
                break;
            }
        }
        let (export, file) = crate::drag_out::ExportRequest::new("Mac.txt".into());
        export
            .request_signal()
            .store(true, std::sync::atomic::Ordering::Release);
        session.export_drag(export, 32, 24).unwrap();
        let staged = file.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(std::fs::read(staged.path()).unwrap(), FETCH_FILE);
        wait_for_file_status(&receiver, "File ready for Explorer.");
        assert_eq!(std::fs::read_dir(download).unwrap().count(), 2);
    }
    let audio_deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(audit.audit().path())
        .unwrap()
        .contains("media.audio.first_frame")
    {
        assert!(
            Instant::now() < audio_deadline,
            "Encrypted native Apple audio did not decode"
        );
        thread::sleep(Duration::from_millis(5));
    }
    shutdown.send(drop_connection).unwrap();
    if drop_connection {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut failure_reported = false;
        loop {
            match receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
                .1
            {
                Event::Error(_) => failure_reported = true,
                Event::Disconnected { reconnect } => {
                    assert!(reconnect);
                    assert!(failure_reported);
                    assert!(session.is_closed());
                    break;
                }
                _ => (),
            }
        }
    }
    session.finish().unwrap();
    if !drop_connection {
        assert!(
            receiver
                .try_iter()
                .any(|(_, event)| { matches!(event, Event::Disconnected { reconnect: false }) })
        );
    }
    server.join().unwrap();
    audit.shutdown().unwrap();
    let log = std::fs::read_to_string(audit.audit().path()).unwrap();
    let retry_records = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|record| record["event_name"] == "session.connection.retry.scheduled")
        .count();
    assert_eq!(retry_records, startup_failures);
    assert!(log.contains("media.hevc.first_frame"));
    assert!(log.contains("media.audio.first_frame"));
    assert!(log.contains("clipboard.received"));
    assert!(log.contains("clipboard.sent"));
    assert!(!log.contains("example.test"));
    assert!(!log.contains("Styled clipboard fixture"));
    assert!(log.contains("media.audio.codec.process.closed"));
    assert!(!log.contains("FixtureOnly"));
    crate::audit::verify(&[audit.audit().path()]).unwrap();
}

fn wait_for_file_status(receiver: &mpsc::Receiver<(u64, Event)>, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .1
        {
            Event::FileTransfer(status) if status == expected => return,
            Event::FileTransfer(status)
                if !(status.starts_with("Waiting")
                    || status.starts_with("Sending")
                    || status.starts_with("Receiving")) =>
            {
                panic!("Unexpected file transfer result: {status}")
            }
            Event::Error(error) => panic!("File transfer disconnected the fixture: {error}"),
            _ => {}
        }
    }
}

fn exchange_files(socket: &mut std::net::TcpStream, cipher: &mut Records) {
    use flate2::{Compression, write::ZlibEncoder};

    fn message(socket: &mut std::net::TcpStream, cipher: &mut Records, kind: u8) -> Vec<u8> {
        loop {
            let data = read_record(socket, cipher);
            if data[0] == kind {
                return data;
            }
        }
    }

    fn file_packet(command: u16, id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut data = vec![0x22, 0];
        data.extend_from_slice(&(8 + body.len() as u32).to_be_bytes());
        data.extend_from_slice(&[0, 1]);
        data.extend_from_slice(&command.to_be_bytes());
        data.extend_from_slice(id);
        data.extend_from_slice(body);
        data
    }

    let offer = message(socket, cipher, 0x20);
    let upload_id = &offer[4..8];
    for mask in [1, 0] {
        let data = read_record(socket, cipher);
        assert_eq!(data[0], 0x10);
        let mut block: [u8; 16] = data[2..].try_into().unwrap();
        aes::Aes128::new((&[21; 16]).into()).decrypt_block((&mut block).into());
        assert_eq!(&block[11..], &[mask, 0, 32, 0, 24]);
    }
    let path = b"/Users/fixture/Desktop";
    let mut destination = vec![0x1e, 0, 0, 0];
    destination.extend_from_slice(upload_id);
    destination.extend_from_slice(&(path.len() as u32).to_be_bytes());
    destination.extend_from_slice(path);
    for bytes in [&destination[..13], &destination[13..]] {
        socket.write_all(&cipher.encrypt(bytes).unwrap()).unwrap();
    }
    for command in [2, 0x64, 0x65, 0x66, 0x68] {
        let packet = message(socket, cipher, 0x22);
        assert_eq!(&packet[10..14], upload_id);
        assert_eq!(
            u16::from_be_bytes(packet[8..10].try_into().unwrap()),
            command
        );
        match command {
            2 => assert_eq!(&packet[24..packet.len() - 1], path),
            0x65 => assert_eq!(&packet[118..packet.len() - 1], "Résumé test.txt".as_bytes()),
            0x66 => assert_eq!(&packet[18..], DROP_FILE),
            _ => {}
        }
    }
    let completion = file_packet(0xc8, upload_id, &[0; 4]);
    socket
        .write_all(&cipher.encrypt(&completion).unwrap())
        .unwrap();

    message(socket, cipher, 0x10);
    let announcement = super::file_transfer::drag_offer(41, "Mac.txt").unwrap();
    socket
        .write_all(&cipher.encrypt(&announcement).unwrap())
        .unwrap();
    let request = message(socket, cipher, 0x0e);
    assert_eq!(request.len(), 8);
    assert_eq!(read_record(socket, cipher)[0], 0x10);
    let offer = super::file_transfer::drag_offer(42, "Mac.txt").unwrap();
    for bytes in [&offer[..23], &offer[23..]] {
        socket.write_all(&cipher.encrypt(bytes).unwrap()).unwrap();
    }
    reply_to_download(socket, cipher);
    message(socket, cipher, 0x10);
    socket
        .write_all(&cipher.encrypt(&announcement).unwrap())
        .unwrap();
    assert_eq!(message(socket, cipher, 0x0e).len(), 8);
    let released = message(socket, cipher, 0x10);
    let mut block: [u8; 16] = released[2..].try_into().unwrap();
    aes::Aes128::new((&[21; 16]).into()).decrypt_block((&mut block).into());
    assert_eq!(&block[11..], &[0, 0, 32, 0, 24]);
    let unrelated_offer = super::file_transfer::drag_offer(43, "Other.txt").unwrap();
    socket
        .write_all(&cipher.encrypt(&unrelated_offer).unwrap())
        .unwrap();
    socket.write_all(&cipher.encrypt(&offer).unwrap()).unwrap();
    reply_to_download(socket, cipher);

    fn reply_to_download(socket: &mut std::net::TcpStream, cipher: &mut Records) {
        let download = message(socket, cipher, 0x22);
        assert_eq!(&download[8..10], &[0, 1]);
        assert_eq!(&download[24..], b"/tmp/Mac.txt\0");
        let id = &download[10..14];
        let mut item = vec![0; 104];
        item[0] = 1;
        item[42..50].copy_from_slice(&(FETCH_FILE.len() as u64).to_be_bytes());
        item[100..102].copy_from_slice(&7_u16.to_be_bytes());
        item.extend_from_slice(b"Mac.txt\0");
        let mut response = file_packet(0x65, id, &item);
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(FETCH_FILE).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut contents = vec![0; 2];
        contents.extend_from_slice(&(FETCH_FILE.len() as u32).to_be_bytes());
        contents.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
        contents.extend_from_slice(&compressed);
        response.extend(file_packet(0x67, id, &contents));
        response.extend(file_packet(0x68, id, &[0; 4]));
        socket
            .write_all(&cipher.encrypt(&response).unwrap())
            .unwrap();
    }
}

#[test]
fn static_desktop_metadata_never_arms_the_picture_watchdog() {
    let now = Instant::now();
    let mut watchdog = super::VideoWatchdog::default();
    for tick in 0..=240 {
        let at = now + Duration::from_millis(tick * 500);
        watchdog.packet(at);
        assert_eq!(watchdog.action(at), super::VideoAction::Wait);
    }
    assert_eq!(
        watchdog.action(now + Duration::from_secs(3600)),
        super::VideoAction::Wait
    );
}

#[test]
fn video_resuming_after_a_long_idle_gets_a_full_recovery_window() {
    let now = Instant::now();
    let mut watchdog = super::VideoWatchdog::default();
    watchdog.packet(now);
    watchdog.expect_picture(now);
    watchdog.decoded();
    let resumed = now + Duration::from_secs(3600);
    for tick in 0..=62 {
        let at = resumed + Duration::from_millis(tick * 500);
        watchdog.packet(at);
        watchdog.expect_picture(at);
        let expected = match tick {
            0..=20 => super::VideoAction::Wait,
            21..=60 => super::VideoAction::Recover,
            _ => super::VideoAction::Reconnect,
        };
        assert_eq!(watchdog.action(at), expected, "tick {tick}");
    }
    watchdog.decoded();
    assert_eq!(
        watchdog.action(resumed + Duration::from_secs(31)),
        super::VideoAction::Wait
    );
}

#[test]
fn a_quiet_encoder_suspends_recovery_and_resuming_video_restarts_its_grace_period() {
    let now = Instant::now();
    let mut watchdog = super::VideoWatchdog::default();
    watchdog.packet(now);
    watchdog.expect_picture(now);
    for tick in 1..=22 {
        watchdog.packet(now + Duration::from_millis(tick * 500));
    }
    assert_eq!(
        watchdog.action(now + Duration::from_secs(11)),
        super::VideoAction::Recover
    );
    assert_eq!(
        watchdog.action(now + Duration::from_secs(12)),
        super::VideoAction::Wait
    );
    let resumed = now + Duration::from_secs(3600);
    watchdog.packet(resumed);
    assert_eq!(watchdog.action(resumed), super::VideoAction::Wait);
}

// Apple pasteboard framing adapted from iShareScreen (AGPL-3.0-or-later).
use std::io::Cursor;

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use zeroize::Zeroizing;

use crate::{
    clipboard::{self, Content},
    error::{Error, Result},
};

pub(super) const SEND: u8 = 0x1f;
const HEADER: usize = 16;
const MAX_ARCHIVE: usize = 32 * 1024 * 1024;
const MAX_SEND: usize = 7 * 1024 * 1024;
const UTF8: &[u8] = b"public.utf8-plain-text";
const PNG: &[u8] = b"public.png";
const RTF: &[u8] = b"public.rtf";

pub(super) fn monitor(enabled: bool) -> [u8; 8] {
    [0x15, 0, 0, if enabled { 1 } else { 2 }, 0, 0, 0, 0]
}

pub(super) const FETCH: [u8; 8] = [0x0b, 0, 0, 0, 0, 0, 0, 0];

pub(super) fn send_content(content: &Content) -> Result<Zeroizing<Vec<u8>>> {
    content.validate()?;
    let text = content
        .text
        .as_ref()
        .map(|text| Zeroizing::new(clipboard::normalize(text)));
    let flavors = [
        (PNG, content.png.as_ref().map(|bytes| bytes.as_slice())),
        (RTF, content.rtf.as_ref().map(|bytes| bytes.as_slice())),
        (UTF8, text.as_ref().map(|text| text.as_bytes())),
    ];
    let mut archive = Zeroizing::new(Vec::with_capacity(
        4 + flavors
            .iter()
            .filter_map(|(uti, payload)| payload.map(|bytes| 16 + uti.len() + bytes.len()))
            .sum::<usize>(),
    ));
    archive.extend_from_slice(
        &(flavors
            .iter()
            .filter(|(_, payload)| payload.is_some())
            .count() as u32)
            .to_be_bytes(),
    );
    for (uti, payload) in flavors
        .into_iter()
        .filter_map(|(uti, payload)| payload.map(|bytes| (uti, bytes)))
    {
        archive.extend_from_slice(&(uti.len() as u32).to_be_bytes());
        archive.extend_from_slice(uti);
        archive.extend_from_slice(&[0; 8]); // Flavor flags and alias count.
        archive.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        archive.extend_from_slice(payload);
    }
    let uncompressed = archive.len();
    let mut wire = Zeroizing::new(Vec::with_capacity(
        HEADER + uncompressed + uncompressed / 16 + 256,
    ));
    wire.resize(HEADER, 0);
    let mut encoder = Compress::new(Compression::fast(), true);
    encoder
        .compress_vec(&archive, &mut wire, FlushCompress::Sync)
        .map_err(|_| Error::Clipboard("Could not encode the Mac clipboard message".into()))?;
    if encoder.total_in() != uncompressed as u64 || !wire.ends_with(&[0, 0, 255, 255]) {
        return Err(Error::Clipboard(
            "Could not finish the Mac clipboard message".into(),
        ));
    }
    let compressed = (wire.len() - HEADER) as u32;
    if compressed as usize > MAX_SEND {
        return Err(Error::Clipboard(
            "The compressed clipboard exceeds the Mac's 7 MiB send limit".into(),
        ));
    }
    wire[0] = SEND;
    wire[8..12].copy_from_slice(&(uncompressed as u32).to_be_bytes());
    wire[12..HEADER].copy_from_slice(&compressed.to_be_bytes());
    Ok(wire)
}

#[cfg(test)]
pub(super) fn send_text(text: &str) -> Result<Zeroizing<Vec<u8>>> {
    send_content(&Content::text(Zeroizing::new(text.to_owned())))
}

#[derive(Default)]
pub(super) struct Incoming {
    remaining: usize,
    archive: Option<Zeroizing<Vec<u8>>>,
    expanded: usize,
}

impl Incoming {
    pub fn discard(&mut self) {
        self.archive = None;
    }

    pub fn in_progress(&self) -> bool {
        self.remaining != 0
    }

    pub fn push(&mut self, body: &[u8], enabled: bool) -> Option<Content> {
        let payload = if self.in_progress() {
            body
        } else {
            let header = body.get(..HEADER)?;
            self.remaining = u32::from_be_bytes(header[12..16].try_into().ok()?) as usize;
            self.expanded = u32::from_be_bytes(header[8..12].try_into().ok()?) as usize;
            self.archive = (enabled
                && header[2] == 0
                && self.expanded <= MAX_ARCHIVE
                && self.remaining <= MAX_ARCHIVE)
                .then(|| Zeroizing::new(Vec::new()));
            &body[HEADER..]
        };
        if payload.len() > self.remaining {
            *self = Self::default();
            return None;
        }
        if let Some(archive) = &mut self.archive {
            archive.extend_from_slice(payload);
        }
        self.remaining -= payload.len();
        if self.remaining != 0 {
            return None;
        }
        decode(&self.archive.take()?, self.expanded)
    }
}

fn decode(compressed: &[u8], expanded: usize) -> Option<Content> {
    if expanded == 0 || expanded > MAX_ARCHIVE {
        return None;
    }
    let mut archive = Zeroizing::new(vec![0; expanded + 1]);
    let mut decoder = Decompress::new(true);
    let status = decoder
        .decompress(compressed, &mut archive, FlushDecompress::Sync)
        .ok()?;
    if decoder.total_out() != expanded as u64
        || decoder.total_in() != compressed.len() as u64
        || (status != Status::StreamEnd && !compressed.ends_with(&[0, 0, 255, 255]))
    {
        return None;
    }
    unpack(&archive[..expanded])
}

fn integer(reader: &mut Cursor<&[u8]>) -> Option<usize> {
    let offset = reader.position() as usize;
    let length = u32::from_be_bytes(reader.get_ref().get(offset..offset + 4)?.try_into().ok()?);
    reader.set_position((offset + 4) as u64);
    Some(length as usize)
}

fn bytes<'a>(reader: &mut Cursor<&'a [u8]>) -> Option<&'a [u8]> {
    let length = integer(reader)?;
    let start = reader.position() as usize;
    let end = start.checked_add(length)?;
    let value = reader.get_ref().get(start..end)?;
    reader.set_position(end as u64);
    Some(value)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Flavor {
    Utf8,
    Utf16,
    Url,
    Png,
    Tiff,
    Rtf,
}

fn flavor(uti: &[u8]) -> Option<Flavor> {
    Some(match uti {
        UTF8
        | b"public.plain-text"
        | b"public.text"
        | b"NSStringPboardType"
        | b"text/plain"
        | b"text/plain;charset=utf-8" => Flavor::Utf8,
        b"public.utf16-plain-text" | b"public.utf16-external-plain-text" => Flavor::Utf16,
        b"public.url" => Flavor::Url,
        PNG | b"image/png" | b"Apple PNG pasteboard type" => Flavor::Png,
        b"public.tiff" | b"image/tiff" | b"NeXT TIFF v4.0 pasteboard type" => Flavor::Tiff,
        RTF | b"text/rtf" | b"application/rtf" | b"NeXT Rich Text Format v1.0 pasteboard type" => {
            Flavor::Rtf
        }
        _ => return None,
    })
}

fn unpack(archive: &[u8]) -> Option<Content> {
    let mut reader = Cursor::new(archive);
    while (reader.position() as usize) < archive.len() {
        let item = read_item(&mut reader)?;
        if !item.is_empty() {
            return Some(item);
        }
    }
    None
}

fn read_item(reader: &mut Cursor<&[u8]>) -> Option<Content> {
    let count = integer(reader)?;
    if count > 4096 {
        return None;
    }
    let mut content = Content::default();
    let mut text_flavor = None;
    let mut tiff = None;
    for _ in 0..count {
        let mut kind = flavor(bytes(reader)?);
        integer(reader)?; // Flavor flags.
        let aliases = integer(reader)?;
        if aliases > 4096 {
            return None;
        }
        for _ in 0..aliases {
            bytes(reader)?;
            let alias = bytes(reader)?;
            if kind.is_none() {
                kind = flavor(alias);
            }
        }
        let data = bytes(reader)?;
        if data.is_empty() {
            continue;
        }
        match kind {
            Some(Flavor::Png) if content.png.is_none() => {
                content.png = clipboard::png_bytes(data).map(|png| Zeroizing::new(png.to_vec()));
            }
            Some(Flavor::Tiff) if tiff.is_none() => tiff = Some(data),
            Some(Flavor::Rtf) if content.rtf.is_none() && clipboard::valid_rtf(data) => {
                content.rtf = Some(Zeroizing::new(data.to_vec()));
            }
            Some(kind @ (Flavor::Utf8 | Flavor::Utf16 | Flavor::Url))
                if text_flavor != Some(Flavor::Utf8)
                    && (text_flavor.is_none() || kind == Flavor::Utf8) =>
            {
                if let Some(text) = decode_text(kind, data) {
                    content.text = Some(text);
                    text_flavor = Some(kind);
                }
            }
            _ => (),
        }
    }
    if content.png.is_none() {
        content.png = tiff.and_then(clipboard::tiff_to_png);
    }
    Some(content)
}

fn decode_text(kind: Flavor, data: &[u8]) -> Option<Zeroizing<String>> {
    if data.len() > clipboard::MAX_TEXT {
        return None;
    }
    let text = if kind == Flavor::Utf16 {
        utf16_text(data)?
    } else {
        let text = std::str::from_utf8(data).ok()?;
        if kind == Flavor::Url
            && !url::Url::parse(text).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
        {
            return None;
        }
        Zeroizing::new(clipboard::normalize(text))
    };
    clipboard::validate(&text, true).ok()?;
    Some(text)
}

fn utf16_text(data: &[u8]) -> Option<Zeroizing<String>> {
    let (data, little_endian) = if let Some(remainder) = data.strip_prefix(&[0xff, 0xfe]) {
        (remainder, true)
    } else {
        (data.strip_prefix(&[0xfe, 0xff]).unwrap_or(data), false)
    };
    let (units, remainder) = data.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let units = Zeroizing::new(
        units
            .iter()
            .map(|unit| {
                if little_endian {
                    u16::from_le_bytes(*unit)
                } else {
                    u16::from_be_bytes(*unit)
                }
            })
            .collect::<Vec<_>>(),
    );
    let text = Zeroizing::new(String::from_utf16(&units).ok()?);
    Some(Zeroizing::new(clipboard::normalize(&text)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_transfer_is_consumed_without_delivering_text() {
        let sample = send_text("https://example.test/?label=日本語").unwrap();
        let mut receiver = Incoming::default();
        assert!(receiver.push(&sample[..22], true).is_none());
        assert!(receiver.in_progress());
        receiver.discard();
        assert!(receiver.push(&sample[22..], false).is_none());
        assert!(!receiver.in_progress());
        assert!(receiver.push(&sample, false).is_none());
        assert_eq!(
            &*receiver.push(&sample, true).unwrap().text.unwrap(),
            "https://example.test/?label=日本語"
        );
    }

    #[test]
    fn archive_reads_web_urls_and_rejects_file_urls() {
        for (value, accepted) in [
            ("https://example.test/path?q=abc", true),
            ("file:///private/notes.txt", false),
        ] {
            let mut archive = vec![0, 0, 0, 1, 0, 0, 0, 10];
            archive.extend_from_slice(b"public.url");
            archive.extend_from_slice(&[0; 8]);
            archive.extend_from_slice(&(value.len() as u32).to_be_bytes());
            archive.extend_from_slice(value.as_bytes());
            assert_eq!(
                unpack(&archive)
                    .and_then(|content| content.text)
                    .as_deref()
                    .map(String::as_str),
                accepted.then_some(value)
            );
        }
    }

    #[test]
    fn mismatched_archive_length_does_not_release_clipboard_data() {
        let mut sample = send_text("text").unwrap();
        sample[11] += 1;
        assert!(Incoming::default().push(&sample, true).is_none());
    }
}

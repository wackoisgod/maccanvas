use windows::Win32::{
    Foundation::{ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, SetLastError},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
            IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
    },
    UI::WindowsAndMessaging::GetForegroundWindow,
};
use windows::core::{PCWSTR, w};
use zeroize::Zeroizing;

use super::{Content, MAX_PNG, MAX_RTF, MAX_TEXT, picture, valid_rtf};
use crate::error::{Error, Result};

const UNICODE_TEXT: u32 = 13;
const DIB: u32 = 8;
const DIB_V5: u32 = 17;

fn registered(name: PCWSTR) -> Result<u32> {
    let format = unsafe { RegisterClipboardFormatW(name) };
    if format == 0 {
        return Err(Error::Clipboard(
            windows::core::Error::from_thread().to_string(),
        ));
    }
    Ok(format)
}

struct Clipboard(bool);

impl Clipboard {
    fn open(owner: isize) -> Result<Self> {
        unsafe { OpenClipboard(Some(HWND(owner as *mut std::ffi::c_void))) }.map_err(|error| {
            Error::Clipboard(format!("Windows clipboard is busy or unavailable: {error}"))
        })?;
        Ok(Self(true))
    }

    fn close(&mut self) -> Result<()> {
        unsafe { CloseClipboard() }.map_err(|error| Error::Clipboard(error.to_string()))?;
        self.0 = false;
        Ok(())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        if self.0
            && let Err(error) = unsafe { CloseClipboard() }
        {
            eprintln!("MacCanvas clipboard close failed: {error}");
        }
    }
}

fn unlock(handle: HGLOBAL) -> Result<()> {
    unsafe {
        SetLastError(ERROR_SUCCESS);
    }
    let result = unsafe { GlobalUnlock(handle) };
    match result {
        Ok(()) => Ok(()),
        Err(_) if unsafe { GetLastError() } == ERROR_SUCCESS => Ok(()),
        Err(error) => Err(Error::Clipboard(error.to_string())),
    }
}

pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn foreground(owner: isize) -> bool {
    unsafe { GetForegroundWindow().0 as isize == owner }
}

pub fn read(owner: isize) -> Result<Option<Zeroizing<String>>> {
    Ok(read_snapshot(owner)?.map(|(_, text)| text))
}

pub fn read_snapshot(owner: isize) -> Result<Option<(u32, Zeroizing<String>)>> {
    let mut clipboard = Clipboard::open(owner)?;
    let text = read_open_text()?;
    let sequence = sequence();
    clipboard.close()?;
    Ok(text.map(|value| (sequence, value)))
}

fn read_open_data(format: u32, limit: usize) -> Result<Option<Zeroizing<Vec<u8>>>> {
    if unsafe { IsClipboardFormatAvailable(format) }.is_err() {
        return Ok(None);
    }
    let handle =
        unsafe { GetClipboardData(format) }.map_err(|error| Error::Clipboard(error.to_string()))?;
    let global = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(global) };
    if size == 0 || size > limit {
        return Ok(None);
    }
    let pointer = unsafe { GlobalLock(global) };
    if pointer.is_null() {
        return Err(Error::Clipboard(
            "Windows could not lock clipboard data".into(),
        ));
    }
    let bytes =
        Zeroizing::new(unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), size) }.to_vec());
    unlock(global)?;
    Ok(Some(bytes))
}

fn read_open_text() -> Result<Option<Zeroizing<String>>> {
    let Some(data) = read_open_data(UNICODE_TEXT, (MAX_TEXT * 2 + 1) * 2)? else {
        return Ok(None);
    };
    let (pairs, extra) = data.as_chunks::<2>();
    if !extra.is_empty() {
        return Err(Error::Clipboard(
            "Windows clipboard text is malformed".into(),
        ));
    }
    let units = Zeroizing::new(
        pairs
            .iter()
            .map(|bytes| u16::from_le_bytes(*bytes))
            .take_while(|&value| value != 0)
            .collect::<Vec<_>>(),
    );
    if units.len() == pairs.len() {
        return Err(Error::Clipboard(
            "Windows clipboard text has no terminator".into(),
        ));
    }
    let value = Zeroizing::new(
        String::from_utf16(&units)
            .map_err(|_| Error::Clipboard("Windows clipboard contains invalid UTF-16".into()))?,
    );
    let text = Zeroizing::new(super::normalize(&value));
    super::validate(&text, true)?;
    Ok(Some(text))
}

pub fn read_content(owner: isize) -> Result<Option<(u32, Content)>> {
    let png_format = registered(w!("PNG"))?;
    let rtf_format = registered(w!("Rich Text Format"))?;
    let mut clipboard = Clipboard::open(owner)?;
    let text = read_open_text()?;
    let mut png = read_open_data(png_format, MAX_PNG + 256)?;
    if let Some(bytes) = &mut png {
        if let Some(length) = picture::png_bytes(bytes).map(<[u8]>::len) {
            bytes.truncate(length);
        } else {
            png = None;
        }
    }
    let mut rtf = read_open_data(rtf_format, MAX_RTF + 256)?;
    if let Some(bytes) = &mut rtf {
        if let Some(end) = bytes.iter().position(|&byte| byte == 0) {
            bytes.truncate(end);
        }
        if !valid_rtf(bytes) {
            rtf = None;
        }
    }
    let dib = if png.is_none() {
        match read_open_data(DIB_V5, picture::MAX_DIB)? {
            Some(dib) => Some(dib),
            None => read_open_data(DIB, picture::MAX_DIB)?,
        }
    } else {
        None
    };
    let sequence = sequence();
    clipboard.close()?;
    let png = png.or_else(|| dib.as_deref().and_then(|bytes| picture::dib_to_png(bytes)));
    let content = Content { text, png, rtf };
    Ok((!content.is_empty()).then_some((sequence, content)))
}

struct Allocation(Option<HGLOBAL>);

impl Allocation {
    fn new(bytes: &[u8]) -> Result<Self> {
        let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
            .map_err(|error| Error::Clipboard(error.to_string()))?;
        let allocation = Self(Some(global));
        let pointer = unsafe { GlobalLock(global) };
        if pointer.is_null() {
            return Err(Error::Clipboard(
                "Windows could not allocate clipboard data".into(),
            ));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast(), bytes.len());
        }
        unlock(global)?;
        Ok(allocation)
    }

    fn publish(&mut self, format: u32) -> Result<()> {
        let global = self.0.expect("unpublished clipboard allocation");
        unsafe { SetClipboardData(format, Some(HANDLE(global.0))) }
            .map_err(|error| Error::Clipboard(error.to_string()))?;
        self.0 = None; // Windows owns the allocation after SetClipboardData succeeds.
        Ok(())
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        if let Some(global) = self.0 {
            let _ = unsafe { GlobalFree(Some(global)) };
        }
    }
}

fn unicode_bytes(text: &str) -> Zeroizing<Vec<u8>> {
    let text = Zeroizing::new(super::normalize(text).replace('\n', "\r\n"));
    Zeroizing::new(
        text.encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect(),
    )
}

pub fn write(owner: isize, text: &str) -> Result<()> {
    super::validate(text, true)?;
    publish(
        owner,
        vec![(UNICODE_TEXT, Allocation::new(&unicode_bytes(text))?)],
    )
}

pub fn write_content(owner: isize, content: &Content) -> Result<()> {
    content.validate()?;
    let mut formats = Vec::new();
    if let Some(png) = &content.png {
        let dib = picture::png_to_dib(png)
            .ok_or_else(|| Error::Clipboard("Could not decode the shared PNG image".into()))?;
        formats.push((registered(w!("PNG"))?, Allocation::new(png)?));
        formats.push((DIB_V5, Allocation::new(&dib)?));
    }
    if let Some(rtf) = &content.rtf {
        let mut terminated = Zeroizing::new(rtf.to_vec());
        terminated.push(0);
        formats.push((
            registered(w!("Rich Text Format"))?,
            Allocation::new(&terminated)?,
        ));
    }
    if let Some(text) = &content.text {
        formats.push((UNICODE_TEXT, Allocation::new(&unicode_bytes(text))?));
    }
    publish(owner, formats)
}

fn publish(owner: isize, formats: Vec<(u32, Allocation)>) -> Result<()> {
    if formats.is_empty() {
        return Ok(());
    }
    let mut clipboard = Clipboard::open(owner)?;
    unsafe { EmptyClipboard() }.map_err(|error| Error::Clipboard(error.to_string()))?;
    for (format, mut allocation) in formats {
        allocation.publish(format)?;
    }
    clipboard.close()
}

#[derive(Default)]
pub struct Watcher {
    sent: Option<u32>,
    remote: Option<u32>,
}

impl Watcher {
    pub fn changed_content(&self, owner: isize, required: bool) -> Result<Option<(u32, Content)>> {
        let sequence = sequence();
        if self.remote == Some(sequence) || self.sent == Some(sequence) {
            return Ok(None);
        }
        let content = read_content(owner)?;
        if required && content.is_none() {
            return Err(Error::Clipboard(
                "The Windows clipboard has no supported text, image, or RTF data".into(),
            ));
        }
        Ok(content)
    }

    pub fn paste(&self, owner: isize) -> Result<Option<(u32, Zeroizing<String>)>> {
        let sequence = sequence();
        if self.remote == Some(sequence) || self.sent == Some(sequence) {
            return Ok(None);
        }
        read_snapshot(owner)?.map(Some).ok_or_else(|| {
            Error::Clipboard(
                "Only plain-text clipboard sharing is supported; nothing was pasted".into(),
            )
        })
    }

    pub fn sent(&mut self, sequence: u32) {
        self.sent = Some(sequence);
    }

    pub fn receive(&mut self, owner: isize, text: &str) -> Result<()> {
        write(owner, text)?;
        let sequence = sequence();
        self.remote = Some(sequence);
        Ok(())
    }

    pub fn receive_content(&mut self, owner: isize, content: &Content) -> Result<()> {
        write_content(owner, content)?;
        self.remote = Some(sequence());
        Ok(())
    }
}

//! Expose a Screen Sharing download as a Windows Shell virtual file.

use std::{
    ffi::c_void,
    mem::{ManuallyDrop, size_of},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
};

use tempfile::NamedTempFile;
use windows::{
    Win32::{
        Foundation::{
            DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_DVASPECT,
            DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER,
            GlobalFree, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, POINT, S_OK, STG_E_READFAULT,
        },
        Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
        System::{
            Com::{
                DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject,
                IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream,
                IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGM_READ, STGM_SHARE_DENY_NONE,
                STGMEDIUM, STGMEDIUM_0, STREAM_SEEK, TYMED_HGLOBAL, TYMED_ISTREAM,
            },
            DataExchange::RegisterClipboardFormatW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::{
                DROPEFFECT, DROPEFFECT_COPY, DoDragDrop, IDropSource, IDropSource_Impl,
                OleInitialize, OleUninitialize,
            },
            SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, GetCapture, ReleaseCapture, VK_LBUTTON},
            Shell::{
                FD_ATTRIBUTES, FD_PROGRESSUI, FD_UNICODE, FILEDESCRIPTORW, FILEGROUPDESCRIPTORW,
                IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
                SHCreateStreamOnFileEx,
            },
            WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint},
        },
    },
    core::{BOOL, Error, HRESULT, HSTRING, Ref, Result, implement, w},
};

/// The session worker owns this end of the transfer. Explorer only receives
/// the temporary file after the Screen Sharing download finishes.
pub struct ExportRequest {
    pub(crate) name: String,
    sender: Sender<NamedTempFile>,
    cancelled: Arc<AtomicBool>,
    requested: Arc<AtomicBool>,
}

impl ExportRequest {
    pub(crate) fn new(name: String) -> (Self, Receiver<NamedTempFile>) {
        let (sender, receiver) = mpsc::channel();
        (
            Self {
                name,
                sender,
                cancelled: Arc::new(AtomicBool::new(false)),
                requested: Arc::new(AtomicBool::new(false)),
            },
            receiver,
        )
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn request_signal(&self) -> Arc<AtomicBool> {
        self.requested.clone()
    }

    pub(crate) fn complete(self, file: NamedTempFile) {
        let _ = self.sender.send(file);
    }
}

pub fn pointer_left_window(owner: isize) -> bool {
    let owner = HWND(owner as *mut c_void);
    let mut point = POINT::default();
    // SAFETY: the key is a Win32 virtual key, the point is writable, and these
    // window queries accept handles without borrowing any Rust data.
    unsafe {
        if GetAsyncKeyState(i32::from(VK_LBUTTON.0)) >= 0 || GetCursorPos(&mut point).is_err() {
            return false;
        }
        let hit = GetAncestor(WindowFromPoint(point), GA_ROOT);
        !hit.0.is_null() && hit != owner
    }
}

pub struct NativeDrag {
    data: IDataObject,
    source: IDropSource,
    cancelled: Arc<AtomicBool>,
    _ole: Ole,
}

struct Ole;

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: the guard lives on the thread that initialized OLE.
        unsafe { OleUninitialize() };
    }
}

impl NativeDrag {
    pub fn new(name: String) -> Result<(Self, ExportRequest)> {
        // SAFETY: called on the viewer's UI thread and balanced by Ole::drop.
        unsafe { OleInitialize(None) }?;
        let ole = Ole;
        let dropped = Arc::new(AtomicBool::new(false));
        let (request, receiver) = ExportRequest::new(name);
        let data = VirtualFile::new(&request, receiver, dropped.clone())?;
        let drag = Self {
            data: data.into(),
            source: DragSource { dropped }.into(),
            cancelled: request.cancelled.clone(),
            _ole: ole,
        };
        Ok((drag, request))
    }

    pub fn run(self) -> Result<bool> {
        let mut effect = DROPEFFECT(0);
        // SAFETY: OLE is initialized on this thread, and both COM interfaces
        // stay alive for the entire Windows drag loop.
        let status = unsafe {
            if !GetCapture().0.is_null() {
                let _ = ReleaseCapture();
            }
            DoDragDrop(&self.data, &self.source, DROPEFFECT_COPY, &mut effect)
        };
        let accepted = status == DRAGDROP_S_DROP && effect == DROPEFFECT_COPY;
        if !accepted {
            self.cancelled.store(true, Ordering::Release);
        }
        status.ok()?;
        Ok(accepted)
    }
}

#[implement(IDropSource)]
struct DragSource {
    dropped: Arc<AtomicBool>,
}

impl IDropSource_Impl for DragSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if keys.0 & MK_LBUTTON.0 == 0 {
            self.dropped.store(true, Ordering::Release);
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[implement(IDataObject, IDataObjectAsyncCapability)]
struct VirtualFile {
    filename: [u16; 260],
    descriptor: u16,
    contents: u16,
    receiver: Mutex<Receiver<NamedTempFile>>,
    file: OnceLock<std::result::Result<Arc<NamedTempFile>, HRESULT>>,
    dropped: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    requested: Arc<AtomicBool>,
    async_mode: AtomicBool,
    in_operation: AtomicBool,
}

impl VirtualFile {
    fn new(
        request: &ExportRequest,
        receiver: Receiver<NamedTempFile>,
        dropped: Arc<AtomicBool>,
    ) -> Result<Self> {
        let name = &request.name;
        let mut filename = [0; 260];
        if name.is_empty() || name.contains('\0') || name.encode_utf16().count() >= filename.len() {
            return Err(Error::new(DV_E_FORMATETC, "The Mac filename is invalid"));
        }
        for (slot, unit) in filename.iter_mut().zip(name.encode_utf16()) {
            *slot = unit;
        }
        // SAFETY: these are registered, null-terminated Shell format names.
        let descriptor = unsafe { RegisterClipboardFormatW(w!("FileGroupDescriptorW")) } as u16;
        let contents = unsafe { RegisterClipboardFormatW(w!("FileContents")) } as u16;
        if descriptor == 0 || contents == 0 {
            return Err(Error::from_thread());
        }
        Ok(Self {
            filename,
            descriptor,
            contents,
            receiver: Mutex::new(receiver),
            file: OnceLock::new(),
            dropped,
            cancelled: request.cancelled.clone(),
            requested: request.requested.clone(),
            async_mode: AtomicBool::new(true),
            in_operation: AtomicBool::new(false),
        })
    }

    fn format(format: u16, index: i32, medium: u32) -> FORMATETC {
        FORMATETC {
            cfFormat: format,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: index,
            tymed: medium,
            ..Default::default()
        }
    }

    fn check_format(&self, format: *const FORMATETC) -> Result<&FORMATETC> {
        // SAFETY: COM passes a readable FORMATETC for the duration of each call.
        let format = unsafe { format.as_ref() }.ok_or_else(|| Error::from_hresult(E_POINTER))?;
        let (index_valid, medium) = if format.cfFormat == self.descriptor {
            (format.lindex == -1, TYMED_HGLOBAL.0)
        } else if format.cfFormat == self.contents {
            (matches!(format.lindex, 0 | -1), TYMED_ISTREAM.0)
        } else {
            return Err(Error::from_hresult(DV_E_FORMATETC));
        };
        if format.dwAspect != DVASPECT_CONTENT.0 {
            return Err(Error::from_hresult(DV_E_DVASPECT));
        }
        if !index_valid {
            return Err(Error::from_hresult(DV_E_LINDEX));
        }
        if format.tymed & medium as u32 == 0 {
            return Err(Error::from_hresult(DV_E_TYMED));
        }
        Ok(format)
    }

    fn descriptor(&self) -> Result<STGMEDIUM> {
        let group = FILEGROUPDESCRIPTORW {
            cItems: 1,
            fgd: [FILEDESCRIPTORW {
                dwFlags: (FD_ATTRIBUTES.0 | FD_PROGRESSUI.0 | FD_UNICODE.0) as u32,
                dwFileAttributes: FILE_ATTRIBUTE_NORMAL.0,
                cFileName: self.filename,
                ..Default::default()
            }],
        };
        // SAFETY: the allocation has exactly the size of the group. Ownership
        // passes to the Windows Shell through the returned storage medium.
        let allocation = unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of::<FILEGROUPDESCRIPTORW>()) }?;
        let pointer = unsafe { GlobalLock(allocation) };
        if pointer.is_null() {
            unsafe {
                let _ = GlobalFree(Some(allocation));
            }
            return Err(Error::from_hresult(E_OUTOFMEMORY));
        }
        unsafe {
            pointer
                .cast::<FILEGROUPDESCRIPTORW>()
                .write_unaligned(group);
            let _ = GlobalUnlock(allocation);
        }
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 {
                hGlobal: HGLOBAL(allocation.0),
            },
            ..Default::default()
        })
    }

    fn stream(&self) -> Result<IStream> {
        if !self.dropped.load(Ordering::Acquire) || self.cancelled.load(Ordering::Acquire) {
            return Err(Error::from_hresult(DV_E_FORMATETC));
        }
        self.requested.store(true, Ordering::Release);
        let file = self
            .file
            .get_or_init(|| {
                self.receiver
                    .lock()
                    .map_err(|_| STG_E_READFAULT)?
                    .recv()
                    .map(Arc::new)
                    .map_err(|_| STG_E_READFAULT)
            })
            .as_ref()
            .map_err(|code| Error::from_hresult(*code))?;
        // SAFETY: Windows opens a read-only stream from a live temporary file.
        let inner = unsafe {
            SHCreateStreamOnFileEx(
                &HSTRING::from(file.path().as_os_str()),
                STGM_READ.0 | STGM_SHARE_DENY_NONE.0,
                0,
                false,
                None::<&IStream>,
            )
        }?;
        Ok(TemporaryStream {
            inner,
            file: file.clone(),
        }
        .into())
    }
}

impl Drop for VirtualFile {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl IDataObject_Impl for VirtualFile_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        if self.check_format(format)?.cfFormat == self.descriptor {
            return self.descriptor();
        }
        Ok(STGMEDIUM {
            tymed: TYMED_ISTREAM.0 as u32,
            u: STGMEDIUM_0 {
                pstm: ManuallyDrop::new(Some(self.stream()?)),
            },
            ..Default::default()
        })
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        self.check_format(format).map(|_| ()).into()
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(Error::from_hresult(E_NOTIMPL));
        }
        // SAFETY: the Shell copies the supplied format descriptors.
        unsafe {
            SHCreateStdEnumFmtEtc(&[
                VirtualFile::format(self.descriptor, -1, TYMED_HGLOBAL.0 as u32),
                VirtualFile::format(self.contents, 0, TYMED_ISTREAM.0 as u32),
            ])
        }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(Error::from_hresult(OLE_E_ADVISENOTSUPPORTED))
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(Error::from_hresult(OLE_E_ADVISENOTSUPPORTED))
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(Error::from_hresult(OLE_E_ADVISENOTSUPPORTED))
    }
}

impl IDataObjectAsyncCapability_Impl for VirtualFile_Impl {
    fn SetAsyncMode(&self, enabled: BOOL) -> Result<()> {
        self.async_mode.store(enabled.as_bool(), Ordering::Release);
        Ok(())
    }

    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(self.async_mode.load(Ordering::Acquire).into())
    }

    fn StartOperation(&self, _: Ref<IBindCtx>) -> Result<()> {
        self.in_operation.store(true, Ordering::Release);
        Ok(())
    }

    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.in_operation.load(Ordering::Acquire).into())
    }

    fn EndOperation(&self, status: HRESULT, _: Ref<IBindCtx>, _: u32) -> Result<()> {
        self.in_operation.store(false, Ordering::Release);
        if status.is_err() {
            self.cancelled.store(true, Ordering::Release);
        }
        Ok(())
    }
}

// Keep the temporary file alive even if Explorer retains a stream after it
// releases the data object. The delegated Shell stream owns all file I/O.
#[implement(IStream)]
struct TemporaryStream {
    inner: IStream,
    file: Arc<NamedTempFile>,
}

impl ISequentialStream_Impl for TemporaryStream_Impl {
    fn Read(&self, data: *mut c_void, size: u32, read: *mut u32) -> HRESULT {
        unsafe {
            self.inner
                .Read(data, size, Some(read).filter(|p| !p.is_null()))
        }
    }

    fn Write(&self, data: *const c_void, size: u32, written: *mut u32) -> HRESULT {
        unsafe {
            self.inner
                .Write(data, size, Some(written).filter(|p| !p.is_null()))
        }
    }
}

impl IStream_Impl for TemporaryStream_Impl {
    fn Seek(&self, offset: i64, origin: STREAM_SEEK, position: *mut u64) -> Result<()> {
        unsafe {
            self.inner
                .Seek(offset, origin, Some(position).filter(|p| !p.is_null()))
        }
    }

    fn SetSize(&self, size: u64) -> Result<()> {
        unsafe { self.inner.SetSize(size) }
    }

    fn CopyTo(
        &self,
        sink: Ref<IStream>,
        size: u64,
        read: *mut u64,
        written: *mut u64,
    ) -> Result<()> {
        unsafe {
            self.inner.CopyTo(
                sink.ok()?,
                size,
                Some(read).filter(|p| !p.is_null()),
                Some(written).filter(|p| !p.is_null()),
            )
        }
    }

    fn Commit(&self, flags: &STGC) -> Result<()> {
        unsafe { self.inner.Commit(*flags) }
    }

    fn Revert(&self) -> Result<()> {
        unsafe { self.inner.Revert() }
    }

    fn LockRegion(&self, offset: u64, size: u64, kind: &LOCKTYPE) -> Result<()> {
        unsafe { self.inner.LockRegion(offset, size, *kind) }
    }

    fn UnlockRegion(&self, offset: u64, size: u64, kind: u32) -> Result<()> {
        unsafe { self.inner.UnlockRegion(offset, size, kind) }
    }

    fn Stat(&self, stat: *mut STATSTG, flags: &STATFLAG) -> Result<()> {
        unsafe { self.inner.Stat(stat, *flags) }
    }

    fn Clone(&self) -> Result<IStream> {
        let inner = unsafe { self.inner.Clone() }?;
        Ok(TemporaryStream {
            inner,
            file: self.file.clone(),
        }
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use windows::Win32::System::Ole::ReleaseStgMedium;

    #[test]
    fn explorer_gets_the_unicode_name_and_a_stream_that_owns_the_temporary_file() {
        unsafe { OleInitialize(None) }.unwrap();
        let _ole = Ole;
        let name = "Résumé 東京.txt";
        let (drag, request) = NativeDrag::new(name.into()).unwrap();
        let requested = request.request_signal();
        let group = unsafe { RegisterClipboardFormatW(w!("FileGroupDescriptorW")) } as u16;
        let contents = unsafe { RegisterClipboardFormatW(w!("FileContents")) } as u16;
        let descriptor = VirtualFile::format(group, -1, TYMED_HGLOBAL.0 as u32);
        let content = VirtualFile::format(contents, 0, TYMED_ISTREAM.0 as u32);
        unsafe {
            assert_eq!(drag.data.QueryGetData(&descriptor), S_OK);
            assert_eq!(drag.data.QueryGetData(&content), S_OK);
            assert!(
                drag.data.GetData(&content).is_err(),
                "hover must not wait for contents"
            );
            assert!(!requested.load(Ordering::Acquire));
            let mut medium = drag.data.GetData(&descriptor).unwrap();
            let global = medium.u.hGlobal;
            let group = GlobalLock(global)
                .cast::<FILEGROUPDESCRIPTORW>()
                .read_unaligned();
            let _ = GlobalUnlock(global);
            ReleaseStgMedium(&mut medium);
            let count = group.cItems;
            let filename = group.fgd[0].cFileName;
            assert_eq!(count, 1);
            let end = filename.iter().position(|&unit| unit == 0).unwrap();
            assert_eq!(String::from_utf16(&filename[..end]).unwrap(), name);
        }

        let mut file = NamedTempFile::new().unwrap();
        file.write_all(b"test file from Finder").unwrap();
        let path = file.path().to_owned();
        request.complete(file);
        let stream = unsafe {
            assert_eq!(
                drag.source.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)),
                DRAGDROP_S_DROP
            );
            let mut medium = drag.data.GetData(&content).unwrap();
            let stream = medium.u.pstm.as_ref().unwrap().clone();
            ReleaseStgMedium(&mut medium);
            stream
        };
        assert!(requested.load(Ordering::Acquire));
        drop(drag);
        assert!(path.exists());
        let mut data = [0u8; 21];
        let mut bytes = 0;
        unsafe {
            stream.Read(
                data.as_mut_ptr().cast(),
                data.len() as u32,
                Some(&mut bytes),
            )
        }
        .ok()
        .unwrap();
        assert_eq!(&data[..bytes as usize], b"test file from Finder");
        drop(stream);
        assert!(!path.exists());
    }

    #[test]
    fn dropping_a_drag_without_a_target_cancels_the_pending_download() {
        let (drag, request) = NativeDrag::new("Fixture.txt".into()).unwrap();
        assert!(!request.is_cancelled());
        drop(drag);
        assert!(request.is_cancelled());
    }
}

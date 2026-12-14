//! Copy verified local files out of the Windows app using native file drag.
use std::{
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
use windows::{
    core::{implement, BOOL, HRESULT, PCWSTR},
    Win32::{
        Foundation::{
            GlobalFree, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, S_OK,
        },
        System::{
            Com::{
                CoTaskMemFree, IBindCtx, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0,
                TYMED_HGLOBAL,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            Ole::{
                DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize,
                CF_HDROP, DROPEFFECT, DROPEFFECT_COPY,
            },
            SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
        },
        UI::Shell::{
            CIDLData_CreateFromIDArray, Common::ITEMIDLIST, SHParseDisplayName, DROPFILES,
        },
    },
};

#[implement(IDropSource)]
struct FileDropSource;

impl IDropSource_Impl for FileDropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if !keys.contains(MK_LBUTTON) {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Run on the UI thread. The Windows Shell supplies the data object.
pub fn copy_files(paths: &[PathBuf]) -> windows::core::Result<()> {
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    if ACTIVE.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.store(false, Ordering::Release);
        }
    }
    let _reset = Reset;
    struct Ole;
    impl Drop for Ole {
        fn drop(&mut self) {
            unsafe { OleUninitialize() };
        }
    }
    struct Pidl(*mut ITEMIDLIST);
    impl Drop for Pidl {
        fn drop(&mut self) {
            unsafe { CoTaskMemFree(Some(self.0.cast())) };
        }
    }
    unsafe {
        OleInitialize(None)?;
        let _ole = Ole;
        let mut pidls = Vec::with_capacity(paths.len());
        let mut names = Vec::new();
        for path in paths {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut pidl = Pidl(std::ptr::null_mut());
            SHParseDisplayName(
                PCWSTR(wide.as_ptr()),
                None::<&IBindCtx>,
                &mut pidl.0,
                0,
                None,
            )?;
            pidls.push(pidl);
            names.extend(wide);
        }
        // Absolute PIDLs keep selections spanning different directories intact.
        let ids: Vec<_> = pidls.iter().map(|id| id.0.cast_const()).collect();
        let data = CIDLData_CreateFromIDArray(std::ptr::null(), Some(&ids))?;
        names.push(0);
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        };
        let header = DROPFILES {
            pFiles: std::mem::size_of::<DROPFILES>() as u32,
            fWide: true.into(),
            ..Default::default()
        };
        let memory = GlobalAlloc(GMEM_MOVEABLE, header.pFiles as usize + names.len() * 2)?;
        let buffer = GlobalLock(memory);
        if buffer.is_null() {
            let error = windows::core::Error::from_win32();
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        buffer.cast::<DROPFILES>().write(header);
        std::ptr::copy_nonoverlapping(
            names.as_ptr(),
            buffer
                .cast::<u8>()
                .add(header.pFiles as usize)
                .cast::<u16>(),
            names.len(),
        );
        // A successful unlock can return zero; no further accesses use the pointer.
        let _ = GlobalUnlock(memory);
        let medium = STGMEDIUM {
            tymed: format.tymed,
            u: STGMEDIUM_0 { hGlobal: memory },
            ..Default::default()
        };
        // On success the data object owns the HGLOBAL.
        if let Err(error) = data.SetData(&format, &medium, true) {
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        data.QueryGetData(&format).ok()?;
        let source: IDropSource = FileDropSource.into();
        let mut effect = DROPEFFECT::default();
        DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect).ok()
    }
}

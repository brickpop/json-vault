//! Windows handle identity, writable sync and private exclusive creation.
use super::*;
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle},
};
use windows_sys::Win32::{
    Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::*,
};

pub(super) fn reject_reparse(m: &Metadata) -> Result<()> {
    if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        Err(UnsupportedStorage)
    } else {
        Ok(())
    }
}
pub(super) fn options(options: &mut OpenOptions) {
    options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
}
fn id(f: &File) -> Result<(u64, [u8; 16])> {
    let mut info = FILE_ID_INFO::default();
    // The borrowed handle stays live and the buffer matches FileIdInfo.
    if unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(UnsupportedStorage);
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}
pub(super) fn same(a: &File, b: &File) -> Result<()> {
    require(id(a)? == id(b)?)
}
pub(super) fn one_link(f: &File) -> Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The output belongs to this stack frame and the handle is borrowed.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0
        || info.nNumberOfLinks != 1
    {
        return Err(UnsupportedStorage);
    }
    Ok(())
}
pub(super) fn writable(f: &File) -> Result<File> {
    // FlushFileBuffers needs GENERIC_WRITE. Reopen the pinned object only
    // for a publication or resolution barrier, never for a reader.
    let handle = unsafe {
        ReOpenFile(
            f.as_raw_handle(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_FLAG_BACKUP_SEMANTICS,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(Io);
    }
    // ReOpenFile returned an owned handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

// Windows can inherit a broader child grant even inside a private parent.
// Apply a protected DACL in the creation call, before opening any payload.
use std::{
    ffi::c_void,
    os::windows::{ffi::OsStrExt, io::OwnedHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Authorization::*, *},
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // Only successful conversions return a LocalAlloc buffer.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn user_sid() -> Result<String> {
    let mut handle = null_mut();
    // OpenProcessToken returns an owned handle. TokenUser writes the SID
    // inside the aligned buffer, which lives through the string conversion.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) == 0 {
            return Err(UnsupportedStorage);
        }
        let token = OwnedHandle::from_raw_handle(handle);
        let mut buf = [0u64; 64];
        let mut used = 0;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut used,
        ) == 0
        {
            return Err(UnsupportedStorage);
        }
        let sid = (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut text = null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(UnsupportedStorage);
        }
        Ok(local_string(text))
    }
}

// The conversion APIs return an allocated NUL-terminated UTF-16 string.
unsafe fn local_string(text: *mut u16) -> String {
    let _owned = Local(text.cast());
    let mut len = 0;
    unsafe {
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

fn secure<T>(sddl: &str, create: impl FnOnce(&SECURITY_ATTRIBUTES) -> Result<T>) -> Result<T> {
    let value: Vec<_> = sddl.encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // Keep the converted descriptor alive through the synchronous call.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            value.as_ptr(),
            SDDL_REVISION,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(UnsupportedStorage);
    }
    let owned = Local(descriptor);
    create(&SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: owned.0,
        bInheritHandle: 0,
    })
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
fn directory(path: &Path, attrs: &SECURITY_ATTRIBUTES) -> Result<()> {
    // The path is checked before descent. CreateDirectoryW never replaces.
    let path = wide(path);
    if unsafe { CreateDirectoryW(path.as_ptr(), attrs) } == 0 {
        return Err(access(Error::last_os_error()));
    }
    Ok(())
}
pub(super) fn mkdir(path: &Path) -> Result<()> {
    secure(&format!("D:P(A;;FA;;;{})", user_sid()?), |attrs| {
        directory(path, attrs)
    })
}
pub(super) fn create(path: &Path) -> Result<File> {
    secure(&format!("D:P(A;;FA;;;{})", user_sid()?), |attrs| {
        // CREATE_NEW is exclusive. No existing file is opened for writing.
        let path = wide(path);
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                attrs,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(access(Error::last_os_error()));
        }
        Ok(unsafe { File::from_raw_handle(handle) })
    })
}

#[test]
fn private_from_creation() {
    fn dacl(path: &Path) -> String {
        let mut buf = [0u64; 512];
        let mut used = 0;
        let mut text = null_mut();
        // Both calls are bounded by the descriptor buffer for this fixture.
        unsafe {
            assert_ne!(
                GetFileSecurityW(
                    wide(path).as_ptr(),
                    DACL_SECURITY_INFORMATION,
                    buf.as_mut_ptr().cast(),
                    size_of_val(&buf) as u32,
                    &mut used
                ),
                0
            );
            assert_ne!(
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    buf.as_mut_ptr().cast(),
                    SDDL_REVISION,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    null_mut()
                ),
                0
            );
            local_string(text)
        }
    }
    let sid = user_sid().unwrap();
    let path = std::env::temp_dir().join(format!("vault-{}", random().unwrap()));
    // Everyone can read inherited children, but not the parent itself.
    secure(
        &format!("D:P(A;OICIIO;FR;;;WD)(A;OICI;FA;;;{sid})"),
        |attrs| directory(&path, attrs),
    )
    .unwrap();
    let collision = path.join("collision");
    File::create_new(&collision).unwrap();
    fs::write(&collision, b"keep").unwrap();
    let before = dacl(&collision);
    assert!(before.contains(";;;WD)"));
    let parent = open_parent(&path).unwrap();
    assert!(matches!(parent.create("collision"), Err(Exists)));
    assert_eq!(fs::read(&collision).unwrap(), b"keep");
    assert_eq!(dacl(&collision), before);
    let lock = parent.lock().unwrap();
    let stage = parent.mkdir("stage").unwrap();
    let original = dacl(&path.join("stage"));
    assert!(matches!(parent.mkdir("stage"), Err(Exists)));
    assert_eq!(dacl(&path.join("stage")), original);
    same(&stage.0, &parent.dir("stage").unwrap().0).unwrap();
    drop(stage.create("temporary").unwrap());
    for name in [".vault-lock", "stage", "stage/temporary"] {
        let descriptor = dacl(&path.join(name));
        assert!(descriptor.starts_with("D:P"));
        assert_eq!(descriptor.matches('(').count(), 1);
        assert!(descriptor.ends_with(&format!("(A;;FA;;;{sid})")));
    }
    fs::write(path.join("stage/temporary"), b"private").unwrap();
    assert_eq!(fs::read(path.join("stage/temporary")).unwrap(), b"private");
    drop(lock);
    drop(parent.lock().unwrap());
    drop(stage);
    drop(parent);
    for name in ["stage/temporary", ".vault-lock", "collision"] {
        fs::remove_file(path.join(name)).unwrap();
    }
    fs::remove_dir(path.join("stage")).unwrap();
    fs::remove_dir(path).unwrap();
}

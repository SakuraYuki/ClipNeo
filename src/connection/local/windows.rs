use anyhow::{Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        *,
    },
    Storage::FileSystem::*,
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

pub(super) fn prepare(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "账号目录不是普通目录"
    );
    Ok(())
}

pub(super) fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn success(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// TokenUser contains a pointer into the trailing storage. Keep it in place
// until the operation using the SID has returned.
fn with_user<T>(f: impl FnOnce(PSID) -> io::Result<T>) -> io::Result<T> {
    #[repr(C)]
    struct User {
        info: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut user = User {
        info: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let mut raw = null_mut();
    // SAFETY: the token handle is owned on success, and User is aligned for TOKEN_USER.
    unsafe {
        success(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw))?;
        let token = OwnedHandle::from_raw_handle(raw);
        success(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut user).cast(),
            size_of::<User>() as u32,
            &mut 0,
        ))?;
    }
    f(user.info.User.Sid)
}

pub(super) fn temporary(dir: &Path) -> Result<tempfile::NamedTempFile> {
    // Create with the final, protected DACL. Tightening permissions after creation
    // would leave a window for another user to open and retain a readable handle.
    let tmp = with_user(|sid| {
        const BYTES: usize =
            size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() + SECURITY_MAX_SID_SIZE as usize;
        let mut storage = [0u32; BYTES.div_ceil(4)];
        let acl = storage.as_mut_ptr().cast::<ACL>();
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let sd = (&raw mut descriptor).cast();
        // SAFETY: the SID, DWORD-aligned ACL and absolute descriptor stay live
        // through CreateFileW. Only a newly created file can receive this descriptor.
        unsafe {
            success(InitializeAcl(acl, BYTES as u32, ACL_REVISION))?;
            success(AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS, sid))?;
            success(InitializeSecurityDescriptor(
                sd,
                SECURITY_DESCRIPTOR_REVISION,
            ))?;
            success(SetSecurityDescriptorOwner(sd, sid, 0))?;
            success(SetSecurityDescriptorDacl(sd, 1, acl, 0))?;
            success(SetSecurityDescriptorControl(
                sd,
                SE_DACL_PROTECTED,
                SE_DACL_PROTECTED,
            ))?;
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            tempfile::Builder::new().make_in(dir, |path| {
                let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
                let handle = CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_DELETE | FILE_SHARE_READ | FILE_SHARE_WRITE,
                    &attrs,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                );
                if handle == INVALID_HANDLE_VALUE {
                    return Err(io::Error::last_os_error());
                }
                Ok(File::from_raw_handle(handle))
            })
        }
    })?;
    // Some volumes ignore file ACLs. Check the actual file before writing any secrets.
    check(tmp.as_file())?;
    Ok(tmp)
}

pub(super) fn check(file: &File) -> Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file handle is borrowed for the call and info is writable.
    success(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    ensure!(
        info.nNumberOfLinks == 1
            && info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                == 0,
        "账号文件不是独立的普通文件"
    );
    let private = with_user(|sid| {
        let (mut owner, mut acl, mut sd) = (null_mut(), null_mut(), null_mut());
        // SAFETY: owner, ACL and ACE are borrowed from the descriptor returned
        // by GetSecurityInfo and used only before LocalFree.
        unsafe {
            let status = GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut sd,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            let mut control = 0;
            let mut entry = null_mut();
            let ok = !owner.is_null()
                && EqualSid(owner, sid) != 0
                && GetSecurityDescriptorControl(sd, &mut control, &mut 0) != 0
                && control & SE_DACL_PROTECTED != 0
                && !acl.is_null()
                && (*acl).AceCount == 1
                && GetAce(acl, 0, &mut entry) != 0
                && (*entry.cast::<ACE_HEADER>()).AceType == ACCESS_ALLOWED_ACE_TYPE as u8
                && {
                    let ace = entry.cast::<ACCESS_ALLOWED_ACE>();
                    (*ace).Header.AceFlags == 0
                        && (*ace).Mask == FILE_ALL_ACCESS
                        && EqualSid((&raw mut (*ace).SidStart).cast(), sid) != 0
                };
            LocalFree(sd);
            Ok(ok)
        }
    })?;
    ensure!(private, "账号文件未限制为当前 Windows 用户独占");
    Ok(())
}

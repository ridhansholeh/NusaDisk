//! Drive Windows berbasis WinFsp (`0.13`).
//!
//! Hanya menerjemahkan panggilan, path, dan kode galat WinFsp; aturannya sendiri
//! ada di [`Drive`].

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use nusadisk_core::VaultReadHandle;
use nusadisk_core::db::{NodeKind, VaultDb};
use tracing::info;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_APPEND_DATA, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
    FILE_WRITE_DATA,
};
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use winfsp::constants::FspCleanupFlags;
use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
    VolumeInfo, WideNameInfo as _,
};
use winfsp::host::{FileSystemHost, VolumeParams};
use winfsp::{FspError, FspInit, Result as FspResult, U16CStr};

use crate::cache::CachedBlockReader;
use crate::drive::{Attrs, Drive, DriveError, DriveResult, Handle, io_error, unix_now};
use crate::path::{
    ResolvedNode, is_os_junk, node_index_number, resolve_virtual_path, sanitize_windows_name,
    split_parent, unix_to_win_filetime, win_filetime_to_unix,
};
use crate::{MountConfig, VfsError};

const STATUS_ACCESS_DENIED: i32 = 0xC000_0022_u32 as i32;
const STATUS_OBJECT_NAME_INVALID: i32 = 0xC000_0033_u32 as i32;
const STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035_u32 as i32;
const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003A_u32 as i32;
const STATUS_SHARING_VIOLATION: i32 = 0xC000_0043_u32 as i32;
const STATUS_DISK_FULL: i32 = 0xC000_007F_u32 as i32;
const STATUS_DEVICE_NOT_READY: i32 = 0xC000_00A3_u32 as i32;
const STATUS_DIRECTORY_NOT_EMPTY: i32 = 0xC000_0101_u32 as i32;
const STATUS_END_OF_FILE: i32 = 0xC000_0011_u32 as i32;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;
const STATUS_MEDIA_WRITE_PROTECTED: i32 = 0xC000_00A2_u32 as i32;
const STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BA_u32 as i32;
const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103_u32 as i32;
const STATUS_UNEXPECTED_IO_ERROR: i32 = 0xC000_00E9_u32 as i32;

const SECTOR_SIZE: u16 = 4096;
const FILE_DIRECTORY_FILE: u32 = 0x1;
static WINFSP_INIT: OnceLock<Result<FspInit, String>> = OnceLock::new();

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `path` yang diminta, dengan besar-kecil huruf nama akhirnya seperti di vault.
///
/// Tanpa nama ini WinFsp mencatat path-nya dalam huruf besar, lalu mengabaikan
/// penggantian nama menjadi huruf besar semua karena dianggap sudah sama.
fn path_with_name(path: &[u16], name: &str) -> Vec<u16> {
    let name: Vec<u16> = name.encode_utf16().collect();
    let mut path = path.to_vec();
    if let Some(start) = path.len().checked_sub(name.len()) {
        let len = name.len() as i32;
        // WinFsp menolak nama yang berbeda lebih dari besar-kecil hurufnya.
        let same = unsafe {
            CompareStringOrdinal(path[start..].as_ptr(), len, name.as_ptr(), len, 1) == CSTR_EQUAL
        };
        if same {
            path[start..].copy_from_slice(&name);
        }
    }
    path
}

fn check(succeeded: i32) -> io::Result<()> {
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn process_token(access: TOKEN_ACCESS_MASK) -> io::Result<OwnedHandle> {
    let mut token = std::ptr::null_mut();
    unsafe {
        check(OpenProcessToken(GetCurrentProcess(), access, &mut token))?;
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

/// `TOKEN_USER` pemilik `token`. `u64` menjaga perataan pointer di dalamnya.
fn token_user(token: &OwnedHandle) -> io::Result<[u64; 16]> {
    // Cukup untuk SID terpanjang (68 byte).
    let mut user = [0u64; 16];
    let (size, mut used) = (size_of_val(&user) as u32, 0);
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size,
            &mut used,
        )
    })?;
    Ok(user)
}

/// Izin semua isi drive: hanya pengguna ini dan sistem (antivirus, pencarian).
///
/// Tanpa izin, WinFsp melewati pemeriksaannya, dan akun lain di PC yang sama bisa
/// membuka file lewat perangkat drive.
fn owner_only_descriptor() -> io::Result<Vec<u8>> {
    let user = token_user(&process_token(TOKEN_QUERY)?)?;
    let sid = unsafe {
        let mut text = std::ptr::null_mut();
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        check(ConvertSidToStringSidW(sid, &mut text))?;
        let sid = U16CStr::from_ptr_str(text).to_string_lossy();
        LocalFree(text.cast());
        sid
    };
    let rules = to_wide_null(&format!("O:{sid}G:{sid}D:P(A;;FA;;;{sid})(A;;FA;;;SY)"));
    let (mut descriptor, mut len) = (std::ptr::null_mut(), 0);
    unsafe {
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rules.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            &mut len,
        ))?;
        let bytes = std::slice::from_raw_parts(descriptor.cast::<u8>(), len as usize).to_vec();
        LocalFree(descriptor);
        Ok(bytes)
    }
}

fn read_winfsp_install_dir(subkey: &str) -> Option<PathBuf> {
    let subkey_w = to_wide_null(subkey);
    let value_w = to_wide_null("InstallDir");
    let mut buf = [0u16; 512];
    let mut byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut byte_len,
        )
    };
    if status != 0 {
        return None;
    }
    let u16_len = (byte_len as usize) / std::mem::size_of::<u16>();
    let trimmed = &buf[..u16_len];
    let end = trimmed
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(trimmed.len());
    Some(PathBuf::from(String::from_utf16_lossy(&trimmed[..end])))
}

fn preload_system_winfsp_dll() {
    let dll_name = if cfg!(target_arch = "x86_64") {
        "winfsp-x64.dll"
    } else if cfg!(target_arch = "aarch64") {
        "winfsp-a64.dll"
    } else {
        "winfsp-x86.dll"
    };

    let mut candidates = Vec::new();
    if let Some(dir) = read_winfsp_install_dir(r"SOFTWARE\WOW6432Node\WinFsp")
        .or_else(|| read_winfsp_install_dir(r"SOFTWARE\WinFsp"))
    {
        candidates.push(dir.join("bin").join(dll_name));
    }
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\WinFsp\bin").join(dll_name));
    candidates.push(PathBuf::from(r"C:\Program Files\WinFsp\bin").join(dll_name));

    for path in candidates {
        if path.exists() {
            let wide = to_wide_null(&path.to_string_lossy());
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if !module.is_null() {
                info!(dll = %path.display(), "preloaded WinFsp runtime DLL");
                return;
            }
        }
    }
}

fn ensure_winfsp_initialized() -> Result<FspInit, VfsError> {
    let res = WINFSP_INIT.get_or_init(|| {
        preload_system_winfsp_dll();
        winfsp::winfsp_init().map_err(|err| format!("WinFsp init failed: {err}"))
    });
    res.clone().map_err(VfsError::MountFailed)
}

fn align_up_4096(size: u64) -> u64 {
    let rem = size % u64::from(SECTOR_SIZE);
    if rem == 0 {
        size
    } else {
        size.saturating_add(u64::from(SECTOR_SIZE) - rem)
    }
}

impl From<DriveError> for FspError {
    fn from(err: DriveError) -> Self {
        Self::NTSTATUS(match err {
            DriveError::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
            DriveError::PathNotFound => STATUS_OBJECT_PATH_NOT_FOUND,
            DriveError::Exists => STATUS_OBJECT_NAME_COLLISION,
            DriveError::NotEmpty => STATUS_DIRECTORY_NOT_EMPTY,
            DriveError::IsDirectory => STATUS_FILE_IS_A_DIRECTORY,
            DriveError::NotADirectory => STATUS_NOT_A_DIRECTORY,
            DriveError::InvalidName => STATUS_OBJECT_NAME_INVALID,
            DriveError::AccessDenied | DriveError::IntoItself => STATUS_ACCESS_DENIED,
            DriveError::ReadOnly => STATUS_MEDIA_WRITE_PROTECTED,
            DriveError::NoSpace => STATUS_DISK_FULL,
            DriveError::Busy => STATUS_SHARING_VIOLATION,
            DriveError::NotReady => STATUS_DEVICE_NOT_READY,
            DriveError::EndOfFile => STATUS_END_OF_FILE,
            DriveError::Io => STATUS_UNEXPECTED_IO_ERROR,
        })
    }
}

fn attributes(is_dir: bool, read_only: bool) -> u32 {
    let kind = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_ARCHIVE
    };
    kind | if read_only {
        FILE_ATTRIBUTE_READONLY
    } else {
        0
    }
}

fn populate_file_info(info: &mut FileInfo, attrs: &Attrs, read_only: bool) {
    let size = if attrs.is_dir { 0 } else { attrs.size };
    info.file_attributes = attributes(attrs.is_dir, read_only);
    info.reparse_tag = 0;
    info.file_size = size;
    info.allocation_size = align_up_4096(size);
    let ctime = unix_to_win_filetime(attrs.created_at);
    let mtime = unix_to_win_filetime(attrs.modified_at);
    info.creation_time = ctime;
    info.last_access_time = mtime;
    info.last_write_time = mtime;
    info.change_time = mtime;
    info.index_number = attrs.index_number;
    info.hard_links = 0;
    info.ea_size = 0;
}

pub struct NusaFileContext {
    handle: Handle,
    dir_buffer: DirBuffer,
}

impl From<Handle> for NusaFileContext {
    fn from(handle: Handle) -> Self {
        Self {
            handle,
            dir_buffer: DirBuffer::new(),
        }
    }
}

pub struct NusaDiskFs {
    drive: Arc<Drive>,
    volume_label: String,
    /// Lihat [`owner_only_descriptor`].
    security: Vec<u8>,
}

impl NusaDiskFs {
    fn fill_info(&self, context: &NusaFileContext, info: &mut FileInfo) {
        let attrs = self.drive.attrs(&context.handle);
        populate_file_info(info, &attrs, self.drive.read_only);
    }

    /// ID folder induk (`None` = root) dan nama akhir dari path yang akan dibuat.
    fn target_of<'p>(&self, db: &VaultDb, path: &'p str) -> DriveResult<(Option<String>, &'p str)> {
        let Some((parent, name)) = split_parent(path) else {
            return Err(DriveError::Exists);
        };
        if sanitize_windows_name(name) != name {
            return Err(DriveError::InvalidName);
        }
        match resolve_virtual_path(db, parent).map_err(io_error)? {
            Some(ResolvedNode::Root) => Ok((None, name)),
            Some(ResolvedNode::Entry(entry)) if entry.node.kind == NodeKind::Folder => {
                Ok((Some(entry.node.id), name))
            }
            _ => Err(DriveError::PathNotFound),
        }
    }
}

impl FileSystemContext for NusaDiskFs {
    type FileContext = NusaFileContext;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> FspResult<FileSecurity> {
        let path_str = file_name.to_string_lossy();
        let db = self.drive.db()?;
        let resolved = resolve_virtual_path(&db, &path_str).map_err(|_| DriveError::Io)?;

        let is_dir = match resolved {
            Some(ResolvedNode::Root) => true,
            Some(ResolvedNode::Entry(entry)) => entry.node.kind == NodeKind::Folder,
            None => return Err(DriveError::NotFound.into()),
        };
        // WinFsp menyediakan 1 KiB; izin ini sekitar 150 byte.
        if let Some(buffer) = security_descriptor
            && buffer.len() >= self.security.len()
        {
            unsafe {
                let to = buffer.as_mut_ptr().cast::<u8>();
                to.copy_from_nonoverlapping(self.security.as_ptr(), self.security.len());
            }
        }
        Ok(FileSecurity {
            reparse: false,
            sz_security_descriptor: self.security.len() as u64,
            attributes: attributes(is_dir, self.drive.read_only),
        })
    }

    fn open(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> FspResult<Self::FileContext> {
        let db = self.drive.db()?;
        let node =
            match resolve_virtual_path(&db, &file_name.to_string_lossy()).map_err(io_error)? {
                Some(ResolvedNode::Root) => None,
                Some(ResolvedNode::Entry(entry)) => {
                    let path = path_with_name(file_name.as_slice(), &entry.virtual_name);
                    file_info.set_normalized_name(&path, None);
                    Some(entry.node)
                }
                None => return Err(DriveError::NotFound.into()),
            };
        let writes = granted_access & (FILE_WRITE_DATA | FILE_APPEND_DATA) != 0;
        let context = NusaFileContext::from(self.drive.open(&db, node, writes)?);
        drop(db);
        self.fill_info(&context, file_info.as_mut());
        Ok(context)
    }

    fn close(&self, context: Self::FileContext) {
        self.drive.close(&context.handle);
    }

    fn cleanup(&self, context: &Self::FileContext, _file_name: Option<&U16CStr>, flags: u32) {
        let (Some(node_id), false) = (context.handle.node_id.as_deref(), self.drive.read_only)
        else {
            return;
        };
        if !FspCleanupFlags::FspCleanupDelete.is_flagged(flags) {
            // Tidak diminta bila aplikasi sudah mengatur waktunya sendiri.
            if self.drive.writer(&context.handle).is_ok()
                && FspCleanupFlags::FspCleanupSetLastWriteTime.is_flagged(flags)
            {
                let _ = self.drive.db().and_then(|db| {
                    db.set_node_times(node_id, None, Some(unix_now()))
                        .map_err(io_error)
                });
            }
            return;
        }
        // Windows tidak menerima galat di tahap ini; penyebabnya sudah tercatat.
        let _ = self.drive.delete(&context.handle);
    }

    fn flush(
        &self,
        context: Option<&Self::FileContext>,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        if let Some(context) = context {
            self.drive.flush(&context.handle)?;
            self.fill_info(context, file_info);
        }
        Ok(())
    }

    fn get_file_info(
        &self,
        context: &Self::FileContext,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.fill_info(context, file_info);
        Ok(())
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> FspResult<u32> {
        let folder = &context.handle;
        if !folder.is_dir {
            return Err(DriveError::NotADirectory.into());
        }
        if let Ok(lock) = context.dir_buffer.acquire(marker.is_none(), None) {
            if marker.is_none() {
                let children = {
                    let db = self.drive.db()?;
                    self.drive.children(&db, folder.node_id.as_deref())?
                };

                for special in [".", ".."] {
                    let mut info = DirInfo::<255>::new();
                    let attrs = Attrs {
                        is_dir: true,
                        size: 0,
                        created_at: folder.created_at,
                        modified_at: folder.modified_at,
                        index_number: folder.index_number,
                    };
                    populate_file_info(info.file_info_mut(), &attrs, self.drive.read_only);
                    let _ = info.set_name(special);
                    let _ = lock.write(&mut info);
                }

                for (entry, size) in children {
                    let mut info = DirInfo::<255>::new();
                    let attrs = Attrs {
                        is_dir: entry.node.kind == NodeKind::Folder,
                        size,
                        created_at: entry.node.created_at,
                        modified_at: entry.node.modified_at,
                        index_number: node_index_number(Some(&entry.node.id)),
                    };
                    populate_file_info(info.file_info_mut(), &attrs, self.drive.read_only);
                    if info.set_name(&entry.virtual_name).is_ok() {
                        let _ = lock.write(&mut info);
                    }
                }
            }
            drop(lock);
        }

        Ok(context.dir_buffer.read(marker, buffer))
    }

    fn read(&self, context: &Self::FileContext, buffer: &mut [u8], offset: u64) -> FspResult<u32> {
        Ok(self.drive.read(&context.handle, buffer, offset)? as u32)
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> FspResult<()> {
        let (total, used) = self.drive.capacity();
        out_volume_info.total_size = total;
        out_volume_info.free_size = total - used;
        out_volume_info.set_volume_label(&self.volume_label);
        Ok(())
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> FspResult<Self::FileContext> {
        self.drive.ensure_writable()?;
        let path = file_name.to_string_lossy();
        let mut db = self.drive.db()?;
        let (parent_id, name) = self.target_of(&db, &path)?;
        if resolve_virtual_path(&db, &path)
            .map_err(io_error)?
            .is_some()
        {
            return Err(DriveError::Exists.into());
        }
        if is_os_junk(name) {
            return Err(DriveError::AccessDenied.into());
        }
        let handle = if create_options & FILE_DIRECTORY_FILE != 0 {
            self.drive.create_folder(&db, parent_id.as_deref(), name)?
        } else {
            self.drive.create_file(&mut db, parent_id, name)?
        };
        drop(db);
        file_info.set_normalized_name(file_name.as_slice(), None);
        let context = NusaFileContext::from(handle);
        self.fill_info(&context, file_info.as_mut());
        Ok(context)
    }

    fn write(
        &self,
        context: &Self::FileContext,
        mut buffer: &[u8],
        mut offset: u64,
        write_to_eof: bool,
        constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> FspResult<u32> {
        let size = self.drive.writer(&context.handle)?.size();
        if write_to_eof {
            offset = size;
        }
        if constrained_io {
            // Tulisan dari cache Windows tidak boleh memperbesar file.
            let left = usize::try_from(size.saturating_sub(offset)).unwrap_or(usize::MAX);
            buffer = &buffer[..buffer.len().min(left)];
        }
        self.drive.write(&context.handle, buffer, offset)?;
        self.fill_info(context, file_info);
        Ok(buffer.len() as u32)
    }

    fn set_basic_info(
        &self,
        context: &Self::FileContext,
        _file_attributes: u32,
        creation_time: u64,
        _last_access_time: u64,
        last_write_time: u64,
        _last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.drive.ensure_writable()?;
        // Atribut seperti Hidden tidak disimpan vault, jadi diabaikan.
        let times = (
            win_filetime_to_unix(creation_time),
            win_filetime_to_unix(last_write_time),
        );
        if let (Some(node_id), true) = (&context.handle.node_id, times != (None, None)) {
            self.drive.set_times(node_id, times.0, times.1)?;
        }
        self.fill_info(context, file_info);
        Ok(())
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        let size = self.drive.writer(&context.handle)?.size();
        // Memesan ruang tidak mengubah ukuran, kecuali bila lebih kecil dari isinya.
        if new_size < size || !set_allocation_size {
            self.drive.resize(&context.handle, new_size)?;
        }
        self.fill_info(context, file_info);
        Ok(())
    }

    fn rename(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> FspResult<()> {
        self.drive.ensure_writable()?;
        let handle = &context.handle;
        let Some(node_id) = handle.node_id.as_deref() else {
            return Err(DriveError::AccessDenied.into());
        };
        let path = new_file_name.to_string_lossy();
        let mut db = self.drive.db()?;
        let (parent_id, name) = self.target_of(&db, &path)?;
        let replaced = match resolve_virtual_path(&db, &path).map_err(io_error)? {
            Some(ResolvedNode::Entry(entry)) if entry.node.id != node_id => {
                if !replace_if_exists {
                    return Err(DriveError::Exists.into());
                }
                if handle.is_dir || entry.node.kind == NodeKind::Folder {
                    return Err(DriveError::AccessDenied.into());
                }
                Some(entry.node)
            }
            _ => None,
        };
        let disposable = self
            .drive
            .rename(&mut db, node_id, parent_id, name, replaced)?;
        if let Some(id) = disposable {
            self.drive.discard(&mut db, &id)?;
        }
        Ok(())
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        delete_file: bool,
    ) -> FspResult<()> {
        self.drive.ensure_writable()?;
        let Some(node_id) = context.handle.node_id.as_deref() else {
            return Err(DriveError::AccessDenied.into());
        };
        // Hanya izin; pemindahan ke Sampah terjadi di `cleanup`.
        if delete_file
            && context.handle.is_dir
            && !self
                .drive
                .db()?
                .list_children(Some(node_id))
                .map_err(io_error)?
                .is_empty()
        {
            return Err(DriveError::NotEmpty.into());
        }
        Ok(())
    }

    fn overwrite(
        &self,
        context: &Self::FileContext,
        _file_attributes: u32,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        self.set_file_size(context, 0, false, file_info)
    }
}

pub struct MountedHost {
    host: FileSystemHost<NusaDiskFs>,
    drive: Arc<Drive>,
}

impl MountedHost {
    pub fn mount(
        config: &MountConfig,
        read_handle: VaultReadHandle,
        cache: Arc<CachedBlockReader>,
    ) -> Result<Self, VfsError> {
        Self::mount_limited(config, read_handle, cache, u64::MAX)
    }

    fn mount_limited(
        config: &MountConfig,
        read_handle: VaultReadHandle,
        cache: Arc<CachedBlockReader>,
        staging_limit: u64,
    ) -> Result<Self, VfsError> {
        let _init = ensure_winfsp_initialized()?;
        let drive = Arc::new(Drive::new(
            read_handle,
            cache,
            config.is_readonly(),
            staging_limit,
        )?);
        let fs = NusaDiskFs {
            drive: Arc::clone(&drive),
            volume_label: config.volume_label().to_owned(),
            security: owner_only_descriptor()
                .map_err(|err| VfsError::MountFailed(format!("drive permissions: {err}")))?,
        };

        let mut volume_params = VolumeParams::new();
        volume_params
            .sector_size(SECTOR_SIZE)
            .sectors_per_allocation_unit(1)
            .volume_creation_time(unix_to_win_filetime(drive.created_at))
            .volume_serial_number(0x4E55_5341)
            .file_info_timeout(1000)
            .case_sensitive_search(false)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .read_only_volume(config.is_readonly())
            // Tanpa ini Windows menunda `close` selama isinya masih di cache, dan
            // file baru tidak kunjung diunggah.
            .flush_and_purge_on_cleanup(true)
            .filesystem_name("NusaDisk");

        let mut host: FileSystemHost<NusaDiskFs> = FileSystemHost::new(volume_params, fs)
            .map_err(|err| VfsError::MountFailed(format!("FileSystemHost::new failed: {err}")))?;
        let mount_point = format!("{}:", config.drive_letter());
        host.mount(mount_point)
            .map_err(|err| VfsError::MountFailed(format!("WinFsp mount failed: {err}")))?;
        if let Err(err) = host.start() {
            host.unmount();
            return Err(VfsError::MountFailed(format!(
                "WinFsp dispatcher start failed: {err}"
            )));
        }

        info!(
            drive = %config.drive_letter(),
            label = %config.volume_label(),
            read_only = config.is_readonly(),
            "NusaDisk WinFsp drive mounted"
        );
        Ok(Self { host, drive })
    }

    pub fn unmount(mut self) {
        self.drive.stop();
        self.host.unmount();
        self.host.stop();
        info!("NusaDisk WinFsp drive unmounted");
    }
}

#[cfg(test)]
#[path = "tests/winfsp_fs.rs"]
mod tests;

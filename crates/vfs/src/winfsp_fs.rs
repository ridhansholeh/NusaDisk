//! Implementasi filesystem Windows `readonly` native berbasis WinFsp (`0.13`).
//!
//! Seluruh operasi metadata (`get_security_by_name`, `open`, `get_file_info`,
//! `read_directory`) dilayani 100% dari SQLite lokal (nol network call).
//! Pembacaan konten menggunakan [`CachedBlockReader`] + [`BotWorkerPool`].

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use nusadisk_core::VaultReadHandle;
use nusadisk_core::db::{FileExtentRecord, NodeKind, VaultDb};
use nusadisk_core::telegram::BlobTransport;
use tracing::{info, warn};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
};
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
    VolumeInfo, WideNameInfo as _,
};
use winfsp::host::{FileSystemHost, VolumeParams};
use winfsp::{FspError, FspInit, Result as FspResult, U16CStr};

use crate::cache::{CachedBlockReader, SequentialDetector};
use crate::path::{
    ResolvedNode, node_index_number, resolve_directory_entries, resolve_virtual_path,
    unix_to_win_filetime,
};
use crate::{MountConfig, VfsError};

const STATUS_END_OF_FILE: i32 = 0xC000_0011_u32 as i32;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;
const STATUS_MEDIA_WRITE_PROTECTED: i32 = 0xC000_00A2_u32 as i32;
const STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BA_u32 as i32;
const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103_u32 as i32;
const STATUS_UNEXPECTED_IO_ERROR: i32 = 0xC000_00E9_u32 as i32;

const SECTOR_SIZE: u16 = 4096;
const VIRTUAL_HEADROOM_BYTES: u64 = 1024 * 1024 * 1024 * 1024; // 1 TiB tampilan kapasitas

static WINFSP_INIT: OnceLock<Result<FspInit, String>> = OnceLock::new();

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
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

fn populate_file_info(
    info: &mut FileInfo,
    is_dir: bool,
    size_bytes: u64,
    created_at: i64,
    modified_at: i64,
    index_number: u64,
) {
    info.file_attributes = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY
    } else {
        FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_READONLY
    };
    info.reparse_tag = 0;
    info.file_size = if is_dir { 0 } else { size_bytes };
    info.allocation_size = if is_dir { 0 } else { align_up_4096(size_bytes) };
    let ctime = unix_to_win_filetime(created_at);
    let mtime = unix_to_win_filetime(modified_at);
    info.creation_time = ctime;
    info.last_access_time = mtime;
    info.last_write_time = mtime;
    info.change_time = mtime;
    info.index_number = index_number;
    info.hard_links = 0;
    info.ea_size = 0;
}

pub struct NusaFileContext {
    node_id: Option<String>,
    is_dir: bool,
    size_bytes: u64,
    created_at: i64,
    modified_at: i64,
    index_number: u64,
    extents: Vec<FileExtentRecord>,
    dir_buffer: DirBuffer,
    seq_detector: Mutex<SequentialDetector>,
}

pub struct NusaDiskFs {
    db: Mutex<VaultDb>,
    read_handle: VaultReadHandle,
    cache: Arc<CachedBlockReader>,
    volume_label: String,
    created_at: i64,
}

impl FileSystemContext for NusaDiskFs {
    type FileContext = NusaFileContext;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> FspResult<FileSecurity> {
        let path_str = file_name.to_string_lossy();
        let db = self
            .db
            .lock()
            .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;
        let resolved = resolve_virtual_path(&db, &path_str)
            .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;

        match resolved {
            Some(ResolvedNode::Root) => Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: 0,
                attributes: FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY,
            }),
            Some(ResolvedNode::Entry(entry)) => Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: 0,
                attributes: if entry.node.kind == NodeKind::Folder {
                    FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY
                } else {
                    FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_READONLY
                },
            }),
            None => Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND)),
        }
    }

    fn open(
        &self,
        file_name: &U16CStr,
        _create_options: u32,
        _granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> FspResult<Self::FileContext> {
        let path_str = file_name.to_string_lossy();
        let db = self
            .db
            .lock()
            .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;
        let resolved = resolve_virtual_path(&db, &path_str)
            .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;

        match resolved {
            Some(ResolvedNode::Root) => {
                let index_number = node_index_number(None);
                populate_file_info(
                    file_info.as_mut(),
                    true,
                    0,
                    self.created_at,
                    self.created_at,
                    index_number,
                );
                Ok(NusaFileContext {
                    node_id: None,
                    is_dir: true,
                    size_bytes: 0,
                    created_at: self.created_at,
                    modified_at: self.created_at,
                    index_number,
                    extents: Vec::new(),
                    dir_buffer: DirBuffer::new(),
                    seq_detector: Mutex::new(SequentialDetector::default()),
                })
            }
            Some(ResolvedNode::Entry(entry)) => {
                let is_dir = entry.node.kind == NodeKind::Folder;
                let extents = if is_dir {
                    Vec::new()
                } else {
                    db.get_file_extents(&entry.node.id)
                        .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?
                };
                let index_number = node_index_number(Some(&entry.node.id));
                populate_file_info(
                    file_info.as_mut(),
                    is_dir,
                    entry.node.size_bytes,
                    entry.node.created_at,
                    entry.node.modified_at,
                    index_number,
                );
                Ok(NusaFileContext {
                    node_id: Some(entry.node.id),
                    is_dir,
                    size_bytes: entry.node.size_bytes,
                    created_at: entry.node.created_at,
                    modified_at: entry.node.modified_at,
                    index_number,
                    extents,
                    dir_buffer: DirBuffer::new(),
                    seq_detector: Mutex::new(SequentialDetector::default()),
                })
            }
            None => Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND)),
        }
    }

    fn close(&self, _context: Self::FileContext) {}

    fn get_file_info(
        &self,
        context: &Self::FileContext,
        file_info: &mut FileInfo,
    ) -> FspResult<()> {
        populate_file_info(
            file_info,
            context.is_dir,
            context.size_bytes,
            context.created_at,
            context.modified_at,
            context.index_number,
        );
        Ok(())
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> FspResult<u32> {
        if !context.is_dir {
            return Err(FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY));
        }
        if let Ok(lock) = context.dir_buffer.acquire(marker.is_none(), None) {
            if marker.is_none() {
                let children = {
                    let db = self
                        .db
                        .lock()
                        .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;
                    db.list_children(context.node_id.as_deref())
                        .map_err(|_| FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?
                };
                let entries = resolve_directory_entries(children);

                for special in [".", ".."] {
                    let mut info = DirInfo::<255>::new();
                    populate_file_info(
                        info.file_info_mut(),
                        true,
                        0,
                        context.created_at,
                        context.modified_at,
                        context.index_number,
                    );
                    let _ = info.set_name(special);
                    let _ = lock.write(&mut info);
                }

                for entry in entries {
                    let mut info = DirInfo::<255>::new();
                    populate_file_info(
                        info.file_info_mut(),
                        entry.node.kind == NodeKind::Folder,
                        entry.node.size_bytes,
                        entry.node.created_at,
                        entry.node.modified_at,
                        node_index_number(Some(&entry.node.id)),
                    );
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
        if context.is_dir {
            return Err(FspError::NTSTATUS(STATUS_FILE_IS_A_DIRECTORY));
        }
        if offset >= context.size_bytes || buffer.is_empty() {
            return Err(FspError::NTSTATUS(STATUS_END_OF_FILE));
        }
        let session = self
            .read_handle
            .session()
            .ok_or(FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;
        let channel = session
            .channel
            .ok_or(FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))?;

        let remaining = context.size_bytes.saturating_sub(offset) as usize;
        let to_read = buffer.len().min(remaining);
        let rt_handle = self.read_handle.rt_handle().clone();
        let transport: Arc<dyn BlobTransport> = session.transport;
        let root_key = session.root_key;
        let cache = Arc::clone(&self.cache);

        let bytes = rt_handle.block_on(cache.read_range(
            &context.extents,
            |blob_id| {
                let db = self
                    .db
                    .lock()
                    .map_err(|_| "database mutex poisoned".to_owned())?;
                db.get_blob(blob_id).map_err(|err| err.to_string())
            },
            transport,
            &root_key,
            &channel,
            offset,
            to_read,
            Some(&context.seq_detector),
            Some(&rt_handle),
        ));

        match bytes {
            Ok(data) => {
                let count = data.len().min(buffer.len());
                buffer[..count].copy_from_slice(&data[..count]);
                Ok(count as u32)
            }
            Err(err) => {
                warn!(offset, to_read, ?err, "VFS block read failed");
                Err(FspError::NTSTATUS(STATUS_UNEXPECTED_IO_ERROR))
            }
        }
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> FspResult<()> {
        let used = self
            .db
            .lock()
            .ok()
            .and_then(|db| db.total_active_file_bytes().ok())
            .unwrap_or(0);
        out_volume_info.total_size = used.saturating_add(VIRTUAL_HEADROOM_BYTES);
        out_volume_info.free_size = 0;
        out_volume_info.set_volume_label(&self.volume_label);
        Ok(())
    }

    fn create(
        &self,
        _file_name: &U16CStr,
        _create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        _file_info: &mut OpenFileInfo,
    ) -> FspResult<Self::FileContext> {
        Err(FspError::NTSTATUS(STATUS_MEDIA_WRITE_PROTECTED))
    }

    fn write(
        &self,
        _context: &Self::FileContext,
        _buffer: &[u8],
        _offset: u64,
        _write_to_eof: bool,
        _constrained_io: bool,
        _file_info: &mut FileInfo,
    ) -> FspResult<u32> {
        Err(FspError::NTSTATUS(STATUS_MEDIA_WRITE_PROTECTED))
    }

    fn set_basic_info(
        &self,
        _context: &Self::FileContext,
        _file_attributes: u32,
        _creation_time: u64,
        _last_access_time: u64,
        _last_write_time: u64,
        _last_change_time: u64,
        _file_info: &mut FileInfo,
    ) -> FspResult<()> {
        Err(FspError::NTSTATUS(STATUS_MEDIA_WRITE_PROTECTED))
    }

    fn set_file_size(
        &self,
        _context: &Self::FileContext,
        _new_size: u64,
        _set_allocation_size: bool,
        _file_info: &mut FileInfo,
    ) -> FspResult<()> {
        Err(FspError::NTSTATUS(STATUS_MEDIA_WRITE_PROTECTED))
    }

    fn rename(
        &self,
        _context: &Self::FileContext,
        _file_name: &U16CStr,
        _new_file_name: &U16CStr,
        _replace_if_exists: bool,
    ) -> FspResult<()> {
        Err(FspError::NTSTATUS(STATUS_MEDIA_WRITE_PROTECTED))
    }

    fn set_delete(
        &self,
        _context: &Self::FileContext,
        _file_name: &U16CStr,
        _delete_file: bool,
    ) -> FspResult<()> {
        Err(FspError::NTSTATUS(STATUS_MEDIA_WRITE_PROTECTED))
    }

    fn overwrite(
        &self,
        _context: &Self::FileContext,
        _file_attributes: u32,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _file_info: &mut FileInfo,
    ) -> FspResult<()> {
        Err(FspError::NTSTATUS(STATUS_MEDIA_WRITE_PROTECTED))
    }
}

pub struct MountedHost {
    host: FileSystemHost<NusaDiskFs>,
}

impl MountedHost {
    pub fn mount(
        config: &MountConfig,
        read_handle: VaultReadHandle,
        cache: Arc<CachedBlockReader>,
    ) -> Result<Self, VfsError> {
        let _init = ensure_winfsp_initialized()?;
        let db =
            VaultDb::open(read_handle.db_path()).map_err(|err| VfsError::Io(err.to_string()))?;

        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let fs = NusaDiskFs {
            db: Mutex::new(db),
            read_handle,
            cache,
            volume_label: config.volume_label().to_owned(),
            created_at,
        };

        let mut volume_params = VolumeParams::new();
        volume_params
            .sector_size(SECTOR_SIZE)
            .sectors_per_allocation_unit(1)
            .volume_creation_time(unix_to_win_filetime(created_at))
            .volume_serial_number(0x4E55_5341)
            .file_info_timeout(1000)
            .case_sensitive_search(false)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .read_only_volume(true)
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
            "NusaDisk WinFsp readonly drive mounted"
        );
        Ok(Self { host })
    }

    pub fn unmount(mut self) {
        self.host.unmount();
        self.host.stop();
        info!("NusaDisk WinFsp readonly drive unmounted");
    }
}

//! File options for local state. Windows files inherit their directory's ACL.
use std::fs::{DirBuilder, Metadata, OpenOptions};
use std::io;
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

pub fn create_dir(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path)
}

pub fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    options
}

pub fn regular_file(meta: &Metadata) -> bool {
    meta.is_file() && private(meta, false)
}

pub fn directory(meta: &Metadata) -> bool {
    meta.is_dir() && private(meta, true)
}

#[cfg(unix)]
fn private(meta: &Metadata, directory: bool) -> bool {
    let mode = meta.permissions().mode();
    if directory {
        mode & 0o077 == 0
    } else {
        mode & 0o777 == 0o600
    }
}

#[cfg(windows)]
fn private(meta: &Metadata, _: bool) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

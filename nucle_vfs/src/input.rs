//! Files that a command is told to read.
//!
//! A path can be something that is no file: a folder, or a device. Windows opens
//! the console for `CON` and waits for somebody to type, and `/dev/zero` never
//! ends. Both are refused. A pipe is read, since a shell gives those as files.

use std::io::{Error, ErrorKind, Result};
use std::path::Path;

/// The bytes of the file at `path`.
pub fn read(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let path = path.as_ref();
    check(path)?;
    std::fs::read(path)
}

/// Its text.
pub fn read_to_string(path: impl AsRef<Path>) -> Result<String> {
    let path = path.as_ref();
    check(path)?;
    std::fs::read_to_string(path)
}

fn check(path: &Path) -> Result<()> {
    let device = || Error::new(ErrorKind::InvalidInput, "it is a device, and not a file");
    match std::fs::metadata(path) {
        Ok(it) if it.is_dir() => Err(Error::new(ErrorKind::IsADirectory, "it is a folder, and not a file")),
        #[cfg(unix)]
        Ok(it) if std::os::unix::fs::FileTypeExt::is_fifo(&it.file_type()) => Ok(()),
        Ok(it) => it.is_file().then_some(()).ok_or_else(device),
        // Windows has nothing to say about one: "Incorrect function" for `NUL`,
        // and for `CON` "The parameter is incorrect".
        Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(1 | 87)) => Err(device()),
        Err(e) => Err(e),
    }
}

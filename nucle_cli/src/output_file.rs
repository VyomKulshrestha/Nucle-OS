//! Files that commands write their result into, by one rule: a file that is
//! already there is replaced only with `--force` (`decode` and `hardware
//! export` always replace it), and one that a pool or a block-device image is
//! kept in never is.

use std::path::Path;

/// Where to write, and whether a file there may be replaced.
#[derive(Debug, Clone, Copy)]
pub struct OutputFile<'a> {
    pub path: &'a Path,
    pub force: bool,
}

impl<'a> OutputFile<'a> {
    pub fn new(path: &'a str, force: bool) -> Self {
        Self { path: Path::new(path), force }
    }

    fn taken(&self) -> String {
        format!("'{}' already exists; use --force to replace it", self.path.display())
    }

    /// Whether the file could be written, for a command to ask before it does
    /// the work.
    pub fn check(&self) -> Result<(), String> {
        if nucle_vfs::pool_files::is_pool_file(self.path) {
            return Err(format!("'{}' is one of the files a pool is kept in; write to another file", self.path.display()));
        }
        if nucle_blockdev::is_image_file(self.path) {
            return Err(format!("'{}' is one of the files a block-device image is kept in; write to another file", self.path.display()));
        }
        // Something other than a file, such as /dev/stdout, is not replaced
        // by writing to it.
        if !self.force && self.path.is_file() {
            return Err(self.taken());
        }
        Ok(())
    }

    /// Writes the file, flushed to the disk. One that was made since
    /// [`Self::check`] is still not replaced without `--force`.
    pub fn write(&self, bytes: &[u8]) -> Result<(), String> {
        self.check()?;
        let written = if self.force || self.path.exists() {
            nucle_durable::write_atomic(self.path, bytes)
        } else {
            nucle_durable::write_new(self.path, bytes)
        };
        written.map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => self.taken(),
            _ => format!("could not write '{}': {e}", self.path.display()),
        })
    }
}

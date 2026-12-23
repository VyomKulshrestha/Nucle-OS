//! Block-device images on disk, shared by both backends.
//!
//! An image is one JSON file holding the whole simulated medium. Each save
//! is flushed, carries a checksum, and keeps the image it replaces (see
//! [`nucle_durable`]). A block write changes one block and saves them all, so
//! two of them at once must not each start from the same image: [`update`]
//! holds the image's lock from loading it to saving it, and [`save`] refuses
//! to replace an image that has changed since it was loaded.

use nucle_durable::{Current, Loaded, Problem};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// What a device knows about the image it was loaded from.
#[derive(Debug, Default)]
pub(crate) struct Origin {
    /// Saves the image had seen when it was loaded or last saved; 0 for a
    /// device that has never been in a file.
    saves: AtomicU64,
    recovery_notice: Option<String>,
}

impl Origin {
    pub fn recovery_notice(&self) -> Option<&str> {
        self.recovery_notice.as_deref()
    }
}

/// A device that is kept in an image file.
pub(crate) trait Stored: Sized {
    /// The image as pretty-printed JSON, `saves` included.
    fn to_json(&self, saves: u64) -> Result<String, String>;
    /// The device in an image, checked against its own dimensions.
    fn from_json(bytes: &[u8]) -> Result<Self, String>;
    fn origin(&self) -> &Origin;
    fn origin_mut(&mut self) -> &mut Origin;
}

/// The fields every image has.
#[derive(Deserialize)]
struct ImageHeader {
    backend: String,
    #[serde(default)]
    saves: u64,
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    path.with_file_name(name)
}

fn header(path: &Path) -> Result<Option<Loaded<ImageHeader>>, String> {
    nucle_durable::load(path, |bytes| serde_json::from_slice(bytes).map_err(|e| format!("it does not parse as a device image: {e}")))
        .map_err(|e| format!("failed to read the device image: {e}"))
}

pub(crate) fn backend(path: &Path) -> Result<&'static str, String> {
    let header = header(path)?.ok_or_else(|| missing(path))?.value;
    match header.backend.as_str() {
        "synthesis-array" => Ok("synthesis-array"),
        "rewritable-nanopore" => Ok("rewritable-nanopore"),
        other => Err(format!("unsupported block-device backend '{other}' in '{}'", path.display())),
    }
}

fn missing(path: &Path) -> String {
    format!("failed to read the device image: there is no '{}'", path.display())
}

pub(crate) fn load<D: Stored>(path: &Path) -> Result<D, String> {
    let read = || -> Result<Loaded<D>, String> {
        nucle_durable::load(path, D::from_json).map_err(|e| format!("failed to read the device image: {e}"))?.ok_or_else(|| missing(path))
    };
    let mut loaded = read()?;
    if loaded.problem.is_some() {
        // A save under way can leave an instant with no current file.
        loaded = nucle_durable::locked(&lock_path(path), read).unwrap_or(loaded);
    }
    Ok(with_notice(loaded))
}

fn with_notice<D: Stored>(loaded: Loaded<D>) -> D {
    let mut device = loaded.value;
    device.origin_mut().recovery_notice = loaded.problem.map(|problem| match problem {
        Problem::Previous(why) => format!("{why}. This is the copy of the write before it; what the last write changed is lost."),
        Problem::Unverified(why) => format!("{why}. There is no good copy of it, so this is the damaged image; some blocks may not read back, or read back wrong."),
    });
    device
}

/// Writes the image, on the word of the caller that it holds the lock.
fn write<D: Stored>(device: &D, path: &Path, saves: u64, current: Current) -> Result<(), String> {
    let json = device.to_json(saves)?;
    nucle_durable::save(path, &nucle_durable::seal(&json), current)
        .map_err(|e| format!("failed to write device image '{}': {e}", path.display()))?;
    device.origin().saves.store(saves, Ordering::Relaxed);
    Ok(())
}

fn make_directory(path: &Path) -> Result<(), String> {
    match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create device directory '{}': {e}", parent.display())),
        None => Ok(()),
    }
}

/// Saves a device that was loaded from `path`, refusing if the image has
/// changed since. One that was made with `new` replaces whatever is there.
pub(crate) fn save<D: Stored>(device: &D, path: &Path) -> Result<(), String> {
    let loaded_at = device.origin().saves.load(Ordering::Relaxed);
    if loaded_at == 0 {
        return create(device, path, true);
    }
    make_directory(path)?;
    nucle_durable::locked(&lock_path(path), || {
        let on_disk = header(path)?;
        let found = on_disk.as_ref().map_or(0, |h| h.value.saves.max(1));
        if found != loaded_at {
            return Err(format!(
                "device image '{}' was changed by another process since this one opened it (save {found}, expected {loaded_at}) -- retry the command",
                path.display()
            ));
        }
        let current = on_disk.as_ref().map_or(Current::Good, Loaded::current);
        write(device, path, next(loaded_at, current), current)
    })
}

/// The number of the save after `saves`. The save lost with a damaged image
/// had the next one, so that is not used again.
fn next(saves: u64, current: Current) -> u64 {
    saves + if current == Current::Damaged { 2 } else { 1 }
}

/// Starts a new image. What was there is not kept as a copy to fall back on:
/// it is another disk.
pub(crate) fn create<D: Stored>(device: &D, path: &Path, replace: bool) -> Result<(), String> {
    make_directory(path)?;
    nucle_durable::locked(&lock_path(path), || {
        let previous = nucle_durable::previous_path(path);
        if !replace && (path.exists() || previous.exists()) {
            return Err(format!("image '{}' already exists", path.display()));
        }
        nucle_durable::write_atomic(path, &nucle_durable::seal(&device.to_json(1)?))
            .map_err(|e| format!("failed to write device image '{}': {e}", path.display()))?;
        for stale in [previous, nucle_durable::damaged_path(path)] {
            let _ = std::fs::remove_file(stale);
        }
        device.origin().saves.store(1, Ordering::Relaxed);
        Ok(())
    })
}

/// Loads the image, changes it and saves it, with no other process able to
/// do so in between. Nothing is saved if `change` fails.
pub(crate) fn update<D: Stored, T>(path: &Path, change: impl FnOnce(&mut D) -> Result<T, String>) -> Result<T, String> {
    if !path.exists() && !nucle_durable::previous_path(path).exists() {
        return Err(missing(path));
    }
    nucle_durable::locked(&lock_path(path), || {
        let loaded = nucle_durable::load(path, D::from_json).map_err(|e| format!("failed to read the device image: {e}"))?.ok_or_else(|| missing(path))?;
        let current = loaded.current();
        let mut device = with_notice(loaded);
        let done = change(&mut device)?;
        let saves = device.origin().saves.load(Ordering::Relaxed);
        write(&device, path, next(saves, current), current)?;
        Ok(done)
    })
}

/// An origin for a device just read from an image that had seen `saves`.
/// Images from before saves were counted have 0 and count as one save.
pub(crate) fn origin_at(saves: u64) -> Origin {
    Origin { saves: AtomicU64::new(saves.max(1)), recovery_notice: None }
}

#[cfg(test)]
mod tests {
    use crate::{BlockDevice, SynthesisArrayBlockDevice, SynthesisArrayConfig};

    /// Library users who load, change and save on their own are not under
    /// the lock in between, so the second to save is refused.
    #[test]
    fn a_save_over_another_processes_save_is_refused() {
        let dir = std::env::temp_dir().join(format!("nucle_blockdev_conflict_{}", std::process::id()));
        let path = dir.join("disk.json");
        let mut config = SynthesisArrayConfig::new(16, 4);
        config.write_latency = std::time::Duration::ZERO;
        SynthesisArrayBlockDevice::new(config).save(&path).unwrap();

        let mut first = SynthesisArrayBlockDevice::load(&path).unwrap();
        let mut second = SynthesisArrayBlockDevice::load(&path).unwrap();
        first.write_block(0, &[1; 16]).unwrap();
        second.write_block(1, &[2; 16]).unwrap();
        first.save(&path).unwrap();
        let err = second.save(&path).unwrap_err();
        assert!(err.contains("changed by another process"), "{err}");
        // The one that saved can go on.
        first.write_block(2, &[3; 16]).unwrap();
        first.save(&path).unwrap();
        let now = SynthesisArrayBlockDevice::load(&path).unwrap();
        assert_eq!((now.written_blocks(), now.read_block(0).unwrap()), (2, vec![1; 16]));
        // A change that fails is not saved.
        let failed = crate::update_image(&path, |device| device.write_block(9, &[0; 16]).map_err(|e| e.to_string()));
        assert!(failed.unwrap_err().contains("out of range"));
        assert_eq!(SynthesisArrayBlockDevice::load(&path).unwrap().written_blocks(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

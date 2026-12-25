//! Block-device images on disk, shared by both backends.
//!
//! An image is one JSON file holding the whole simulated medium. Each save
//! is flushed, carries a checksum, and keeps the image it replaces (see
//! [`nucle_durable`]). A block write changes one block and saves them all, so
//! two of them at once must not each start from the same image: [`update`]
//! holds the image's lock from loading it to saving it, and [`save`] refuses
//! to replace an image that has changed since it was loaded.

use crate::support::{PackedGroups, StoredGroups};
use nucle_durable::{Current, Loaded, Problem, Unusable};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The image format every release reads: its blocks are ternary strands.
const TERNARY_BLOCKS: u32 = 1;
/// The format of an image that holds a HEDGES block. Releases up to v0.1.98
/// know neither a block's `layout` nor its `checksum`. They would read it as
/// ternary strands, and drop both fields for good when they save the image
/// for some other block. They refuse a version other than 1.
const HEDGES_BLOCKS: u32 = 2;

/// The blocks of an image as version 1 has them, with every base on its own.
type Blocks = Vec<Option<StoredGroups>>;
/// And as version 2 has them.
type PackedBlocks = Vec<Option<PackedGroups>>;

/// The lowest format version that says all there is to know about `blocks`,
/// and its `blocks` and `packed_blocks`. Version 2 has `blocks` too, empty:
/// older releases parse the whole image before they look at its version, and
/// could not say what is wrong with it otherwise.
pub(crate) fn blocks_to_save(blocks: &[Option<StoredGroups>]) -> (u32, Blocks, PackedBlocks) {
    if blocks.iter().flatten().any(StoredGroups::is_hedges) {
        (HEDGES_BLOCKS, Vec::new(), blocks.iter().map(|block| block.as_ref().map(StoredGroups::pack)).collect())
    } else {
        (TERNARY_BLOCKS, blocks.to_vec(), Vec::new())
    }
}

/// The blocks of an image, whichever way it has them, for a device that keeps
/// `coverage_depth` copies of a strand.
pub(crate) fn saved_blocks(blocks: Blocks, packed: PackedBlocks, coverage_depth: u32) -> Result<Blocks, String> {
    if packed.is_empty() {
        return Ok(blocks);
    }
    packed.into_iter().map(|block| block.map(|block| block.unpack(coverage_depth)).transpose()).collect()
}

pub(crate) fn parse<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, Unusable> {
    serde_json::from_slice(bytes).map_err(|e| Unusable::does_not_parse(bytes, "a device image", &e))
}

/// The version of an image, refused if it is one this release cannot read.
pub(crate) fn check_version(bytes: &[u8]) -> Result<(), Unusable> {
    #[derive(Deserialize)]
    struct Version {
        format_version: u32,
    }
    let Version { format_version } = parse(bytes)?;
    match format_version {
        TERNARY_BLOCKS | HEDGES_BLOCKS => Ok(()),
        0 => Err("unsupported image version 0".to_string().into()),
        later => Err(Unusable::Foreign(format!("it is a version {later} image, from a later release than this one, which reads up to version {HEDGES_BLOCKS}"))),
    }
}

/// What a device knows about the image it was loaded from.
#[derive(Debug, Default)]
pub(crate) struct Origin {
    /// Fingerprint of the image when it was loaded or last saved; none for a
    /// device that has never been in a file. A counter in the image would
    /// not do: an older release saves the image without it.
    image: Mutex<Option<String>>,
    recovery_notice: Option<String>,
    /// Whether the image is damaged, and this is the copy of an earlier one or
    /// what can still be read of it.
    image_is_damaged: bool,
    /// Blocks that can hold what was in them before they were last written: an
    /// older copy of the image was opened once, and they have not been written
    /// since. Which block the lost write was to is not known.
    may_be_old: BTreeSet<u64>,
}

impl Origin {
    /// For a device just read from an image of these bytes.
    pub fn of(bytes: &[u8]) -> Self {
        Self { image: Mutex::new(Some(nucle_durable::fingerprint(bytes))), ..Self::default() }
    }

    /// With what the image says of its blocks.
    pub fn with_old_blocks(mut self, may_be_old: Vec<u64>) -> Self {
        self.recovery_notice = (!may_be_old.is_empty()).then(|| {
            format!(
                "This image was damaged once and goes on from the copy of the write before it. {} of its blocks have not been written since and may be older than what was \
                 last written to them. Writing them again settles it",
                may_be_old.len()
            )
        });
        self.may_be_old = may_be_old.into_iter().collect();
        self
    }

    pub fn old_blocks(&self) -> Vec<u64> {
        self.may_be_old.iter().copied().collect()
    }

    pub fn may_be_old(&self, lba: u64) -> bool {
        self.image_is_damaged || self.may_be_old.contains(&lba)
    }

    pub fn is_written(&mut self, lba: u64) {
        self.may_be_old.remove(&lba);
    }

    fn image(&self) -> Option<String> {
        self.image.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn is_now(&self, bytes: &[u8]) {
        *self.image.lock().unwrap_or_else(|e| e.into_inner()) = Some(nucle_durable::fingerprint(bytes));
    }

    pub fn recovery_notice(&self) -> Option<&str> {
        self.recovery_notice.as_deref()
    }
}

/// A device that is kept in an image file.
pub(crate) trait Stored: Sized {
    /// The image as JSON.
    fn to_json(&self) -> Result<String, String>;
    /// The device in an image, checked against its own dimensions.
    fn from_json(bytes: &[u8]) -> Result<Self, Unusable>;
    fn origin(&self) -> &Origin;
    fn origin_mut(&mut self) -> &mut Origin;
    /// The blocks that have been written and can be written again.
    fn rewritable_blocks(&self) -> Vec<u64>;
}

/// The fields every image has.
#[derive(Deserialize)]
struct ImageHeader {
    backend: String,
    #[serde(skip)]
    image: String,
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    path.with_file_name(name)
}

fn header(path: &Path) -> Result<Option<Loaded<ImageHeader>>, String> {
    nucle_durable::load_rewritten(path, rewritten, |bytes| {
        check_version(bytes)?;
        let header: ImageHeader = parse(bytes)?;
        Ok(ImageHeader { image: nucle_durable::fingerprint(bytes), ..header })
    })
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

pub(crate) fn is_image_file(path: &Path) -> bool {
    // Follow links, and on Windows take `Disk.IMG` for the file it is.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return false };
    let mut image = name;
    while let Some((before, suffix)) = image.rsplit_once('.') {
        let is_number_of_a_damaged_one = suffix.bytes().all(|b| b.is_ascii_digit()) && before.to_ascii_lowercase().ends_with(".damaged");
        if !["previous", "damaged", "lock", "tmp"].contains(&suffix.to_ascii_lowercase().as_str()) && !is_number_of_a_damaged_one {
            break;
        }
        image = before;
    }
    let image = path.with_file_name(image);
    looks_like_an_image(&image) || looks_like_an_image(&nucle_durable::previous_path(&image))
}

/// Whether a file begins as every image does, without reading all of it.
fn looks_like_an_image(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(1024).read_to_end(&mut head));
    let head = String::from_utf8_lossy(&head);
    read.is_ok() && head.starts_with('{') && ["\"format_version\"", "\"backend\"", "\"block_size\""].iter().all(|field| head.contains(field))
}

fn missing(path: &Path) -> String {
    format!("failed to read the device image: there is no '{}'", path.display())
}

pub(crate) fn load<D: Stored>(path: &Path) -> Result<D, String> {
    let read = || -> Result<Loaded<D>, String> {
        nucle_durable::load_rewritten(path, rewritten, D::from_json).map_err(|e| format!("failed to read the device image: {e}"))?.ok_or_else(|| missing(path))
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
    let Some(problem) = loaded.problem else { return device };
    let old = device.rewritable_blocks();
    let origin = device.origin_mut();
    origin.image_is_damaged = true;
    origin.may_be_old.extend(old);
    origin.recovery_notice = Some(match problem {
        Problem::Previous(why) => format!("{why}. This is the copy of the write before it; what was written since is lost."),
        Problem::Unverified(why) => format!("{why}. There is no good copy of it, so this is the damaged image; some blocks may not read back, or read back wrong."),
    });
    device
}

/// The image's bytes. The seal goes on a line of its own.
fn sealed<D: Stored>(device: &D) -> Result<Vec<u8>, String> {
    Ok(nucle_durable::seal(&device.to_json()?.replacen('{', "{\n", 1)))
}

/// An image without its checksum as it is saved now.
fn rewritten(json: &[u8]) -> Option<Vec<u8>> {
    fn again<D: Stored>(json: &[u8]) -> Option<Vec<u8>> {
        sealed(&D::from_json(json).ok()?).ok()
    }
    match parse::<ImageHeader>(json).ok()?.backend.as_str() {
        "synthesis-array" => again::<crate::SynthesisArrayBlockDevice>(json),
        "rewritable-nanopore" => again::<crate::RewritableNanoporeBlockDevice>(json),
        _ => None,
    }
}

/// Writes the image, on the word of the caller that it holds the lock.
fn write<D: Stored>(device: &D, path: &Path, current: Current) -> Result<(), String> {
    let bytes = sealed(device)?;
    nucle_durable::save(path, &bytes, current).map_err(|e| format!("failed to write device image '{}': {e}", path.display()))?;
    device.origin().is_now(&bytes);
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
    let Some(ours) = device.origin().image() else {
        return create(device, path, true);
    };
    make_directory(path)?;
    nucle_durable::locked(&lock_path(path), || {
        let on_disk = header(path)?;
        if on_disk.as_ref().is_none_or(|header| header.value.image != ours) {
            return Err(format!(
                "device image '{}' was changed by another process since this one opened it -- retry the command",
                path.display()
            ));
        }
        write(device, path, on_disk.as_ref().map_or(Current::Good, Loaded::current))
    })
}

/// Starts a new image. What was there is not kept as a copy to fall back on:
/// it is another disk.
pub(crate) fn create<D: Stored>(device: &D, path: &Path, replace: bool) -> Result<(), String> {
    make_directory(path)?;
    nucle_durable::locked(&lock_path(path), || {
        let previous = nucle_durable::previous_path(path);
        if !replace && path.exists() {
            return Err(format!("image '{}' already exists", path.display()));
        }
        // An image has files of these names, and what has one now is not its.
        let theirs = [previous.clone()].into_iter().chain(nucle_durable::leftovers(path)).find(|beside| !replace && beside.exists());
        if let Some(theirs) = theirs {
            return Err(format!("no image '{}' was made, because it keeps files of its own beside it, and '{}' already exists", path.display(), theirs.display()));
        }
        let bytes = sealed(device)?;
        nucle_durable::write_atomic(path, &bytes)
            .map_err(|e| format!("failed to write device image '{}': {e}", path.display()))?;
        for stale in [previous].into_iter().chain(nucle_durable::damaged_paths(path)) {
            let _ = std::fs::remove_file(stale);
        }
        device.origin().is_now(&bytes);
        Ok(())
    })
}

/// Loads the image, changes it and saves it, with no other process able to
/// do so in between. Nothing is saved if `change` fails.
pub(crate) fn update<D: Stored, T>(path: &Path, change: impl FnOnce(&mut D) -> Result<T, String>) -> Result<T, String> {
    under_lock(path, |device, current| {
        let done = change(device)?;
        write(device, path, current)?;
        Ok(done)
    })
}

/// Loads the image and gives it to `change` with what is to become of the file
/// it is in, while no other process can save it.
fn under_lock<D: Stored, T>(path: &Path, change: impl FnOnce(&mut D, Current) -> Result<T, String>) -> Result<T, String> {
    if !path.exists() && !nucle_durable::previous_path(path).exists() {
        return Err(missing(path));
    }
    nucle_durable::locked(&lock_path(path), || {
        let loaded = nucle_durable::load_rewritten(path, rewritten, D::from_json).map_err(|e| format!("failed to read the device image: {e}"))?.ok_or_else(|| missing(path))?;
        let current = loaded.current();
        change(&mut with_notice(loaded), current)
    })
}

/// Loads the image, reads from it and saves it, or only reads if it cannot
/// be locked or saved: then the second value says why. An older copy that was
/// opened in the place of a damaged image is not saved: to read is no reason to
/// give up the damaged one, and the next read has to know of it too.
pub(crate) fn read_and_save<D: Stored, T>(path: &Path, read: impl FnOnce(&D) -> T) -> Result<(T, Option<String>), String> {
    let mut read = Some(read);
    let mut done = None;
    let saved = under_lock(path, |device: &mut D, current| {
        done = read.take().map(|read| read(device));
        match current {
            Current::Good => write(device, path, current),
            Current::Damaged => Err("the image is damaged, and a read does not put the copy of an earlier one in its place".to_string()),
        }
    });
    match (done, saved) {
        (Some(value), saved) => Ok((value, saved.err())),
        (None, Err(why)) => {
            let device = load(path)?;
            Ok((read.take().expect("nothing was read")(&device), Some(why)))
        }
        (None, Ok(())) => unreachable!("an update runs what it is given"),
    }
}

#[cfg(test)]
mod tests {
    use crate::{BlockDevice, RewritableNanoporeBlockDevice, RewritableNanoporeConfig, SynthesisArrayBlockDevice, SynthesisArrayConfig};
    use serde_json::Value;
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nucle_blockdev_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn array(blocks: u64) -> SynthesisArrayBlockDevice {
        let mut config = SynthesisArrayConfig::new(16, blocks);
        config.write_latency = std::time::Duration::ZERO;
        SynthesisArrayBlockDevice::new(config)
    }

    fn nanopore(blocks: u64) -> RewritableNanoporeBlockDevice {
        let mut config = RewritableNanoporeConfig::new(16, blocks);
        config.op_latency = std::time::Duration::ZERO;
        RewritableNanoporeBlockDevice::new(config)
    }

    fn json(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// The blocks of an image with every base on its own, as images had them.
    fn unpacked(image: &Value) -> Value {
        let strands = |groups: &Value| -> Vec<Vec<Value>> {
            let copies = |copies: &Value| {
                let bases: Vec<String> = copies[1].as_str().unwrap().chars().map(String::from).collect();
                vec![serde_json::json!({ "bases": bases }); copies[0].as_u64().unwrap() as usize]
            };
            groups.as_array().unwrap().iter().map(|group| group.as_array().unwrap().iter().flat_map(copies).collect()).collect()
        };
        let Some(blocks) = image["packed_blocks"].as_array() else { return image["blocks"].clone() };
        let block = |block: &Value| {
            let mut unpacked = block.clone();
            unpacked["data_groups"] = strands(&block["data_groups"]).into();
            unpacked["parity_groups"] = strands(&block["parity_groups"]).into();
            unpacked
        };
        blocks.iter().map(|b| if b.is_null() { Value::Null } else { block(b) }).collect()
    }

    /// The image as v0.1.98 saves it: with the fields it knows and no more.
    fn save_as_v0_1_98(path: &Path, mut image: Value) {
        image["blocks"] = unpacked(&image);
        let known = |object: &mut Value, fields: &[&str]| object.as_object_mut().unwrap().retain(|key, _| fields.contains(&key.as_str()));
        known(&mut image, &["format_version", "backend", "config", "blocks", "write_generation", "read_counter"]);
        for block in image["blocks"].as_array_mut().unwrap().iter_mut().filter(|b| !b.is_null()) {
            known(block, &["data_groups", "parity_groups", "original_size"]);
        }
        image["format_version"] = 1.into();
        std::fs::write(path, serde_json::to_vec_pretty(&image).unwrap()).unwrap();
    }

    /// An image that is whole and lacks a field is not one this release wrote,
    /// and not a damaged one. The older copy would hide the last write, and
    /// the next one would replace it.
    #[test]
    fn an_image_that_lacks_a_field_is_refused_and_left_as_it_is() {
        let path = scratch("lacks_a_field").join("disk.json");
        let mut array = array(2);
        for lba in [0, 1] {
            array.write_block(lba, &[7; 16]).unwrap();
            array.save(&path).unwrap();
        }
        let previous = std::fs::read(nucle_durable::previous_path(&path)).unwrap();
        for (of, field) in [("", "format_version"), ("", "backend"), ("", "config"), ("/config", "block_size"), ("/packed_blocks/0", "original_size")] {
            let mut image = json(&nucle_durable::previous_path(&path));
            image.as_object_mut().unwrap().remove("sha256");
            assert!(image.pointer_mut(of).unwrap().as_object_mut().unwrap().remove(field).is_some(), "{field}");
            let image = image.to_string();
            let sealed = nucle_durable::seal_with(image.len(), |out| out.write_all(image.as_bytes())).unwrap();
            for bytes in [image.into_bytes(), sealed] {
                std::fs::write(&path, &bytes).unwrap();
                for err in [
                    SynthesisArrayBlockDevice::load(&path).err().map(|e| e.to_string()),
                    crate::update_image(&path, |device| device.write_block(0, &[9; 16]).map_err(|e| e.to_string())).err(),
                ] {
                    let err = err.unwrap_or_else(|| panic!("without {field} it was opened"));
                    assert!(err.contains(&format!("missing field `{field}`")) && err.contains("disk.json.previous"), "{field}: {err}");
                }
                assert!(std::fs::read(&path).unwrap() == bytes && std::fs::read(nucle_durable::previous_path(&path)).unwrap() == previous, "{field}");
            }
        }
    }

    /// The checksum of an image with CRLF at the ends of its lines was not looked at.
    #[test]
    fn an_image_is_held_to_its_checksum_however_its_lines_end() {
        use crate::ImageDevice;
        let path = scratch("crlf").join("disk.json");
        let mut array = array(2);
        for lba in [0, 1] {
            array.write_block(lba, &[7; 16]).unwrap();
            array.save(&path).unwrap();
        }
        let as_text = String::from_utf8(std::fs::read(&path).unwrap()).unwrap().replace('\n', "\r\n");
        std::fs::write(&path, &as_text).unwrap();
        let whole = SynthesisArrayBlockDevice::load(&path).unwrap();
        assert!(whole.recovery_notice().is_none() && whole.read_block(1).unwrap() == [7; 16]);
        assert!(crate::persistence::is_image_file(&path));

        // One base of a strand is another.
        let is_base = |c: char| "ACGT".contains(c);
        let at = (0..as_text.len()).find(|&i| as_text.is_char_boundary(i) && as_text[i..].chars().take(40).filter(|&c| is_base(c)).count() == 40).unwrap() + 20;
        let base = if &as_text[at..=at] == "C" { "A" } else { "C" };
        let damaged = format!("{}{base}{}", &as_text[..at], &as_text[at + 1..]);
        std::fs::write(&path, damaged).unwrap();
        let notice = SynthesisArrayBlockDevice::load(&path).unwrap().recovery_notice().map(str::to_string);
        assert!(notice.as_ref().is_some_and(|notice| notice.contains("checksum")), "{notice:?}");

        // Written anew by another program, with its fields sorted.
        let anew = serde_json::from_str::<Value>(&as_text).unwrap().to_string();
        std::fs::write(&path, &anew).unwrap();
        let image = SynthesisArrayBlockDevice::load(&path).unwrap();
        assert!(image.recovery_notice().is_none() && image.read_block(1).unwrap() == [7; 16]);
        image.save(&path).unwrap();
        std::fs::write(&path, anew.replacen("\"capacity_blocks\":2", "\"capacity_blocks\":2.0", 1).replacen("\"original_size\":16", "\"original_size\":15", 1)).unwrap();
        assert!(SynthesisArrayBlockDevice::load(&path).unwrap().recovery_notice().is_some_and(|notice| notice.contains("checksum")));

        let path = path.with_file_name("nanopore.json");
        let mut device = nanopore(2);
        for byte in [7, 8] {
            device.write_block(0, &[byte; 16]).unwrap();
            device.save(&path).unwrap();
        }
        let anew = serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap().to_string();
        std::fs::write(&path, &anew).unwrap();
        let image = RewritableNanoporeBlockDevice::load(&path).unwrap();
        assert!(image.recovery_notice().is_none() && image.read_block(0).unwrap() == [8; 16]);
        crate::update_image(&path, |device| device.write_block(1, &[9; 16]).map_err(|e| e.to_string())).unwrap();
        assert!(!path.with_file_name("nanopore.json.damaged").exists());
        // The files of an image are its own, the numbered ones too.
        for (name, own) in [("nanopore.json.damaged.2", true), ("nanopore.json.damaged", true), ("nanopore.json.2", false)] {
            assert_eq!(super::is_image_file(&path.with_file_name(name)), own, "{name}");
        }
    }

    /// Those releases go by the format version. They would read the new
    /// blocks as ternary strands, and drop their layout and checksum when
    /// they save the image.
    #[test]
    fn an_image_holding_a_new_block_has_a_version_older_releases_refuse() {
        let path = scratch("version").join("disk.json");
        let mut array = array(2);
        array.save(&path).unwrap();
        assert_eq!(json(&path)["format_version"], 1);
        array.write_block(0, &[7; 16]).unwrap();
        array.save(&path).unwrap();
        assert_eq!(json(&path)["format_version"], 2);
        assert_eq!(SynthesisArrayBlockDevice::load(&path).unwrap().read_block(0).unwrap(), [7; 16]);
        let mut nanopore = nanopore(2);
        nanopore.write_block(1, &[8; 16]).unwrap();
        nanopore.save(&path).unwrap();
        assert_eq!(json(&path)["format_version"], 2);
        assert_eq!(RewritableNanoporeBlockDevice::load(&path).unwrap().read_block(1).unwrap(), [8; 16]);
    }

    /// Every base used to take a line, 17 bytes or more, and every block read
    /// of a nanopore image writes the whole of it.
    #[test]
    fn an_image_takes_little_more_than_its_bases() {
        let path = scratch("size").join("disk.json");
        let config = SynthesisArrayConfig { write_latency: std::time::Duration::ZERO, ..SynthesisArrayConfig::new(512, 2) };
        let mut array = SynthesisArrayBlockDevice::new(config);
        array.write_block(1, &[7; 512]).unwrap();
        array.save(&path).unwrap();
        // 41 strands of 152 bases or so, 5 copies of each, and 2 of parity.
        let size = std::fs::metadata(&path).unwrap().len();
        assert!(size < 43 * 5 * 160 + 2_000, "{size} bytes");
        assert_eq!(SynthesisArrayBlockDevice::load(&path).unwrap().read_block(1).unwrap(), [7; 512]);

        // The copies of a nanopore strand are alike as long as it is stored.
        let config = RewritableNanoporeConfig { op_latency: std::time::Duration::ZERO, ..RewritableNanoporeConfig::new(512, 2) };
        let mut nanopore = RewritableNanoporeBlockDevice::new(config);
        nanopore.write_block(0, &[8; 512]).unwrap();
        nanopore.save(&path).unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        assert!(size < 43 * 170 + 2_000, "{size} bytes");
        let read = RewritableNanoporeBlockDevice::load(&path).unwrap();
        assert_eq!(read.read_block(0).unwrap(), [8; 512]);
        assert!(crate::ImageDevice::is_verified(&read, 0));
    }

    /// A number of copies is not taken on trust.
    #[test]
    fn more_copies_than_the_device_keeps_are_damage() {
        let path = scratch("copies").join("disk.json");
        let mut array = array(2);
        array.write_block(0, &[7; 16]).unwrap();
        array.save(&path).unwrap();
        let mut image: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        image.as_object_mut().unwrap().remove("sha256");
        image["packed_blocks"][0]["data_groups"][0][0][0] = (1u64 << 40).into();
        let path = scratch("many_copies").join("disk.json");
        std::fs::write(&path, image.to_string()).unwrap();
        let error = SynthesisArrayBlockDevice::load(&path).err().unwrap();
        assert!(error.contains("more copies than the device's"), "{error}");
    }

    /// What v0.1.98 reads an image into. It reads all of it before it looks
    /// at the version, and has to get that far to say why it refuses.
    #[test]
    fn an_older_release_gets_as_far_as_the_version() {
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct V0198 {
            format_version: u32,
            backend: String,
            config: SynthesisArrayConfig,
            blocks: Vec<Option<Groups>>,
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct Groups {
            data_groups: Vec<Vec<nucle_codec::base::DnaStrand>>,
            parity_groups: Vec<Vec<nucle_codec::base::DnaStrand>>,
            original_size: usize,
        }
        let path = scratch("reads_as").join("disk.json");
        let mut array = array(2);
        for version in [1, 2] {
            array.save(&path).unwrap();
            let image: V0198 = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(image.format_version, version);
            assert_eq!(image.blocks.len(), if version == 1 { 2 } else { 0 });
            if version == 1 {
                array.write_block(0, &[7; 16]).unwrap();
            }
        }
    }

    /// Images that lost their blocks' layouts to such a save. The strands are
    /// all there.
    #[test]
    fn blocks_whose_layout_an_older_release_dropped_are_read() {
        let path = scratch("stripped").join("disk.json");
        for size in [16usize, 64, 512] {
            let config = SynthesisArrayConfig { write_latency: std::time::Duration::ZERO, ..SynthesisArrayConfig::new(size, 2) };
            let mut array = SynthesisArrayBlockDevice::new(config);
            array.write_block(1, &vec![7; size]).unwrap();
            array.save(&path).unwrap();
            save_as_v0_1_98(&path, json(&path));
            let read = SynthesisArrayBlockDevice::load(&path).unwrap();
            assert_eq!(read.read_block(1), Ok(vec![7; size]), "{size}");
            // Saved by this release, it is no longer one the older ones take.
            read.save(&path).unwrap();
            assert_eq!(json(&path)["format_version"], 2);

            let config = RewritableNanoporeConfig { op_latency: std::time::Duration::ZERO, ..RewritableNanoporeConfig::new(size, 2) };
            let mut nanopore = RewritableNanoporeBlockDevice::new(config);
            nanopore.write_block(0, &vec![9; size]).unwrap();
            nanopore.save(&path).unwrap();
            save_as_v0_1_98(&path, json(&path));
            assert_eq!(RewritableNanoporeBlockDevice::load(&path).unwrap().read_block(0), Ok(vec![9; size]), "{size}");
        }
    }

    /// Older releases save an image without anything that says it changed.
    #[test]
    fn a_save_over_an_older_releases_save_is_refused() {
        let path = scratch("older_save").join("disk.json");
        array(2).save(&path).unwrap();
        let mut ours = SynthesisArrayBlockDevice::load(&path).unwrap();
        let mut theirs = json(&path);
        theirs["config"]["seed"] = 43.into();
        save_as_v0_1_98(&path, theirs);
        ours.write_block(0, &[1; 16]).unwrap();
        let err = ours.save(&path).unwrap_err();
        assert!(err.contains("changed by another process"), "{err}");
    }

    /// Not a reason to go back to the copy from the write before.
    #[test]
    fn an_image_from_a_later_release_is_refused() {
        let path = scratch("later").join("disk.json");
        let mut device = array(2);
        device.save(&path).unwrap();
        device.write_block(0, &[1; 16]).unwrap();
        device.save(&path).unwrap();
        let mut later = json(&path);
        later["format_version"] = 3.into();
        later.as_object_mut().unwrap().remove("sha256");
        std::fs::write(&path, serde_json::to_vec_pretty(&later).unwrap()).unwrap();
        let err = SynthesisArrayBlockDevice::load(&path).err().expect("version 3 was opened");
        assert!(err.contains("version 3") && err.contains("later release"), "{err}");
        assert!(crate::update_image(&path, |_| Ok(())).unwrap_err().contains("version 3"));
    }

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

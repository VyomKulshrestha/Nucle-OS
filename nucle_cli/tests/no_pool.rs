//! A place with no pool in it, as a mistyped `--pool-dir` is, and things that are
//! no files.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_no_pool_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    dir
}

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nucle-cli"));
    command.current_dir(dir).env_remove("NUCLEOS_POOL_DIR").env_remove("NUCLEOS_TENANT").args(args);
    command
}

fn said(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// `store CON` waited for somebody to type, and `store NUL` said "Incorrect
/// function". On other systems `/dev/zero` never ends.
#[test]
fn a_device_or_a_folder_is_not_read_as_a_file() {
    let dir = scratch("devices");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("p.nsl"), "pool p: DnaPool { codec: Hedges, redundancy: 2x, profile: Twist }\nstore \"sub\" into p\n").unwrap();
    assert!(command(&dir, &["block", "create", "d.img", "--backend", "synthesis-array", "--block-size", "16", "--capacity-blocks", "4"]).output().unwrap().status.success());
    let devices: &[&str] = if cfg!(windows) { &["CON", "con", "NUL", "CONIN$", "./NUL"] } else { &["/dev/zero", "/dev/null"] };
    for device in devices.iter().chain(&["sub"]) {
        let sentence = format!("store \"{device}\"");
        for args in [
            &["store", device][..], &["agent", &sentence], &["encode", device], &["decode", device, "--size", "1"], &["simulate", device], &["cost", device], &["parity", device],
            &["restore", device, "--out", "r"], &["bootstrap", "inspect", device], &["block", "write", "d.img", "0", device], &["bench", device], &["check", device], &["run", device], &["fmt", device],
        ] {
            let mut child = command(&dir, args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
            let end = Instant::now() + Duration::from_secs(30);
            while child.try_wait().unwrap().is_none() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            let in_time = child.try_wait().unwrap().is_some();
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            assert!(in_time && !out.status.success(), "{args:?}: ended in time: {in_time}. {}", said(&out));
            assert!(said(&out).contains(if *device == "sub" { "is a folder" } else { "is a device" }), "{args:?}: {}", said(&out));
        }
    }
    assert!(!dir.join(".nucleos").exists());
    let out = command(&dir, &["run", "p.nsl"]).output().unwrap();
    assert!(!out.status.success() && said(&out).contains("is a folder"), "{}", said(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

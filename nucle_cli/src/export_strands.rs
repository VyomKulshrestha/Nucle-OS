//! The strands of a `nucle hardware export` batch. A program's requests name
//! the files to synthesize; a lab or a vendor needs what to make.

use crate::order_cli::{files_left_stored, make, review, OrderedFile, PoolArgs, StoredFile};
use crate::tube::Tube;
use nucle_hardware::order_sheet::Vendor;
use nucle_lang::hardware::{HardwareRequest, RequestType};
use nucle_lang::{Declaration, Effect, Expr};
use nucle_vfs::syscall::NucleOS;
use sha2::{Digest, Sha256};

/// Target of the request for an archive header's strands.
const HEADER_TARGET: &str = "archive header";

/// What became of a batch's requests for synthesis.
#[derive(Default)]
pub struct Strands {
    /// The files whose strands the requests now hold.
    pub files: Vec<OrderedFile>,
    pub oligos: usize,
    pub notes: Vec<String>,
    /// Why requests that name something to make still do not say what.
    pub missing: Option<String>,
}

impl Strands {
    pub fn primers_json(&self) -> serde_json::Value {
        self.files.iter().map(OrderedFile::primers_json).collect()
    }

    pub fn print(&self) {
        for file in &self.files {
            println!("  {file}");
        }
    }
}

/// SHA-256 of the strands `requests` hold, one `name,sequence` line each, or
/// `None` without any.
pub fn sha256(requests: &[HardwareRequest]) -> Option<String> {
    let mut hasher = Sha256::new();
    let mut any = false;
    for request in requests {
        let RequestType::Synthesis { strands, .. } = &request.detail else { continue };
        for oligo in strands {
            any = true;
            hasher.update(format!("{},{}\n", oligo.name, oligo.sequence));
        }
    }
    any.then(|| hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Puts into `requests`, which `source` makes, the strands of each file they
/// ask for, and adds one for the strands of the archive header that
/// describes them. `kept` gives the pool the program is to run on, if one was
/// named. Files for different vendors go into different tubes, each
/// with a header of its own, and still share no primers.
///
/// An error means the strands are known and should not be ordered. That they
/// cannot be known, because the program does not run here, is left in
/// [`Strands::missing`].
pub fn add_strands(requests: &mut Vec<HardwareRequest>, source: &str, kept: impl FnOnce() -> Result<Option<NucleOS>, String>, args: &PoolArgs, passphrase: Option<&str>) -> Result<Strands, String> {
    let mut result = Strands::default();
    if !requests.iter().any(|r| matches!(r.detail, RequestType::Synthesis { .. })) {
        return Ok(result);
    }
    let files = match files_left_stored(source, kept()?) {
        Ok(stored) => {
            result.notes = stored.notes;
            stored.files
        }
        Err(why) => {
            result.missing = Some(why);
            return Ok(result);
        }
    };
    let mut tube = Tube::read(&args.in_tube, passphrase)?;
    let mut args = args.clone();
    let mut by_profile: Vec<(String, Vec<StoredFile>)> = Vec::new();
    for file in files {
        match by_profile.iter_mut().find(|(profile, _)| *profile == file.profile) {
            Some((_, same)) => same.push(file),
            None => by_profile.push((file.profile.clone(), vec![file])),
        }
    }
    for (profile, files) in by_profile {
        let vendor = Vendor::parse(&profile);
        let mut made = make(&files, vendor, &args, &tube, &mut result.notes)?;
        match vendor {
            Some(vendor) => {
                review(&mut made, vendor, args.allow_difficult, &mut result.notes)?;
            }
            None => result.notes.push(format!("{} oligos are for pools declared for {profile}, which makes no DNA, so they are checked against no vendor's limits", made.oligos.len())),
        }
        let in_header = made.files.first().map_or(made.oligos.len(), |file| file.oligos.start);
        for file in &made.files {
            let request = requests.iter_mut().find(|r| r.target == file.name && matches!(&r.detail, RequestType::Synthesis { strands, .. } if strands.is_empty()));
            let Some(HardwareRequest { detail: RequestType::Synthesis { strands, .. }, .. }) = request else {
                return Err(format!("the program leaves '{}' stored and the batch does not ask for it", file.name));
            };
            *strands = made.oligos[file.oligos.clone()].to_vec();
        }
        requests.push(HardwareRequest {
            effect: Effect::Synthesis,
            target: HEADER_TARGET.to_string(),
            profile: Some(profile.clone()),
            confirmation: "hardware".to_string(),
            detail: RequestType::Synthesis { file_name: HEADER_TARGET.to_string(), profile, strands: made.oligos[..in_header].to_vec() },
        });
        result.oligos += made.oligos.len();
        // The next vendor's tube may be mixed with this one some day.
        args.first_primer = None;
        tube.add(source, &made);
        result.files.extend(made.files);
    }
    drop_pools_already_asked_for(requests, source, &mut result)?;
    Ok(result)
}

/// `let s = synthesise archive via Twist` asks for what `archive` holds, and
/// so do the requests for its files: once those have their strands the first
/// would have them made again. One for a pool with no file has nothing to
/// make.
fn drop_pools_already_asked_for(requests: &mut Vec<HardwareRequest>, source: &str, result: &mut Strands) -> Result<(), String> {
    let text = nucle_vfs::input::read_to_string(source).map_err(|e| format!("Error reading source file '{source}': {e}"))?;
    let plan = nucle_lang::compile(&text).map_err(|e| e.to_string())?;
    let pool_of = |binding: &str| {
        plan.program.declarations.iter().find_map(|d| match d {
            Declaration::Let(l) if l.name == binding => match &l.expr {
                Expr::SynthesizePool { source, .. } => Some(source.clone()),
                _ => None,
            },
            _ => None,
        })
    };
    let has_no_strands = |r: &HardwareRequest| matches!(&r.detail, RequestType::Synthesis { strands, .. } if strands.is_empty());
    let asked = requests.clone();
    let holds_strands = |pool: &str, profile: &Option<String>| {
        asked.iter().any(|r| r.profile == *profile && r.target.split_once('/').is_some_and(|(p, _)| p == pool) && matches!(&r.detail, RequestType::Synthesis { strands, .. } if !strands.is_empty()))
    };
    requests.retain(|r| !(has_no_strands(r) && pool_of(&r.target).is_some_and(|pool| holds_strands(&pool, &r.profile))));
    if let Some(request) = requests.iter().find(|r| has_no_strands(r)) {
        let pool = pool_of(&request.target).map_or(String::new(), |pool| format!(" pool '{pool}', which holds no file for {} that the program stored when it ends", request.profile.as_deref().unwrap_or("it")));
        result.missing = Some(format!("'{}' asks to synthesize{pool}", request.target));
    }
    Ok(())
}

//! `nucle parity`: how much Reed-Solomon parity a file needs to come back
//! through a given synthesis-and-sequencing channel.
//!
//! Wraps `NucleOS::plan_parity`: the file's own strands go through the
//! simulated channel and the per-strand decoder `nucle retrieve` uses, and
//! the answer is the smallest parity per stripe that keeps the chance of
//! losing the file under `--max-failure`. The report sets that beside the
//! parity `nucle store` uses by default.
//!
//! A Fountain file cannot use its parity once a droplet is lost. For it
//! `NucleOS::plan_droplets` counts whole files that come back, as they are
//! stored and with more droplets.

use nucle_synth::fountain_counts::CountedBefore;
use nucle_synth::noise::SimulationConfig;
use nucle_synth::planning::{failure_probability, ParityPlan, RS_MAX_SYMBOLS};
use nucle_vfs::droplet_plan::DropletPlan;
use nucle_vfs::syscall::{CodecKind, CODECS, NucleOS};
use serde::Serialize;

/// What `--max-failure` is where it is not given.
const DEFAULT_MAX_FAILURE: f64 = 0.001;

/// Parity per stripe `nucle store` uses without `--redundancy`.
const STORE_DEFAULT_PARITY: usize = 2;

pub struct ParityArgs {
    pub file: String,
    pub codec: String,
    pub profile: String,
    pub coverage: u32,
    pub copies: f64,
    pub max_failure: f64,
}

pub fn cmd_parity(args: ParityArgs, json: bool) {
    let data = match nucle_vfs::input::read(&args.file) {
        Ok(d) => d,
        Err(e) => {
            fail!("Error reading '{}': {}", args.file, e);
        }
    };
    let Some(codec_kind) = CodecKind::from_codec_name(&args.codec) else {
        fail!("Unknown codec '{}'; expected {CODECS}", args.codec);
    };
    if args.coverage == 0 {
        fail!("--coverage must be at least 1");
    }

    let profile = crate::parse_hw_profile(&args.profile);
    let os = NucleOS::new(10).with_noise(SimulationConfig::realistic(profile, args.coverage, 42).with_copies(crate::at_least_some(args.copies)));
    if codec_kind == CodecKind::Fountain {
        return droplets_for(&os, &data, &args, json);
    }
    let plan = match os.plan_parity(&data, codec_kind, args.max_failure) {
        Ok(plan) => plan,
        Err(e) => {
            fail!("Parity plan failed: {}", e);
        }
    };
    let default_failure = failure_probability(plan.data_strands, STORE_DEFAULT_PARITY, &plan.outcomes);
    let o = plan.outcomes;

    if json {
        let value = serde_json::json!({
            "file": args.file,
            "codec": args.codec,
            "profile": args.profile,
            "coverage": args.coverage,
            "copies": args.copies,
            "max_failure": args.max_failure,
            "data_strands": plan.data_strands,
            "unread": o.unread,
            "undecoded": o.undecoded,
            "wrong": o.wrong,
            "parity": plan.parity,
            "failure_probability": plan.failure_probability,
            "default_parity": STORE_DEFAULT_PARITY,
            "default_failure_probability": default_failure,
        });
        crate::failure::print(&value);
        return;
    }

    println!("Parity plan for {} ({}, {}, {} reads and {} copies per strand)", args.file, args.codec, args.profile, args.coverage, args.copies);
    println!("  data strands         {}", plan.data_strands);
    println!("  no usable read       {:.1}%", o.unread * 100.0);
    println!("  read, not decoded    {:.1}% (upper 95% bound)", o.undecoded * 100.0);
    println!("  read, decoded wrong  {:.1}% (upper 95% bound; {:.1}% in a few places, which costs less)", o.wrong * 100.0, o.slight * 100.0);
    println!(
        "  parity per stripe    {:<4} chance of losing the file {}",
        plan.parity,
        percent(plan.failure_probability)
    );
    println!(
        "  store default        {:<4} chance of losing the file {}",
        STORE_DEFAULT_PARITY,
        percent(default_failure)
    );
    println!("\nStore it with: nucle store {} --codec {} --redundancy {}", args.file, args.codec, plan.parity);
}

/// `nucle parity` for a Fountain file: how many of the files that were counted
/// came back. Fails, as for the other codecs, where no plan would do.
fn droplets_for(os: &NucleOS, data: &[u8], args: &ParityArgs, json: bool) {
    let plan = os.plan_droplets(data, args.max_failure, &counting).unwrap_or_else(|e| fail!("Plan failed: {}", e));
    let instead = if plan.parity.is_none() { codec_that_suits(os, data, args.max_failure) } else { None };
    let failed = plan.parity.is_none().then(|| does_not_suit(&plan, instead.as_ref(), &args.profile, args.coverage));
    if json {
        let count = plan.last_count();
        let value = serde_json::json!({
            "file": args.file,
            "codec": args.codec,
            "profile": args.profile,
            "coverage": args.coverage,
            "copies": args.copies,
            "max_failure": args.max_failure,
            "data_strands": plan.data_strands,
            "unread": plan.outcomes.unread,
            "undecoded": plan.outcomes.undecoded,
            "wrong": plan.outcomes.wrong,
            "parity": plan.parity,
            "failure_probability": plan.failure_probability,
            "default_parity": STORE_DEFAULT_PARITY,
            "default_failure_probability": null,
            "more_droplets": plan.more_droplets,
            "files_tried": count.map_or(0, |count| count.tried),
            "files_back": count.map(|count| count.back),
            "could_lose": plan.could_lose,
            "target_shown": plan.target_shown,
            "counted": plan.counted,
            "counted_before": plan.before,
            "more_tried": plan.more_tried,
            "suits": plan.suits,
            "codec_that_suits": instead.as_ref().map(|(codec, _)| codec),
        });
        let Some(why) = failed else { return crate::failure::print(&value) };
        crate::failure::print(&crate::failure::with_failure(value, &why));
        eprintln!("{why}");
        std::process::exit(1);
    }
    println!("Plan for {} ({}, {}, {} reads and {} copies per strand)", args.file, args.codec, args.profile, args.coverage, args.copies);
    for (i, count) in plan.counted.iter().enumerate() {
        let stored = if i == 0 && count.droplets == plan.data_strands - plan.more_droplets { ", as `nucle store` writes them" } else { "" };
        let files = if count.tried == 1 { format!("the one file that was counted {}", if count.back == 1 { "came back" } else { "was lost" }) } else { format!("{} of {} files counted came back", count.back, count.tried) };
        println!("  {} droplets: {files}{stored}", count.droplets);
    }
    if let Some(why) = failed {
        fail!("{}", why);
    }
    println!("{}", what_that_shows(&plan, args.max_failure));
    println!("Parity is not planned: a Fountain file cannot use it once a droplet is lost.");
    let copies = if args.copies == nucle_synth::molecules::DEFAULT_COPIES { String::new() } else { format!(" --copies {}", args.copies) };
    let target = if args.max_failure == DEFAULT_MAX_FAILURE { String::new() } else { format!(" --max-failure {}", args.max_failure) };
    println!("\nStore it with: nucle store {} --codec {} --channel {} --coverage {}{copies}{target}", args.file, args.codec, args.profile, args.coverage);
    if plan.more_droplets > 0 {
        let name = std::path::Path::new(&args.file).file_name().map_or(args.file.clone(), |name| name.to_string_lossy().into_owned());
        println!("which writes the {} droplets more. A file that is stored already gets them with: nucle extend-fountain {name} --droplets {}", plan.more_droplets, plan.more_droplets);
    }
}

/// Says which file is being counted, on standard error.
fn counting(what: String) {
    eprintln!("{what}");
}

/// What a count says of a target, and what it does not, or what is known where
/// nothing was counted.
fn what_that_shows(plan: &DropletPlan, max_failure: f64) -> String {
    let Some(could_lose) = plan.could_lose else {
        let lost = format!("Of its droplets {} would be lost and {} read wrong", percent(plan.outcomes.missing()), percent(plan.outcomes.wrong));
        let known = plan.before.as_ref().and_then(largest_counted).unwrap_or_default();
        return format!("The file is too large to be counted: reading it takes minutes. {lost}. {known}");
    };
    if plan.target_shown {
        return format!("So fewer than {} of the files are lost.", percent(max_failure));
    }
    format!("So few files do not show that fewer than {} are lost; as many as {} could be.", percent(max_failure), percent(could_lose))
}

/// What is known of the largest files that were counted before.
fn largest_counted(before: &CountedBefore) -> Option<String> {
    let largest = before.files.last()?;
    Some(format!("Of files of {} KB, the largest that were counted at {} reads per strand, {} of {} came back; a larger one is lost more often.", largest.bytes / 1024, before.coverage, largest.back, largest.tried))
}

/// A codec that a plan can be made for where Fountain does not suit, with about
/// its parity.
fn codec_that_suits(os: &NucleOS, data: &[u8], max_failure: f64) -> Option<(&'static str, ParityPlan)> {
    let plans = [("ternary", CodecKind::Ternary), ("hedges", CodecKind::Hedges)].into_iter().filter_map(|(name, codec)| Some((name, os.plan_parity_roughly(data, codec, max_failure)?)));
    plans.min_by_key(|(_, plan)| total_strands(plan))
}

/// That files do not come back from Fountain through a channel, and what does.
fn does_not_suit(plan: &DropletPlan, instead: Option<&(&'static str, ParityPlan)>, profile: &str, coverage: u32) -> String {
    let not_known = plan.suits.is_none();
    let found = match (plan.last_count(), plan.before.as_ref().and_then(largest_counted)) {
        _ if not_known => "it is too large to be counted, and no files were counted for this channel and its copies before.".to_string(),
        (Some(count), _) => format!("with {} droplets {} of {} files counted were lost.", count.droplets, count.tried - count.back, count.tried),
        (None, Some(known)) => known,
        (None, None) => "too few droplets come back right to hold the file.".to_string(),
    };
    let found = if plan.more_tried || not_known { found } else { format!("{found} More droplets were not tried, which takes minutes for one so large.") };
    let instead = match instead {
        Some((codec, plan)) => format!("{codec} would do with about {} parity strands per stripe for {} data strands: try --codec {codec} --channel {profile} --coverage {coverage}", plan.parity, plan.data_strands),
        None => "No other codec would do either: raise `--coverage`".to_string(),
    };
    let what = if not_known { "fountain cannot be planned for this file and channel" } else { "fountain does not suit this file and channel" };
    format!("{what}: {found} {instead}")
}

/// What is planned for a store: parity, or droplets for a Fountain file.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Plan {
    Parity(ParityPlan),
    Droplets(DropletPlan),
}

impl Plan {
    /// Parity strands per stripe.
    pub fn parity(&self) -> usize {
        match self {
            Self::Parity(plan) => plan.parity,
            Self::Droplets(plan) => plan.parity.unwrap_or(0),
        }
    }

    /// The droplets to write, of a Fountain file that was counted.
    pub fn droplets(&self) -> Option<usize> {
        match self {
            Self::Droplets(plan) if plan.suits.is_some() => Some(plan.data_strands),
            _ => None,
        }
    }
}

/// The read channel `nucle store` and `nucle migrate` plan parity for,
/// from `--channel`, `--coverage` and `--max-failure`.
pub struct Channel {
    pub profile: String,
    pub coverage: u32,
    pub copies: f64,
    pub max_failure: f64,
}

impl Channel {
    fn planner(&self) -> NucleOS {
        if self.coverage == 0 {
            fail!("--coverage must be at least 1");
        }
        let profile = crate::parse_hw_profile(&self.profile);
        NucleOS::new(10).with_noise(SimulationConfig::realistic(profile, self.coverage, 42).with_copies(crate::at_least_some(self.copies)))
    }

    /// The parity `data` written with `codec` needs through this channel.
    /// Exits when no parity meets the target. Warns on stderr when `codec`
    /// needs more parity than data and HEDGES would write fewer strands,
    /// and when an explicit `-r` (`given`) falls short of the plan. For a
    /// Fountain file, plans its droplets, and exits when no number of them does.
    pub fn plan(&self, data: &[u8], codec: CodecKind, codec_name: &str, given: Option<usize>) -> Plan {
        let planner = self.planner();
        if codec == CodecKind::Fountain {
            let plan = planner.plan_droplets(data, self.max_failure, &counting).unwrap_or_else(|e| fail!("Plan failed: {}", e));
            if plan.parity.is_none() {
                fail!("{} ({} at {} reads and {} copies per strand)", does_not_suit(&plan, codec_that_suits(&planner, data, self.max_failure).as_ref(), &self.profile, self.coverage), self.profile, self.coverage, self.copies);
            }
            if let Some(given) = given.filter(|&given| given > 0) {
                eprintln!("warning: {given} parity strands per stripe are written as asked, but a Fountain file cannot use them once a droplet is lost. More droplets make up for lost ones.");
            }
            return Plan::Droplets(plan);
        }
        let hedges = || {
            (codec != CodecKind::Hedges)
                .then(|| planner.plan_parity(data, CodecKind::Hedges, self.max_failure).ok())
                .flatten()
        };
        let plan = match planner.plan_parity(data, codec, self.max_failure) {
            Ok(plan) => plan,
            Err(e) => {
                let instead = hedges().map_or_else(String::new, |h| format!("\nhedges would need {} parity strands per stripe for {} data strands: try --codec hedges", h.parity, h.data_strands));
                fail!("Parity plan failed: {} ({} through {} at {} reads and {} copies per strand){instead}", e, codec_name, self.profile, self.coverage, self.copies);
            }
        };
        if plan.parity > plan.data_strands {
            if let Some(h) = hedges().filter(|h| total_strands(h) < total_strands(&plan)) {
                eprintln!(
                    "warning: {} needs {} parity strands per stripe for its {} data strands through {} at {} reads per strand ({} strands in all); hedges needs {} for {} ({} in all). Consider --codec hedges.",
                    codec_name, plan.parity, plan.data_strands, self.profile, self.coverage, total_strands(&plan), h.parity, h.data_strands, total_strands(&h)
                );
            }
        }
        if let Some(given) = given.filter(|&given| given < plan.parity) {
            eprintln!(
                "warning: {} parity strands per stripe lose this file {} of the time through {} at {} reads per strand; the plan is {}.",
                given,
                percent(failure_probability(plan.data_strands, given, &plan.outcomes)),
                self.profile,
                self.coverage,
                plan.parity
            );
        }
        Plan::Parity(plan)
    }

    /// One line on what `plan` chose, for text output.
    pub fn describe(&self, plan: &Plan) -> String {
        let plan = match plan {
            Plan::Parity(plan) => plan,
            Plan::Droplets(plan) => return self.describe_droplets(plan),
        };
        format!(
            "Parity planned for {} at {} reads and {} copies per strand: {} per stripe ({:.1}% of strands unread; chance of losing the file {})",
            self.profile,
            self.coverage,
            self.copies,
            plan.parity,
            plan.outcomes.unread * 100.0,
            percent(plan.failure_probability)
        )
    }

    fn describe_droplets(&self, plan: &DropletPlan) -> String {
        let more = if plan.more_droplets > 0 { format!(", {} of them more than usual", plan.more_droplets) } else { String::new() };
        let counted = match plan.last_count() {
            Some(count) => format!("{} of {} files counted came back. ", count.back, count.tried),
            None => String::new(),
        };
        format!("Droplets planned for {} at {} reads and {} copies per strand: {}{more}. {counted}{}", self.profile, self.coverage, self.copies, plan.data_strands, what_that_shows(plan, self.max_failure))
    }
}

/// Data and parity strands a plan writes, stripes included.
fn total_strands(plan: &ParityPlan) -> usize {
    let per_stripe = RS_MAX_SYMBOLS.saturating_sub(plan.parity).max(1);
    plan.data_strands + plan.parity * plan.data_strands.div_ceil(per_stripe)
}

/// A probability as a percentage with enough digits to tell small ones
/// apart.
fn percent(p: f64) -> String {
    if p >= 0.01 || p == 0.0 {
        format!("{:.1}%", p * 100.0)
    } else {
        format!("{:.3}%", p * 100.0)
    }
}

//! # nucle_synth — DNA Synthesis Simulator
//!
//! Simulates what a sequencer gives back of a pool of strands: the "noisy
//! channel" that all higher layers must survive. [`molecules`] is the
//! channel, with numbers fitted to real pools and checked on others
//! ([docs/channel.md](https://github.com/VyomKulshrestha/NucleOS/blob/main/docs/channel.md)
//! says which, and where it still differs from them). [`profiles`] holds
//! the numbers for each way of making and reading a pool.
//!
//! ## Error Types
//!
//! - Substitutions (base → wrong base)
//! - Insertions (extra base inserted)
//! - Deletions (base dropped)
//! - Strands with no molecule or no read
//! - Molecules that lack a stretch
//! - Storage decay (Arrhenius strand breakage over time, see [`decay`])
//!
//! [`planning`] turns what a channel does to strands into the Reed-Solomon
//! parity a file needs to come back through it.

pub mod strand;
pub mod molecules;
pub mod errors;
pub mod profiles;
pub mod noise;
pub mod decay;
pub mod cost;
pub mod procedural;
pub mod fountain_counts;
pub mod planning;

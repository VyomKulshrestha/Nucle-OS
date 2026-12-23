//! # nucle_ecc — Error Correction for DNA Storage
//!
//! DNA is a noisy channel with insertion/deletion-heavy error profiles.
//! This crate provides a multi-layer error correction stack:
//!
//! - **Reed-Solomon** — outer code for strand-level erasure recovery
//! - **Fountain/LT codes** — rateless erasure recovery
//! - **Consensus sequencing** — majority voting across strand copies
//! - **HEDGES strands** — data and parity as HEDGES strands, for pools and block devices
//! - **Read clustering** — grouping unlabeled reads by source strand
//! - **Read benchmark** — scoring decoders on public reads, by fixed rules
//! - **Repair pipeline** — orchestrated multi-stage correction

pub mod reed_solomon;
pub mod fountain_code;
pub mod hedges_strands;
pub mod consensus;
pub mod benchmark;
pub mod cluster;
pub mod distance;
pub use nucle_codec::parallel;
pub mod pipeline;
pub mod polish;
pub mod realdata;

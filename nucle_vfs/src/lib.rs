//! # nucle_vfs — Virtual File System for DNA Storage
//!
//! Abstracts the entire DNA storage stack behind clean syscall-style
//! interfaces. DNA storage needs a proper ABI — this layer provides it.
//!
//! ## Core Operations
//!
//! - `dna_write()` — encode → ECC → tag → store
//! - `dna_read()` — search → retrieve → decode → return
//! - `dna_stat()` — pool statistics, health metrics
//! - `dna_delete()` — mark strands for removal

pub mod pool;
pub mod pool_files;
pub mod pool_name;
pub mod input;
pub mod file;
pub mod catalog;
pub mod syscall;
pub mod restore;
pub mod header;
pub mod export;
pub mod migrate;
pub mod droplet_plan;
pub mod audit;
pub mod confirm_policy;
pub mod crypto;
pub mod scan;
pub mod metrics;
pub mod update;
mod parity_choice;
mod screened;
mod state;
mod primers_given;

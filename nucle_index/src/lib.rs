//! # nucle_index — DNA Retrieval & Indexing
//!
//! Primers that tell one file's strands from another's in a shared pool,
//! and ways to find a file by its name and metadata.
//!
//! ## Components
//!
//! - **Primer addressing** — unique PCR primer pairs per file
//! - **Primer search** — a file's strands found in sequencing reads, in
//!   either direction and behind adapters
//! - **CRISPR random access** — a simulation of picking strands by primer,
//!   with a rate of targets missed and one of others picked
//! - **Vector index** — content-addressable similarity lookup
//! - **Metadata similarity search** — ranks files by structural
//!   resemblance (filename, size, type, content hash), not full-text
//!   meaning — see `vector_index`'s own doc comment for why "semantic"
//!   would oversell what this actually does

pub mod primer;
pub mod locate;
pub mod crispr_sim;
pub mod vector_index;
pub mod search;

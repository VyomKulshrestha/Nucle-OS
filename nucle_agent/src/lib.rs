//! # nucle_agent — ReAct Agent Interface
//!
//! Takes natural-language file operations, plans across the VFS layer,
//! and executes them as multi-step pipelines.
//!
//! "Store records.csv with 3x redundancy" becomes a full pipeline, from the
//! file in the folder down to the encoding layer. A sentence that is not
//! understood whole is refused, and says what was.

pub mod tools;
pub mod planner;
pub mod executor;
mod sentence;

//! The allocator seam: one crate, one pin, so the global allocator is chosen once, in the deliverables
//! (`emptyhand`, `emptyhand-runtime`), and never forced on a library consumer (building-the-new-internet, gate G4).
//!
//! ```ignore
//! #[global_allocator]
//! static ALLOC: emptyhand_alloc::Alloc = emptyhand_alloc::Alloc;
//! ```

#![forbid(unsafe_code)]

/// The house allocator: `rusty_alloc`, the pure-Rust mimalloc remake.
pub use rusty_alloc_api::RustyAlloc as Alloc;

//! The package registries of RUNIX.
//!
//! For now, one: a **Cargo registry**, as Cargo's own documentation specifies it (the
//! sparse index protocol and the web API of publishing, yanking and searching), so the
//! official `cargo` client publishes to it and builds from it.

pub mod cargo;

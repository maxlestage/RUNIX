//! The package registries of RUNIX.
//!
//! - A **Cargo registry**, as Cargo's own documentation specifies it (the sparse index
//!   protocol and the web API of publishing, yanking and searching), so the official
//!   `cargo` client publishes to it and builds from it.
//! - A **container registry**, as the OCI Distribution Specification defines it (blobs
//!   uploaded in one piece or in chunks, image manifests and indexes, Docker's and
//!   OCI's, tags), so `docker push` and `docker pull` work with it.

pub mod cargo;
pub mod oci;

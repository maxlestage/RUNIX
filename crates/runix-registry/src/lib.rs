//! The package registries of RUNIX.
//!
//! - A **Cargo registry**, as Cargo's own documentation specifies it (the sparse index
//!   protocol and the web API of publishing, yanking and searching), so the official
//!   `cargo` client publishes to it and builds from it.
//! - A **container registry**, as the OCI Distribution Specification defines it (blobs
//!   uploaded in one piece or in chunks, image manifests and indexes, Docker's and
//!   OCI's, tags), so `docker push` and `docker pull` work with it.
//! - An **npm registry**, as the npm client speaks to one (publishing, the package
//!   documents and tarballs `npm install` reads, dist-tags, search, `whoami`).
//! - A **Python package index**: the upload API `twine` uses, and the simple
//!   repository API (PEP 503) `pip install` reads, for wheels and source distributions.
//! - A **Maven repository**, laid out as Maven reads and writes one, so `mvn deploy`
//!   publishes to it and `mvn` resolves dependencies from it.
//! - A **RubyGems repository**: `gem push` publishes to it, `gem install` reads its
//!   compact index and installs from it.
//! - A **NuGet feed** (the protocol V3): `dotnet nuget push` publishes to it, `dotnet`
//!   restores, searches and installs tools from it.
//! - The charts of **Helm** that the container registry holds, as a classic repository too.
//! - **Generic packages**: any file under a package and a version, put and fetched with
//!   plain HTTP.

pub mod cargo;
pub mod generic;
pub mod helm;
pub mod maven;
pub mod npm;
pub mod nuget;
pub mod oci;
pub mod pypi;
pub mod rubygems;
mod unpacked;

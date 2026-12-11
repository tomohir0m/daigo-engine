//! DaigoEngine: a deterministic reasoning kernel (Datalog with three-valued holes, ASP, SMT).
//!
//! The stable interfaces are the `daigo` CLI (`--json` output, exit and error codes), the MCP server,
//! the Daigo IR and the Decision Receipt; see `schemas/`. This Rust API is unstable while the
//! version is 0.x and may change in any release.
//!
//! Features: `l3` (default) adds the natural-language gateway (`gateway`) and its HTTP client.

#[macro_use]
pub mod lang;
#[macro_use]
pub mod contract;
pub mod abduce;
pub mod asp;
pub mod audit;
pub mod diagnose;
pub mod diff;
pub mod engine;
pub mod ext;
#[cfg(feature = "l3")]
pub mod gateway;
pub mod input;
pub mod ir;
pub mod kb;
pub mod ops;
pub mod plan;
pub mod receipt;
pub mod smt;
pub mod store;
pub mod syntax;
pub mod util;
pub mod verdict;

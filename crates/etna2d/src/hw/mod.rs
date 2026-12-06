//! The 2D core's hardware layer, vendored from smithay-g2d's etna renderer
//! (`src/backend/renderer/etna`, merge f047185d) without its smithay ties.
#![allow(dead_code, unsafe_code)]

pub mod cmd;
pub mod device;
pub mod ffi;
pub mod filter;
pub mod regs;

/// Why a 2D-core call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EtnaError {
    /// libdrm_etnaviv could not be loaded.
    Library(String),
    /// The device has no 2D-only core.
    NoCore,
    /// A libdrm_etnaviv call failed.
    Device(&'static str),
    /// Buffer or command stream larger than the hardware supports.
    TooLarge,
    /// Unsupported operation.
    Unsupported(&'static str),
    /// The kernel rejected a submit, or (-62) it did not finish in time.
    Submit(i32),
}

impl std::fmt::Display for EtnaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for EtnaError {}

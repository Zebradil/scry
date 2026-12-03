//! Apply mode (spec 15): prepare, approval state, scheduling, execution and verification. Every
//! submodule is declared here once, by M10, so the milestones that fill them never edit this file.

/// Types shared across the apply milestones: impact, actions, policy, order preview, executor
/// events. M10.
pub mod types;

/// The `dry-activate` reader (spec 15.3). Pure. M12.
pub mod dry_activate;
/// Impact classification and critical units (spec 15.4). Pure. M12.
pub mod impact;
/// The scheduler: groups, concurrency, `after` edges, failure propagation, order preview
/// (spec 15.8, 15.9). Pure. M13.
pub mod schedule;

/// The per-host procedure driven by the scheduler (spec 15.8, 15.10). M15.
#[cfg(not(target_arch = "wasm32"))]
pub mod execute;
/// The hook runner: environment, streamed lines, exit code, timeout (spec 15.6). M12, used by
/// M15.
#[cfg(not(target_arch = "wasm32"))]
pub mod hook;
/// The policy reader: `nix eval` of `scryRollout.<system>`, validation, hook builds (spec 15.5).
/// M11.
#[cfg(not(target_arch = "wasm32"))]
pub mod policy;
/// Prepare per host: copy, root inspection, check hooks (spec 15.3). M12.
#[cfg(not(target_arch = "wasm32"))]
pub mod prepare;
/// The coloured log and per-host progress bars (spec 15.10). M14.
#[cfg(not(target_arch = "wasm32"))]
pub mod progress;
/// Verification of an activated host (spec 15.9). M15.
#[cfg(not(target_arch = "wasm32"))]
pub mod verify;

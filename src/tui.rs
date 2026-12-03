//! The interactive viewer (spec 8.4). The run calls [`run`] after the build step, before
//! fetching, with the report header, the selected names and the receiving end of the live
//! status channel (`docs/architecture.md`). The viewer shows each configuration as it arrives,
//! recomputes shared changes and `(also in N)` from what has arrived (ADR 0003), and returns
//! when the user quits.
//!
//! Rows come from `render::view`, so the detail pane shows what text output prints (8.3); the
//! viewer adds folding, the filter, the tree view of file paths, wrapping and scrolling
//! (`rows`), the state and keys (`app`), the inspect window for one file change (`inspect`),
//! and the screen (`draw`).
//!
//! With `--apply` the run calls [`approve`] instead: it also takes each configuration's prepare
//! result, and the list, the detail pane and the hint line gain the approval state
//! (`approval`, spec 15.7), which returns the chosen hosts and actions.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::apply::types::Action;
use crate::cli::WordHighlight;
use crate::report::Configuration;

pub mod app;
pub mod approval;
pub mod draw;
pub mod inspect;
mod rows;
#[cfg(not(target_arch = "wasm32"))]
mod terminal;

#[cfg(not(target_arch = "wasm32"))]
pub use terminal::{Apply, approve, run};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// `--expand-churn`: churn groups start open.
    pub expand_churn: bool,
    /// Colours and attributes; decided by `render::color_enabled`.
    pub color: bool,
    /// `--word-highlight`.
    pub word_highlight: WordHighlight,
}

/// What the viewer hands back when the user quits.
#[derive(Debug)]
pub struct Finished {
    /// Every selected configuration arrived. When not, the missing ones count as failed
    /// (spec 4.7).
    pub all_finished: bool,
    /// The configurations received, in name order.
    pub configurations: Vec<Configuration>,
}

/// What the viewer hands back in apply mode (spec 15.7).
#[derive(Debug)]
pub struct Approved {
    pub review: Finished,
    /// The checked hosts with their actions, in name order; `None` when the user quit (or the
    /// quit flag was set) before confirming.
    pub chosen: Option<Vec<(String, Action)>>,
}

/// The OSC 52 escape that sets the system clipboard to `text`.
fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text))
}

#[cfg(test)]
mod tests;

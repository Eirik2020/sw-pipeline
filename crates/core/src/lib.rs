//! Pipeline model, validation, chart export and the headless runner.
//! No UI code lives here: the CLI and the HTTP server both build on this crate.

pub mod adr;
pub mod analysis;
pub mod chart;
pub mod claims;
pub mod claude_files;
pub mod factory;
pub mod function;
pub mod map;
pub mod maprun;
pub mod model;
pub mod overhead;
pub mod package;
pub mod process;
pub mod python;
pub mod run;
pub mod signature;
pub mod subsystem;
pub mod telemetry;
pub mod validate;
pub mod wiki;
pub mod workspace;

pub use model::{Block, Dir, Kind, Line, Pipeline, Port, PortType};
pub use validate::validate;

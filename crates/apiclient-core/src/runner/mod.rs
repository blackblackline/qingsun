//! Building blocks a collection run needs beyond a single request.
//!
//! Data files live here rather than in the GUI: parsing a CSV is domain logic
//! with rules (quoting, escaping, field counts) that deserve unit tests, not
//! window wiring.

pub mod data_file;

pub use data_file::{DataFile, DataFileError, parse_csv, parse_json};

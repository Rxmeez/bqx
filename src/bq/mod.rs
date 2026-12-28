//! BigQuery REST and optional Storage Read API client. Knows nothing about the UI.
pub mod auth;
pub mod client;
pub mod decode;
pub mod schema_diff;
pub mod storage;
pub mod types;
pub use client::Client;

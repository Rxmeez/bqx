//! BigQuery REST client. Knows nothing about the UI.
pub mod auth;
pub mod client;
pub mod decode;
pub mod types;
pub use client::Client;

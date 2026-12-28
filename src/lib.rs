//! Multi-organisation monitoring and status pages.

pub mod apt;
pub mod backup;
pub mod clock;
pub mod collector_contract;
pub mod collector_update;
pub mod crypto;
pub mod engine;
pub mod error;
pub(crate) mod files;
pub mod former_name;
pub mod http;
pub mod import;
pub(crate) mod json_path;
pub mod monitor;
pub mod notify;
pub mod page_domains;
pub mod page_files;
pub mod phase3;
pub mod platform_control;
pub mod platform_settings;
pub mod probe;
pub mod public_extras;
pub mod public_json;
pub mod public_snapshot;
mod s3_auth;
pub mod settings;
pub mod store;
pub mod subscribers;
mod supplier_status;
pub mod target_policy;
pub mod updates;

pub mod update_docker;

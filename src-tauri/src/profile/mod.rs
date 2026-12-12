pub mod activity;
pub mod clear_on_close;
pub(crate) mod download;
pub mod encryption;
pub mod manager;
pub mod origin;
pub mod password;
pub mod patch;
pub mod portable;
pub(crate) mod store_transaction;
pub mod trash;
pub mod types;

pub use manager::ProfileManager;
pub use types::BrowserProfile;

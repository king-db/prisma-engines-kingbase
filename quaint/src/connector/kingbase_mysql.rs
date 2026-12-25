//! Definitions for the KingbaseES MySQL-compatible connector.
//! SQL uses the MySQL dialect; native connections use the Kingbase wire driver.
mod defaults;
pub(crate) mod error;
pub(crate) mod url;
pub use defaults::*;
pub use error::KingbaseError;
pub use url::KingbaseMysqlUrl;
#[cfg(feature = "kingbase-mysql-native")]
pub(crate) mod native;

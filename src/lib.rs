//! Ce que mes apps axum ont en commun. Le mode d'emploi est dans `README.md`.

mod auth;
#[cfg(feature = "postgres")]
pub mod db;
mod measure;
mod secret;
mod server;
#[cfg(feature = "tokens")]
mod tokens;

pub use auth::{Denied, User};
/// Pour compter autre chose que les requêtes : `auth_kit::metrics::counter!("mails_total").increment(1)`.
pub use metrics;
pub use secret::secret;
pub use server::Server;
#[cfg(feature = "tokens")]
pub use tokens::{CLAUDE, CLAUDE_CODE, Tokens};

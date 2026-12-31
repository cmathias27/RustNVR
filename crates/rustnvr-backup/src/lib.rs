//! Backups of a RustNVR: the configuration, the database, the recordings and
//! the pictures, copied to a folder (local disk, share) or to S3-compatible
//! storage, compressed and encrypted on the way.
//!
//! Nothing here decodes video: segments are copied as they are, at most
//! compressed (rarely worth it) and encrypted in chunks.

pub mod blob;
pub mod folder;
pub mod key;
pub mod object;
pub mod target;

pub use blob::{BlobError, BlobWriter, Encoding, decode};
pub use folder::FolderTarget;
pub use key::{MasterKey, WrappedKey};
pub use object::{ObjectTarget, S3Settings};
pub use target::{Body, RemoteEntry, Target, TargetError, TargetErrorKind};

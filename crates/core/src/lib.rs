//! UI-agnostic core for the Minimal Feed app (handover sections 3 and 11).
//!
//! No UI types live here: the UI calls into [`store::Store`] and the source
//! adapters, and renders whatever comes back.

pub mod audio;
pub mod data;
pub mod error;
#[cfg(feature = "http")]
pub mod http;
pub mod import;
pub mod marks;
pub mod model;
pub mod player;
pub mod poll;
pub mod schedule;
pub mod store;
#[cfg(feature = "http")]
pub mod thumbs;
pub mod twitch;
pub mod twitch_play;
pub mod youtube;
pub mod youtube_play;
pub mod week;
pub mod ytdlp;

pub use error::{Error, Result};
/// Re-exported so modules use the same SQLite binding as the store.
pub use rusqlite;
/// Re-exported so modules use the same date type as the [`marks`] extension point.
pub use time;
pub use model::{
    Channel, ChannelSummary, FeedCursor, FeedFilter, FeedPage, Item, ItemKind, Platform,
    PollState, StoredItem,
};
pub use poll::{Fetcher, PollConfig, PollOutcome};
pub use store::Store;

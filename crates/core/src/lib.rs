//! UI-agnostic core for the Daily Wisp app (handover sections 3 and 11).
//!
//! No UI types live here: the UI calls into [`store::Store`] and the source
//! adapters, and renders whatever comes back.

pub mod audio;
pub mod data;
/// Saving YouTube videos with yt-dlp, and the list of saved ones.
pub mod downloads;
pub mod error;
#[cfg(feature = "http")]
pub mod http;
pub mod import;
pub mod libmpv;
pub mod marks;
pub mod model;
pub mod player;
pub mod poll;
/// Odysee, PeerTube and Vimeo channels through their RSS feeds.
pub mod rss;
pub mod schedule;
pub mod search_cache;
pub mod store;
#[cfg(feature = "http")]
pub mod thumbs;
pub mod twitch;
pub mod twitch_play;
pub mod youtube;
pub mod youtube_play;
pub mod week;
pub mod ytdlp;
/// YouTube search over RustyPipe + Tokio (the media edition's fast path).
#[cfg(feature = "rustypipe")]
pub mod yt_search;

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

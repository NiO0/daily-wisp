//! Normalized data model shared by every source adapter (handover section 3).
//!
//! Instants are unix seconds, UTC.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    YouTube,
    Twitch,
    /// Odysee, PeerTube and Vimeo channels, read through their RSS feeds (`rss`). They show on the YouTube
    /// page; a channel's id is its feed URL.
    Rss,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::YouTube => "youtube",
            Platform::Twitch => "twitch",
            Platform::Rss => "rss",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "youtube" => Some(Platform::YouTube),
            "twitch" => Some(Platform::Twitch),
            "rss" => Some(Platform::Rss),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Upload,
    Live,
    Vod,
    Short,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::Upload => "upload",
            ItemKind::Live => "live",
            ItemKind::Vod => "vod",
            ItemKind::Short => "short",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "upload" => Some(ItemKind::Upload),
            "live" => Some(ItemKind::Live),
            "vod" => Some(ItemKind::Vod),
            "short" => Some(ItemKind::Short),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub platform: Platform,
    pub external_id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub title: String,
    pub description: String,
    pub published_at: i64,
    pub kind: ItemKind,
    pub url: String,
    pub thumbnail_url: Option<String>,
    pub duration_secs: Option<u32>,
    pub seen: bool,
    pub fetched_at: i64,
}

/// An item as read back from the store, with its row id for `mark_seen` and paging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredItem {
    pub id: i64,
    pub item: Item,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    pub platform: Platform,
    pub external_id: String,
    pub name: String,
}

/// One row of the "Channels Filter" panel (handover 2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSummary {
    pub channel: Channel,
    pub unseen: u32,
    pub last_upload: Option<i64>,
    /// Logo image URL, once fetched.
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FeedFilter {
    /// Only this channel's items (external channel id).
    pub channel_id: Option<String>,
    pub unseen_only: bool,
    pub live_only: bool,
    pub hide_shorts: bool,
}

/// Keyset cursor: the last item of the previous page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedCursor {
    pub published_at: i64,
    pub id: i64,
}

#[derive(Debug, Clone)]
pub struct FeedPage {
    pub items: Vec<StoredItem>,
    pub next: Option<FeedCursor>,
}

/// Conditional GET and backoff state for one channel (handover section 8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollState {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub last_checked: Option<i64>,
    /// Consecutive failures; reset on any 200 or 304.
    pub fail_count: u32,
    /// Unix time when the channel is next due. 0 = due now.
    pub next_due: i64,
}

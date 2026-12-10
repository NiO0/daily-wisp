//! YouTube search through RustyPipe (YouTube's own Innertube API), the fast path next to yt-dlp's
//! `ytsearch` (src/ytdlp.rs). No process start, no page scraping: one JSON request per page.
//!
//! One RustyPipe client and one small Tokio runtime serve the whole process, so the HTTP connection
//! (TLS included) and YouTube's visitor data are reused from one search to the next. Both start on first
//! use, or early through [`warm`]. Results keep only what a card shows ([`SearchResult`]).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rustypipe::client::RustyPipe;
use rustypipe::model::paginator::{ContinuationEndpoint, Paginator};
use rustypipe::model::VideoItem;
use rustypipe::param::search_filter::{ItemType, Length as RpLength, Order, SearchFilter, UploadDate};
use tokio::runtime::Runtime;

pub use crate::search_cache::Cursor;
use crate::ytdlp::SearchResult;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Upload date filter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Uploaded {
    #[default]
    Any,
    Today,
    Week,
    Month,
    Year,
}

/// Length filter (YouTube's: under 4 min, 4-20 min, over 20 min).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Length {
    #[default]
    Any,
    Short,
    Medium,
    Long,
}

/// Sort order. The values are part of the cache key ([`Filters::key`]), so they stay fixed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Relevance = 0,
    // 1 was "upload date": YouTube dropped sorting by date in January 2026 and ignores the parameter
    // (checked 6 Dec 2026: same results as Relevance). Its old cache rows never match a key again.
    /// YouTube's "Popularity" (the old view-count sort, `Order::Views`): a ranking, not a strict view count.
    Popular = 2,
}

/// The basic filters. Results are always videos.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Filters {
    pub uploaded: Uploaded,
    pub length: Length,
    pub sort: Sort,
}

impl Filters {
    /// From the UI's chip indices (0 = any / relevance); out-of-range values mean "any".
    pub fn from_indices(uploaded: i32, length: i32, sort: i32) -> Self {
        Filters {
            uploaded: match uploaded {
                1 => Uploaded::Today,
                2 => Uploaded::Week,
                3 => Uploaded::Month,
                4 => Uploaded::Year,
                _ => Uploaded::Any,
            },
            length: match length {
                1 => Length::Short,
                2 => Length::Medium,
                3 => Length::Long,
                _ => Length::Any,
            },
            sort: match sort {
                1 => Sort::Popular,
                _ => Sort::Relevance,
            },
        }
    }

    /// Short and stable, for the cache key.
    pub fn key(&self) -> String {
        format!("u{}l{}s{}", self.uploaded as u8, self.length as u8, self.sort as u8)
    }

    fn date(self) -> Option<UploadDate> {
        match self.uploaded {
            Uploaded::Any => None,
            Uploaded::Today => Some(UploadDate::Day),
            Uploaded::Week => Some(UploadDate::Week),
            Uploaded::Month => Some(UploadDate::Month),
            Uploaded::Year => Some(UploadDate::Year),
        }
    }

    fn rp_length(self) -> Option<RpLength> {
        match self.length {
            Length::Any => None,
            Length::Short => Some(RpLength::Short),
            Length::Medium => Some(RpLength::Medium),
            Length::Long => Some(RpLength::Long),
        }
    }

    fn order(self) -> Option<Order> {
        match self.sort {
            Sort::Relevance => None,
            Sort::Popular => Some(Order::Views),
        }
    }

    fn to_rustypipe(self) -> SearchFilter {
        SearchFilter::new().item_type(ItemType::Video).date_opt(self.date()).length_opt(self.rp_length()).sort_opt(self.order())
    }

    /// YouTube's `sp` parameter for these filters, for yt-dlp's search URL (the yt-dlp fallback). None for the
    /// default filters, which yt-dlp's `ytsearch` already sends.
    pub fn sp(self) -> Option<String> {
        (self != Filters::default()).then(|| self.params())
    }

    /// The protobuf RustyPipe's `SearchFilter::encode` sends, in base64: field 1 the sort; 2 the filters (1 upload
    /// date, 2 type, always video, 3 length); 30 = 1, as RustyPipe and yt-dlp send it. One-byte values only.
    fn params(self) -> String {
        let mut filters = Vec::new();
        if let Some(d) = self.date() {
            filters.extend([0x08, d as u8]);
        }
        filters.extend([0x10, ItemType::Video as u8]);
        if let Some(l) = self.rp_length() {
            filters.extend([0x18, l as u8]);
        }
        let mut pb = Vec::new();
        if let Some(o) = self.order() {
            pb.extend([0x08, o as u8]);
        }
        pb.extend([0x12, filters.len() as u8]);
        pb.extend(filters);
        pb.extend([0xf0, 0x01, 0x01]);
        base64(&pb)
    }
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ABC[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// One page of results and where the next one starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub results: Vec<SearchResult>,
    pub next: Option<Cursor>,
    /// Time spent waiting for YouTube.
    pub took: Duration,
}

static STORAGE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Where RustyPipe keeps its small state file (visitor data, client versions). Call before the first
/// search; without it nothing is written.
pub fn set_storage_dir(dir: PathBuf) {
    let _ = STORAGE_DIR.set(dir);
}

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        // One worker: the work is waiting on the network, and every search shares the same connection.
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("yt-search")
            .enable_all()
            .build()
            .expect("tokio runtime for YouTube search")
    })
}

fn client() -> &'static RustyPipe {
    static RP: OnceLock<RustyPipe> = OnceLock::new();
    RP.get_or_init(|| {
        let _ctx = runtime().enter();
        let mut b = RustyPipe::builder().no_reporter().timeout(TIMEOUT).n_http_retries(1);
        b = match STORAGE_DIR.get() {
            Some(dir) => b.storage_dir(dir.clone()),
            None => b.no_storage(),
        };
        b.build().unwrap_or_else(|_| RustyPipe::new())
    })
}

/// Starts the runtime and the client ahead of the first search (no network request).
pub fn warm() {
    runtime().spawn(async {
        client();
    });
}

/// Fetches one page on the shared runtime and hands it to `done` there (not on the caller's thread).
/// `cursor` None is the first page.
pub fn spawn_page<F>(query: String, filters: Filters, cursor: Option<Cursor>, done: F)
where
    F: FnOnce(Result<Page, String>) + Send + 'static,
{
    runtime().spawn(async move {
        done(fetch_page(&query, filters, cursor.as_ref()).await);
    });
}

/// Blocking version of [`spawn_page`], for tools and tests. Never call it on the runtime's own thread.
pub fn page_blocking(query: &str, filters: Filters, cursor: Option<&Cursor>) -> Result<Page, String> {
    runtime().block_on(fetch_page(query, filters, cursor))
}

async fn fetch_page(query: &str, filters: Filters, cursor: Option<&Cursor>) -> Result<Page, String> {
    let start = Instant::now();
    let rp = client().query();
    let paginator: Paginator<VideoItem> = match cursor {
        None => {
            let res = rp.search_filter::<VideoItem, _>(query, &filters.to_rustypipe()).await.map_err(|e| e.to_string())?;
            let mut p = res.items;
            // Continuations need the visitor data of the first request.
            if p.visitor_data.is_none() {
                p.visitor_data = res.visitor_data;
            }
            p
        }
        Some(c) => rp
            .continuation::<VideoItem, _>(&c.ctoken, ContinuationEndpoint::Search, c.visitor_data.as_deref())
            .await
            .map_err(|e| e.to_string())?,
    };
    let visitor_data = paginator.visitor_data.clone().or_else(|| cursor.and_then(|c| c.visitor_data.clone()));
    Ok(Page {
        next: paginator.ctoken.clone().map(|ctoken| Cursor { ctoken, visitor_data }),
        results: paginator.items.into_iter().filter(|v| !v.is_upcoming).map(to_result).collect(),
        took: start.elapsed(),
    })
}

fn to_result(v: VideoItem) -> SearchResult {
    let (channel, channel_id) = v.channel.map(|c| (c.name, c.id)).unwrap_or_default();
    SearchResult {
        video_id: v.id,
        title: v.name,
        channel,
        channel_id,
        duration_secs: v.duration,
        views: v.view_count,
        live: v.is_live,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_keys_differ() {
        let a = Filters::default();
        let b = Filters::from_indices(2, 3, 1);
        assert_eq!(b, Filters { uploaded: Uploaded::Week, length: Length::Long, sort: Sort::Popular });
        assert_ne!(a.key(), b.key());
        assert_eq!(Filters::from_indices(9, -1, 7), a);
        // Popular keeps the view-count sort's key; the dropped date sort's key ("s1") is never made again.
        assert_eq!(Filters::from_indices(0, 0, 1).key(), "u0l0s2");
        assert_eq!(Filters::from_indices(0, 0, 2).sort, Sort::Relevance);
    }

    #[test]
    fn sp_matches_youtubes_filter_parameter() {
        // Videos only: yt-dlp's `ytsearch` parameter and RustyPipe's own test value.
        assert_eq!(Filters::default().params(), "EgIQAfABAQ==");
        assert_eq!(Filters::default().sp(), None);
        // Popular, this week, over 20 min (sort 3; date 3, type 1, length 2).
        assert_eq!(Filters::from_indices(2, 3, 1).sp().as_deref(), Some("CAMSBggDEAEYAvABAQ=="));
        assert_eq!(Filters::from_indices(1, 0, 0).sp().as_deref(), Some("EgQIAhAB8AEB"));
        assert_eq!(Filters::from_indices(0, 2, 0).sp().as_deref(), Some("EgQQARgD8AEB"));
        assert_eq!(Filters::from_indices(0, 0, 1).sp().as_deref(), Some("CAMSAhAB8AEB"));
    }

    /// Live network test: `cargo test -p daily-wisp-core --features rustypipe -- --ignored live_search`.
    #[test]
    #[ignore]
    fn live_search() {
        let p = page_blocking("rust programming", Filters::default(), None).unwrap();
        assert!(!p.results.is_empty());
        let next = p.next.clone().expect("a second page");
        let p2 = page_blocking("rust programming", Filters::default(), Some(&next)).unwrap();
        assert!(!p2.results.is_empty());
        eprintln!("page 1: {} in {:?}, page 2: {} in {:?}", p.results.len(), p.took, p2.results.len(), p2.took);
    }
}

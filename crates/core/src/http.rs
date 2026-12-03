//! Blocking HTTP fetcher on `ureq` (feature `http`, on by default).
//!
//! One shared agent reuses connections to the same host; every request has a
//! hard timeout and a body cap, so one slow or huge response cannot stall a
//! polling pass or use much RAM (handover sections 8 and 17).

use std::time::Duration;

use crate::poll::{Fetcher, Request, Response};

/// YouTube channel feeds are ~30-60 KB; anything far beyond that is not a feed.
const MAX_BODY: u64 = 2 * 1024 * 1024;

pub struct HttpFetcher {
    agent: ureq::Agent,
}

impl HttpFetcher {
    pub fn new() -> Self {
        Self::with_timeout(Duration::from_secs(20))
    }

    /// `timeout` bounds each whole request, connect to last byte.
    pub fn with_timeout(timeout: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .user_agent(concat!("minimal-feed/", env!("CARGO_PKG_VERSION")))
            .build();
        HttpFetcher { agent: config.into() }
    }
}

impl HttpFetcher {
    /// A plain GET for binary bodies (thumbnails). Anything but 200, or a body over `limit`, is an error.
    pub fn get_bytes(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        let mut resp = self.agent.get(url).call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        resp.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| e.to_string())
    }

    /// Where `url` ends up after redirects, asking for one byte. googlevideo answers its stream URLs
    /// with a redirect to another server, which ffmpeg's ranged reads need up front (youtube_play).
    pub fn final_url(&self, url: &str) -> Result<String, String> {
        use ureq::ResponseExt;
        let resp = self.agent.get(url).header("Range", "bytes=0-0").call().map_err(|e| e.to_string())?;
        match resp.status().as_u16() {
            200 | 206 => Ok(resp.get_uri().to_string()),
            s => Err(format!("HTTP {s}")),
        }
    }

    /// A GET with extra headers (API keys, bearer tokens). Returns status and body for any status.
    pub fn get_text(&self, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String), String> {
        self.get_text_limit(url, headers, MAX_BODY)
    }

    /// Like `get_text`, with its own body cap for pages bigger than an API reply.
    pub fn get_text_limit(&self, url: &str, headers: &[(&str, &str)], limit: u64) -> Result<(u16, String), String> {
        let mut builder = self.agent.get(url);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        let mut resp = builder.call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().with_config().limit(limit).read_to_string().map_err(|e| e.to_string())?;
        Ok((status, body))
    }

    /// A POST with a text body (GraphQL). Returns status and body for any status.
    pub fn post_text(&self, url: &str, headers: &[(&str, &str)], body: &str) -> Result<(u16, String), String> {
        let mut builder = self.agent.post(url);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        let mut resp = builder.send(body).map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().with_config().limit(MAX_BODY).read_to_string().map_err(|e| e.to_string())?;
        Ok((status, body))
    }

    /// A form POST (OAuth endpoints). Returns status and body for any status.
    pub fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<(u16, String), String> {
        let mut resp = self.agent.post(url).send_form(form.iter().copied()).map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().with_config().limit(MAX_BODY).read_to_string().map_err(|e| e.to_string())?;
        Ok((status, body))
    }
}

impl Default for HttpFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Fetcher for HttpFetcher {
    fn get(&self, req: &Request) -> Result<Response, String> {
        let mut builder = self.agent.get(&req.url);
        if let Some(etag) = &req.etag {
            builder = builder.header("If-None-Match", etag);
        }
        if let Some(lm) = &req.last_modified {
            builder = builder.header("If-Modified-Since", lm);
        }
        let mut resp = builder.call().map_err(|e| e.to_string())?;

        let header = |name: &str| {
            resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
        };
        let status = resp.status().as_u16();
        let etag = header("etag");
        let last_modified = header("last-modified");
        // Only the delta-seconds form; an HTTP date falls back to normal backoff.
        let retry_after = header("retry-after").and_then(|v| v.trim().parse().ok());

        let body = if status == 200 {
            resp.body_mut()
                .with_config()
                .limit(MAX_BODY)
                .read_to_string()
                .map_err(|e| e.to_string())?
        } else {
            String::new()
        };
        Ok(Response { status, etag, last_modified, retry_after, body })
    }
}

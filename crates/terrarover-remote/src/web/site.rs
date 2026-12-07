//! Static files served to the browser (the pilot page, ADR 0015 § 1).
//!
//! The files are given by the composition root; the real pilot page
//! (`terrarover-pilot-web`, step 7 of the ADR 0015 plan) will be embedded in
//! the binary. Until then, [`StaticSite::placeholder`] serves a page that
//! says so.

use std::borrow::Cow;
use std::collections::HashMap;

/// One file: media type and content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticFile {
    /// `Content-Type` header value.
    pub content_type: &'static str,
    /// Content (usually embedded with `include_bytes!`).
    pub body: Cow<'static, [u8]>,
}

/// Files served over HTTPS, by absolute path (`/index.html`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StaticSite {
    files: HashMap<String, StaticFile>,
}

impl StaticSite {
    /// Empty site.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds (or replaces) the file served at `path`, which must start with
    /// `/`; `/` itself serves `/index.html`.
    #[must_use]
    pub fn with_file(
        mut self,
        path: &str,
        content_type: &'static str,
        body: impl Into<Cow<'static, [u8]>>,
    ) -> Self {
        self.files.insert(
            path.to_owned(),
            StaticFile {
                content_type,
                body: body.into(),
            },
        );
        self
    }

    /// File served at `path`, if any.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&StaticFile> {
        self.files.get(path)
    }

    /// Page shown until the pilot client exists.
    #[must_use]
    pub fn placeholder() -> Self {
        Self::new().with_file(
            "/index.html",
            "text/html; charset=utf-8",
            &b"<!DOCTYPE html><html lang=\"fr\"><meta charset=\"utf-8\">\
<title>TerraRover</title><h1>TerraRover</h1>\
<p>Le client de pilotage n'est pas encore install\xc3\xa9.</p></html>"[..],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_found_by_path() {
        let site = StaticSite::new().with_file("/app.js", "text/javascript", &b"x"[..]);
        assert_eq!(site.get("/app.js").unwrap().body.as_ref(), b"x");
        assert!(site.get("/other").is_none());
        assert!(StaticSite::placeholder().get("/index.html").is_some());
    }
}

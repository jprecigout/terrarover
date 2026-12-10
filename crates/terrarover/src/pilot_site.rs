//! Browser pilot page embedded in the binary (ADR 0015 § 1, step 7).
//!
//! The page is built by `scripts/build-pilot-web.sh` and embedded by
//! `build.rs` (cfg `pilot_web`): the rover serves it from memory, so the code
//! that handles the key always comes with the binary it talks to (no file to
//! install, nothing to tamper with on the SD card). A binary built without
//! the page serves [`StaticSite::placeholder`], which says so.

use terrarover_remote::web::StaticSite;

/// Whether the pilot page is embedded in this binary.
pub const EMBEDDED: bool = cfg!(pilot_web);

/// Media types of the page files.
const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
/// Required by `WebAssembly.instantiateStreaming`, which the glue uses.
const WASM: &str = "application/wasm";

/// Site served by `remote-web`: the pilot page if embedded, the placeholder
/// otherwise.
#[must_use]
pub fn site() -> StaticSite {
    embedded().unwrap_or_else(StaticSite::placeholder)
}

/// The embedded page (same file list as `build.rs`).
#[cfg(pilot_web)]
fn embedded() -> Option<StaticSite> {
    /// Embeds one file of the directory chosen by `build.rs`.
    macro_rules! page_file {
        ($name:literal) => {
            &include_bytes!(concat!(env!("TERRAROVER_PILOT_WEB_DIR"), "/", $name))[..]
        };
    }
    Some(
        StaticSite::new()
            .with_file("/index.html", HTML, page_file!("index.html"))
            .with_file("/style.css", CSS, page_file!("style.css"))
            .with_file("/app.js", JAVASCRIPT, page_file!("app.js"))
            .with_file(
                "/terrarover_pilot_web.js",
                JAVASCRIPT,
                page_file!("terrarover_pilot_web.js"),
            )
            .with_file(
                "/terrarover_pilot_web_bg.wasm",
                WASM,
                page_file!("terrarover_pilot_web_bg.wasm"),
            ),
    )
}

/// No embedded page in this build.
#[cfg(not(pilot_web))]
const fn embedded() -> Option<StaticSite> {
    // The media types are only used by the embedded page.
    let _ = (HTML, CSS, JAVASCRIPT, WASM);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_always_has_an_index_page() {
        let site = site();
        let index = site.get("/index.html").expect("index page");
        assert_eq!(index.content_type, HTML);
    }

    #[test]
    fn embedded_page_has_every_file_with_its_media_type() {
        let site = site();
        let files = [
            ("/style.css", CSS),
            ("/app.js", JAVASCRIPT),
            ("/terrarover_pilot_web.js", JAVASCRIPT),
            ("/terrarover_pilot_web_bg.wasm", WASM),
        ];
        for (path, media_type) in files {
            let file = site.get(path);
            // Every file with the page, none with the placeholder.
            assert_eq!(file.is_some(), EMBEDDED, "{path}");
            if let Some(file) = file {
                assert_eq!(file.content_type, media_type, "{path}");
                assert!(!file.body.is_empty(), "{path} is empty");
            }
        }
        if EMBEDDED {
            // WebAssembly magic number: the module is not a stray text file.
            let wasm = site.get("/terrarover_pilot_web_bg.wasm").unwrap();
            assert_eq!(&wasm.body[..4], b"\0asm");
        }
    }
}

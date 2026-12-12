//! The static assets, embedded at compile time so the binary is the whole service.
//!
//! The page's markup comes from `crate::page::document()`; `web/` holds only what Rust cannot do
//! in the browser. `sw.js` carries the token `__BUILD__`, replaced by a hash over every asset so
//! a deploy activates a new service worker and the old shell cache is dropped.
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

pub const APP_JS: &str = include_str!("../../../../web/app.js");
pub const CORE_JS: &str = include_str!("../../../../web/core.js");
pub const STYLE_CSS: &str = include_str!("../../../../web/style.css");
pub const MANIFEST: &str = include_str!("../../../../web/manifest.webmanifest");
pub const ICON_SVG: &str = include_str!("../../../../web/icon.svg");
pub const ICON_PNG: &[u8] = include_bytes!("../../../../web/icon-180.png");
pub const SW_TEMPLATE: &str = include_str!("../../../../web/sw.js");

/// `robots.txt` is one fixed line, so it lives here rather than in `web/`.
pub const ROBOTS_TXT: &str = "User-agent: *\nDisallow: /\n";

/// The token `sw.js` carries in place of the build hash.
pub const BUILD_TOKEN: &str = "__BUILD__";

pub const HTML: &str = "text/html; charset=utf-8";
pub const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
pub const CSS: &str = "text/css; charset=utf-8";
pub const MANIFEST_JSON: &str = "application/manifest+json";
pub const SVG: &str = "image/svg+xml";
pub const PNG: &str = "image/png";
pub const TEXT: &str = "text/plain; charset=utf-8";

/// Rendered once per process: the page document, the build hash and the final `sw.js`.
#[derive(Default)]
pub struct Assets {
    document: OnceLock<String>,
    build: OnceLock<String>,
    sw: OnceLock<String>,
}

impl Assets {
    pub fn new() -> Self {
        Self::default()
    }

    /// The one document served at `/`: no data, identical for every visitor.
    pub fn document(&self) -> &str {
        self.document.get_or_init(crate::page::document)
    }

    /// The first 16 hex characters of sha256 over every asset, the page included.
    pub fn build(&self) -> &str {
        self.build.get_or_init(|| {
            let mut hasher = Sha256::new();
            hasher.update(self.document().as_bytes());
            for part in [
                APP_JS,
                CORE_JS,
                STYLE_CSS,
                MANIFEST,
                ICON_SVG,
                SW_TEMPLATE,
                ROBOTS_TXT,
            ] {
                hasher.update(part.as_bytes());
            }
            hasher.update(ICON_PNG);
            digest_hex(&hasher.finalize())
        })
    }

    /// `sw.js` with the build token replaced. The template is hashed, never the output, so the
    /// hash cannot depend on itself.
    pub fn sw(&self) -> &str {
        self.sw
            .get_or_init(|| SW_TEMPLATE.replace(BUILD_TOKEN, self.build()))
    }
}

fn digest_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(16);
    for byte in digest {
        if out.len() >= 16 {
            break;
        }
        out.push_str(&format!("{byte:02x}"));
    }
    out.truncate(16);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sw_is_served_with_a_16_hex_build_and_no_token() {
        let assets = Assets::new();
        let build = assets.build();
        assert_eq!(build.len(), 16);
        assert!(build.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let sw = assets.sw();
        assert!(!sw.contains(BUILD_TOKEN));
        assert!(sw.contains(build));
    }

    #[test]
    fn every_asset_is_non_empty_and_has_a_type() {
        assert!(!APP_JS.is_empty());
        assert!(!CORE_JS.is_empty());
        assert!(!STYLE_CSS.is_empty());
        assert!(!ICON_PNG.is_empty());
        assert!(MANIFEST.contains("dulynoted"));
        assert!(ROBOTS_TXT.contains("Disallow: /"));
        for content_type in [HTML, JAVASCRIPT, CSS, MANIFEST_JSON, SVG, PNG, TEXT] {
            assert!(!content_type.is_empty());
        }
    }
}

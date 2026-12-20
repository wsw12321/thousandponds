//! Exact URL matching only. No request can cause a filesystem lookup.
type Asset = (&'static str, &'static str, &'static [u8]);
const ASSETS: &[Asset] = include!(concat!(env!("OUT_DIR"), "/assets.rs"));

pub(super) fn get(path: &str) -> Option<(&'static str, &'static [u8])> {
    let path = if path == "/" { "/index.html" } else { path };
    ASSETS
        .iter()
        .find(|(url, _, _)| *url == path)
        .map(|(_, mime, bytes)| (*mime, *bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_packaged_documents_are_addressable() {
        for path in [
            "",
            "//index.html",
            "/./index.html",
            "/assets/",
            "/assets/../index.html",
            "/assets/%2e%2e/index.html",
            "/assets/index.js.map",
            "/api/v1/session",
            "/.env",
        ] {
            assert!(get(path).is_none(), "{path}");
        }
        assert_eq!(get("/"), get("/index.html"));
        if ASSETS.is_empty() {
            assert!(get("/").is_none());
            return;
        }
        assert_eq!(ASSETS.len(), 4);
        for (url, mime, bytes) in ASSETS {
            assert!(!bytes.is_empty());
            assert_eq!(get(url), Some((*mime, *bytes)));
            assert!(get(&format!("{url}.map")).is_none());
        }
    }
}

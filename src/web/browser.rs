//! Serving-browser classification from request headers.
//!
//! `Sec-CH-UA` brand matching comes first because Brave sends a
//! User-Agent identical to Chrome's; the "Brave" brand in Sec-CH-UA is the
//! only Brave/Chrome differentiator. UA fallback covers Edge (`Edg/`),
//! Firefox, Chrome, and Safari. Anything unrecognized is `Unknown`, which
//! disables every serving-browser rule (fail-open, pre-feature behavior).
//! Spec: docs/superpowers/specs/2026-12-01-web-self-browser-skip-design.md

/// The browser family serving the current Web UI session. `Unknown`
/// disables every serving-browser rule (fail-open, pre-feature behavior).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserFamily {
    Brave,
    Chrome,
    Edge,
    Safari,
    Firefox,
    Unknown,
}

impl BrowserFamily {
    /// Lowercase stable id used in JSON payloads (`GET /api/session`).
    pub fn as_str(self) -> &'static str {
        match self {
            BrowserFamily::Brave => "brave",
            BrowserFamily::Chrome => "chrome",
            BrowserFamily::Edge => "edge",
            BrowserFamily::Safari => "safari",
            BrowserFamily::Firefox => "firefox",
            BrowserFamily::Unknown => "unknown",
        }
    }
}

fn header_values<'a>(
    headers: &'a [(String, String)],
    name: &'a str,
) -> impl Iterator<Item = &'a str> {
    headers
        .iter()
        .filter(move |(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Splits a Sec-CH-UA value into raw brand tokens. The GREASE brand
/// `"Not A;Brand"` splits on its inner `;` too, but such tokens never match
/// the real brands below, so the noise is harmless.
fn sec_ch_ua_brands(value: &str) -> Vec<&str> {
    value
        .split(',')
        .filter_map(|brand| brand.split(';').next())
        .map(|brand| brand.trim().trim_matches('"'))
        .filter(|brand| !brand.is_empty())
        .collect()
}

/// Classifies the browser family from request headers. Chrome's UA token
/// is checked before Safari's because Chrome also advertises `Safari/`.
pub fn classify_browser(headers: &[(String, String)]) -> BrowserFamily {
    for value in header_values(headers, "Sec-CH-UA") {
        let brands = sec_ch_ua_brands(value);
        if brands.contains(&"Brave") {
            return BrowserFamily::Brave;
        }
        if brands.contains(&"Microsoft Edge") {
            return BrowserFamily::Edge;
        }
        if brands.contains(&"Google Chrome") {
            return BrowserFamily::Chrome;
        }
    }
    for ua in header_values(headers, "User-Agent") {
        if ua.contains("Edg/") {
            return BrowserFamily::Edge;
        }
        if ua.contains("Firefox/") {
            return BrowserFamily::Firefox;
        }
        if ua.contains("Chrome/") {
            return BrowserFamily::Chrome;
        }
        if ua.contains("Chromium/") {
            return BrowserFamily::Unknown;
        }
        if ua.contains("Safari/") {
            return BrowserFamily::Safari;
        }
    }
    BrowserFamily::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    const CHROME_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    #[test]
    fn brave_is_detected_via_sec_ch_ua() {
        let headers = h(&[
            ("User-Agent", CHROME_UA),
            ("Sec-CH-UA", "\"Chromium\";v=\"131\", \"Brave\";v=\"1.83\""),
        ]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Brave);
    }

    #[test]
    fn chrome_is_detected_via_sec_ch_ua() {
        let headers = h(&[
            ("User-Agent", CHROME_UA),
            (
                "Sec-CH-UA",
                "\"Chromium\";v=\"131\", \"Google Chrome\";v=\"131\"",
            ),
        ]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Chrome);
    }

    #[test]
    fn edge_is_detected_via_user_agent_token() {
        let headers = h(&[(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        )]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Edge);
    }

    #[test]
    fn safari_is_detected_via_user_agent() {
        let headers = h(&[(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15",
        )]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Safari);
    }

    #[test]
    fn firefox_is_detected_via_user_agent() {
        let headers = h(&[(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:134.0) Gecko/20100101 Firefox/134.0",
        )]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Firefox);
    }

    #[test]
    fn plain_chromium_is_unknown() {
        let headers = h(&[
            (
                "User-Agent",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chromium/131.0.0.0 Safari/537.36",
            ),
            ("Sec-CH-UA", "\"Chromium\";v=\"131\""),
        ]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Unknown);
    }

    #[test]
    fn curl_and_missing_headers_are_unknown() {
        assert_eq!(
            classify_browser(&h(&[("User-Agent", "curl/8.4.0")])),
            BrowserFamily::Unknown
        );
        assert_eq!(classify_browser(&[]), BrowserFamily::Unknown);
    }

    #[test]
    fn sec_ch_ua_parsing_tolerates_quoting_and_case() {
        let headers = h(&[
            ("user-agent", CHROME_UA),
            (
                "sec-ch-ua",
                " \"Brave\" ;v=\"1.83\", \"Chromium\";v=\"131\" ",
            ),
        ]);
        assert_eq!(classify_browser(&headers), BrowserFamily::Brave);
    }

    #[test]
    fn family_strings_are_stable() {
        assert_eq!(BrowserFamily::Brave.as_str(), "brave");
        assert_eq!(BrowserFamily::Chrome.as_str(), "chrome");
        assert_eq!(BrowserFamily::Edge.as_str(), "edge");
        assert_eq!(BrowserFamily::Safari.as_str(), "safari");
        assert_eq!(BrowserFamily::Firefox.as_str(), "firefox");
        assert_eq!(BrowserFamily::Unknown.as_str(), "unknown");
    }
}

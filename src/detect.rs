use std::sync::LazyLock;

use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Links,
    Base64,
    Clash,
    Happ,
    Incy,
    Xray,
}

const FORMATS: &[(&str, Format)] = &[
    ("links", Format::Links),
    ("base64", Format::Base64),
    ("clash", Format::Clash),
    ("happ", Format::Happ),
    ("incy", Format::Incy),
    ("xray", Format::Xray),
];

impl Format {
    pub fn as_str(self) -> &'static str {
        FORMATS
            .iter()
            .find(|(_, f)| *f == self)
            .map_or("", |(s, _)| s)
    }

    pub fn parse(s: &str) -> Option<Self> {
        FORMATS.iter().find(|(name, _)| *name == s).map(|(_, f)| *f)
    }
}

/// First match wins.
const CLIENTS: &[(&str, Format)] = &[
    (
        r"(?i)^(clash|mihomo|flclash|stash|rabbit-hole)",
        Format::Clash,
    ),
    (r"(?i)^happ", Format::Happ),
    (r"^INCY/", Format::Incy),
    (r"(?i)^(v2rayng|v2rayn|streisand|ktor-client)", Format::Xray),
];

/// Platform markers searched for in the User-Agent and `x-device-os`.
const PLATFORMS: &[(&str, &str)] = &[
    (r"(?i)android|v2rayng", "android"),
    (
        r"(?i)ios|iphone|ipad|mac|darwin|streisand|shadowrocket",
        "apple",
    ),
];

fn compile<T: Copy>(rules: &[(&str, T)]) -> Vec<(Regex, T)> {
    rules
        .iter()
        .map(|(p, v)| (Regex::new(p).expect("built-in pattern"), *v))
        .collect()
}

static CLIENT_RE: LazyLock<Vec<(Regex, Format)>> = LazyLock::new(|| compile(CLIENTS));
static PLATFORM_RE: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| compile(PLATFORMS));

pub fn detect(ua: &str) -> Format {
    CLIENT_RE
        .iter()
        .find(|(re, _)| re.is_match(ua))
        .map_or(Format::Base64, |(_, f)| *f)
}

pub fn platform(ua: &str, device_os: &str) -> Option<&'static str> {
    [device_os, ua].into_iter().find_map(|s| {
        PLATFORM_RE
            .iter()
            .find(|(re, _)| re.is_match(s))
            .map(|(_, p)| *p)
    })
}

/// The client's own name, lowercased: `FlClash/0.8 (...)` -> `flclash`.
pub fn app(ua: &str) -> String {
    ua.split(['/', ' '])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub fn is_browser(ua: &str) -> bool {
    ua.starts_with("Mozilla/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_clients() {
        assert_eq!(detect("mihomo/1.19.0"), Format::Clash);
        assert_eq!(detect("clash-verge/2.0.0"), Format::Clash);
        assert_eq!(detect("ClashMeta/1.19.17; mihomo/1.19.17"), Format::Clash);
        assert_eq!(
            detect("Rabbit-Hole/iOS (1.5.0-207; language en_US)"),
            Format::Clash
        );
        assert_eq!(
            detect("Clash-Meta/RabbitHole (Build 180; language ru)"),
            Format::Clash
        );
        assert_eq!(detect("Happ/1.0"), Format::Happ);
        assert_eq!(detect("INCY/2.1/android"), Format::Incy);
        assert_eq!(detect("v2rayNG/1.8.0"), Format::Xray);
        assert_eq!(detect("SFI/1.9"), Format::Base64);
        assert_eq!(detect(""), Format::Base64);
    }

    #[test]
    fn the_device_header_beats_the_user_agent() {
        assert_eq!(platform("INCY/2.1/android", "iOS"), Some("apple"));
        assert_eq!(platform("Happ/3.1/Android", ""), Some("android"));
        assert_eq!(platform("Happ/3.1/macOS", ""), Some("apple"));
        assert_eq!(platform("Happ/3.1/Windows", "Windows"), None);
    }

    #[test]
    fn the_app_is_the_first_user_agent_token() {
        assert_eq!(app("FlClash/0.8.92 clash-verge"), "flclash");
        assert_eq!(app("clash-verge/v2.4.2"), "clash-verge");
        assert_eq!(
            app("Rabbit-Hole/iOS (1.5.0-207; language en_US)"),
            "rabbit-hole"
        );
        assert_eq!(app(""), "");
    }

    #[test]
    fn format_names_round_trip() {
        for (name, f) in FORMATS {
            assert_eq!(Format::parse(name), Some(*f));
            assert_eq!(f.as_str(), *name);
        }
    }
}

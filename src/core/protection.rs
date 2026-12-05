use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::LazyLock;
use url::Url;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    #[default]
    Standard,
    Strict,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct Stats {
    pub blocked: u64,
    pub bytes: u64,
    pub milliseconds: u64,
}

impl Stats {
    pub fn record(&mut self, estimated_bytes: u64) {
        self.blocked = self.blocked.saturating_add(1);
        self.bytes = self.bytes.saturating_add(estimated_bytes);
        self.milliseconds = self.milliseconds.saturating_add(50);
    }
}

static STANDARD: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| parse_list(include_str!("../../filters/standard.hosts"), true));
static STRICT: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| parse_list(include_str!("../../filters/strict.hosts"), false));

fn parse_list(text: &'static str, hosts: bool) -> HashSet<&'static str> {
    text.lines()
        .filter_map(|line| {
            let line = line.split('#').next()?.trim();
            let domain = if hosts {
                line.strip_prefix("0.0.0.0")?.trim()
            } else {
                line
            };
            (domain.contains('.')
                && domain.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'-' | b'.')
                }))
            .then_some(domain)
        })
        .collect()
}

pub fn warm_lists() {
    LazyLock::force(&STANDARD);
    LazyLock::force(&STRICT);
}

pub fn site_key(url: &Url) -> Option<&str> {
    if !matches!(url.scheme(), "http" | "https")
        || matches!(
            url.host_str(),
            Some(super::urls::LOCALHOST_HOST | "aurora.home" | "tauri.localhost")
        )
    {
        return None;
    }
    let url::Host::Domain(host) = url.host()? else {
        return None;
    };
    let host = host.trim_end_matches('.');
    Some(psl::domain_str(host).unwrap_or(host))
}

pub fn blocks(mode: Mode, page: &str, request: &Url) -> bool {
    if mode == Mode::Off {
        return false;
    }
    let Some(domain) = site_key(request) else {
        return false;
    };
    if mode == Mode::Standard && page == domain {
        return false;
    }
    let Some(mut host) = request.domain() else {
        return false;
    };
    host = host.trim_end_matches('.');
    while host.len() >= domain.len() {
        if STANDARD.contains(host) || (mode == Mode::Strict && STRICT.contains(host)) {
            return true;
        }
        let Some((_, parent)) = host.split_once('.') else {
            break;
        };
        host = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_respect_party_boundaries_and_block_only_matching_domains() {
        let ad = Url::parse("https://ads.doubleclick.net/banner.js").unwrap();
        assert!(blocks(Mode::Standard, "example.com", &ad));
        assert!(!blocks(Mode::Standard, "doubleclick.net", &ad));
        assert!(blocks(Mode::Strict, "doubleclick.net", &ad));
        assert!(!blocks(Mode::Off, "example.com", &ad));
        let lookalike = Url::parse("https://doubleclick.net.example.com/banner.js").unwrap();
        assert!(!blocks(Mode::Strict, "example.com", &lookalike));
        let uk = Url::parse("https://login.example.co.uk").unwrap();
        assert_eq!(site_key(&uk), Some("example.co.uk"));
        let home = Url::parse(&super::super::urls::page("home")).unwrap();
        assert_eq!(site_key(&home), None);
        assert!(STANDARD.len() > 30_000);
        assert!(STRICT.len() > 80_000);
    }
}

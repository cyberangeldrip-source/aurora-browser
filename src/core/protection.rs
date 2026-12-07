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
static TELEMETRY: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| parse_list(include_str!("../../filters/telemetry.domains"), false));
static STRICT_EXTRA: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| parse_list(include_str!("../../filters/strict-extra.domains"), false));
static ENGINE: LazyLock<adblock::Engine> = LazyLock::new(|| {
    let mut rules = adblock::lists::FilterSet::new(false);
    for list in [
        include_str!("../../filters/easylist.txt"),
        include_str!("../../filters/easyprivacy.txt"),
        include_str!("../../filters/aurora.txt"),
    ] {
        rules.add_filter_list(list.to_owned(), Default::default());
    }
    adblock::Engine::new_with_filter_set(rules)
});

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
    LazyLock::force(&TELEMETRY);
    LazyLock::force(&STRICT_EXTRA);
    LazyLock::force(&ENGINE);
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

fn hosts_block(mode: Mode, page: &str, request: &Url) -> bool {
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
        if STANDARD.contains(host)
            || TELEMETRY.contains(host)
            || STRICT.contains(host)
            || (mode == Mode::Strict && STRICT_EXTRA.contains(host))
        {
            return true;
        }
        let Some((_, parent)) = host.split_once('.') else {
            break;
        };
        host = parent;
    }
    false
}

pub fn blocks(mode: Mode, page: &Url, resource: &Url, kind: &str, method: &str) -> bool {
    let Some(site) = site_key(page) else {
        return false;
    };
    if mode == Mode::Off || site_key(resource).is_none() {
        return false;
    }
    let host_match = hosts_block(mode, site, resource);
    adblock::request::Request::new(resource.as_str(), page.as_str(), kind, method).map_or(
        host_match,
        |request| {
            let result = ENGINE.check_network_request_subset(&request, false, host_match);
            result.should_block() || (host_match && result.exception.is_none())
        },
    )
}

pub fn cosmetic_selectors(address: &str, classes: &[String], ids: &[String]) -> Vec<String> {
    let rules = ENGINE.url_cosmetic_resources(address);
    let mut selectors: Vec<_> = rules.hide_selectors.into_iter().collect();
    if !rules.generichide {
        selectors.extend(ENGINE.hidden_class_id_selectors(classes, ids, &rules.exceptions));
        selectors.extend([
            r#"img[src*="/banners/"][src*="advertising"]"#.to_owned(),
            r#"object[data*="/banners/"][data*="advertising"]"#.to_owned(),
            r#"embed[src*="/banners/"][src*="advertising"]"#.to_owned(),
            "[data-ad-carousel]".to_owned(),
            r#"[data-testid="ad-carousel"]"#.to_owned(),
            "ins.adsbygoogle".to_owned(),
            "[data-ad-client][data-ad-slot]".to_owned(),
            r#"iframe[id^="google_ads_iframe_"]"#.to_owned(),
        ]);
    }
    selectors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn habr_banner_selectors_apply_to_dynamic_placements_only_on_habr() {
        let current_slider =
            ".container-wrapper:has(> .container > .inner .banner > .inner > .advertising-info)";
        for path in ["/ru/articles/", "/ru/articles/782708/"] {
            let selectors = cosmetic_selectors(&format!("https://habr.com{path}"), &[], &[]);
            assert!(selectors.iter().any(|selector| selector == current_slider));
            assert!(selectors
                .iter()
                .any(|selector| selector == ".fixed-banner-wrapper"));
            assert!(selectors
                .iter()
                .any(|selector| selector == ".tm-article-presenter__banner"));
        }
        assert!(!cosmetic_selectors("https://example.com/", &[], &[])
            .iter()
            .any(|selector| selector == ".fixed-banner-wrapper" || selector == current_slider));

        let markup = scraper::Html::parse_fragment(
            r#"
            <div class="container-wrapper" id="sticker">
              <div class="container"><div class="inner">
                <div class="swiper"><div class="banner">
                  <button class="advertising-button">Реклама</button>
                  <div class="inner"><div class="advertising-info"></div></div>
                </div></div>
              </div></div>
            </div>
            <div class="container-wrapper" id="feed"><div class="container"><div class="inner">
              <article>Статья</article>
            </div></div></div>
            "#,
        );
        let selector = scraper::Selector::parse(current_slider).unwrap();
        let matches: Vec<_> = markup
            .select(&selector)
            .filter_map(|node| node.value().id())
            .collect();
        assert_eq!(matches, ["sticker"]);
    }

    #[test]
    fn modes_respect_party_boundaries_and_block_only_matching_domains() {
        let ad = Url::parse("https://ads.doubleclick.net/banner.js").unwrap();
        assert!(hosts_block(Mode::Standard, "example.com", &ad));
        assert!(!hosts_block(Mode::Standard, "doubleclick.net", &ad));
        assert!(hosts_block(Mode::Strict, "doubleclick.net", &ad));
        assert!(!hosts_block(Mode::Off, "example.com", &ad));
        let lookalike = Url::parse("https://doubleclick.net.example.com/banner.js").unwrap();
        assert!(!hosts_block(Mode::Strict, "example.com", &lookalike));
        let uk = Url::parse("https://login.example.co.uk").unwrap();
        assert_eq!(site_key(&uk), Some("example.co.uk"));
        let home = Url::parse(&super::super::urls::page("home")).unwrap();
        assert_eq!(site_key(&home), None);
        assert!(STANDARD.len() > 30_000);
        assert!(STRICT.len() > 80_000);
    }

    #[test]
    fn both_modes_block_first_party_ad_assets_without_blocking_ordinary_scripts() {
        let website = Url::parse("https://example.com/").unwrap();
        let script = website.join("ads/ads.js").unwrap();
        let ordinary = website.join("scripts/checkout.js").unwrap();
        for mode in [Mode::Standard, Mode::Strict] {
            assert!(blocks(mode, &website, &script, "script", "GET"));
            assert!(!blocks(mode, &website, &ordinary, "script", "GET"));
        }
        assert!(!blocks(Mode::Off, &website, &script, "script", "GET"));
    }
}

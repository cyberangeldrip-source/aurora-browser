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
        include_str!("../../filters/ruadlist.txt"),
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

fn hosts_block(mode: Mode, page: &str, request: &Url, domain: &str) -> bool {
    if mode == Mode::Off {
        return false;
    }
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
    let Some(domain) = site_key(resource) else {
        return false;
    };
    let Some(site) = site_key(page) else {
        return false;
    };
    if mode == Mode::Off {
        return false;
    }
    let host_match = hosts_block(mode, site, resource, domain);
    adblock::request::Request::new(resource.as_str(), page.as_str(), kind, method).map_or(
        host_match,
        |request| {
            let result = ENGINE.check_network_request_subset(&request, false, host_match);
            result.should_block() || (host_match && result.exception.is_none())
        },
    )
}

pub struct CosmeticRules {
    pub selectors: Vec<String>,
    pub exceptions: Option<HashSet<String>>,
}

pub fn dynamic_selectors(
    exceptions: &HashSet<String>,
    classes: &[String],
    ids: &[String],
) -> Vec<String> {
    ENGINE.hidden_class_id_selectors(classes, ids, exceptions)
}

pub fn cosmetic_rules(address: &str) -> CosmeticRules {
    let rules = ENGINE.url_cosmetic_resources(address);
    let mut selectors: Vec<_> = rules.hide_selectors.into_iter().collect();
    if !rules.generichide {
        selectors.extend([
            r#"img[src*="/banners/"][src*="advertising"]"#.to_owned(),
            r#"object[data*="/banners/"][data*="advertising"]"#.to_owned(),
            r#"embed[src*="/banners/"][src*="advertising"]"#.to_owned(),
            "[data-ad-carousel]".to_owned(),
            r#"[data-testid="ad-carousel"]"#.to_owned(),
            "ins.adsbygoogle".to_owned(),
            "[data-ad-client][data-ad-slot]".to_owned(),
            r#"iframe[id^="google_ads_iframe_"]"#.to_owned(),
            r#"[id^="yandex_rtb_"]"#.to_owned(),
            r#"[id^="div-gpt-ad-"]"#.to_owned(),
            r#"[id^="adfox_"]"#.to_owned(),
            r#"[data-adfox-id]"#.to_owned(),
            r#"[data-ad-unit-path]"#.to_owned(),
            r#"[data-advertisement-id]"#.to_owned(),
            r#"iframe[src*="//an.yandex.ru/"]"#.to_owned(),
            r#"iframe[src*=".doubleclick.net/"]"#.to_owned(),
        ]);
        selectors.retain(|selector| !rules.exceptions.contains(selector));
    }
    CosmeticRules {
        selectors,
        exceptions: (!rules.generichide).then_some(rules.exceptions),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_banners_respect_generic_hide_exceptions() {
        let exceptions = cosmetic_rules("https://cinema.example.org/")
            .exceptions
            .unwrap();
        let classes = ["ad-slot".to_owned(), "movie-player".to_owned()];
        let selectors = dynamic_selectors(&exceptions, &classes, &[]);
        assert!(selectors.iter().any(|rule| rule == ".ad-slot"));
        assert!(!selectors.iter().any(|rule| rule == ".movie-player"));
        assert!(cosmetic_rules("http://localhost:41376/")
            .exceptions
            .is_none());
    }

    #[test]
    fn video_ads_are_blocked_without_intercepting_the_movie() {
        let page = Url::parse("https://cinema.example.org/watch").unwrap();
        for (resource, kind) in [
            ("/player/vast.xml?slot=1", "xmlhttprequest"),
            ("/player/preroll.mp4?token=1", "media"),
            ("/player/vmap.xml", "xmlhttprequest"),
            ("https://cwadpreroll.club/serve.js", "script"),
        ] {
            let target = page.join(resource).unwrap();
            for mode in [Mode::Standard, Mode::Strict] {
                assert!(blocks(mode, &page, &target, kind, "GET"), "{target}");
            }
            assert!(!blocks(Mode::Off, &page, &target, kind, "GET"));
        }
        for resource in [
            "/video/movie.m3u8",
            "/video/seg-1.ts",
            "/film/vast-ocean.mp4",
        ] {
            let target = page.join(resource).unwrap();
            assert!(
                !blocks(Mode::Strict, &page, &target, "media", "GET"),
                "{target}"
            );
        }
    }

    #[test]
    fn habr_banner_selectors_apply_to_dynamic_placements_only_on_habr() {
        let current_slider =
            ".container-wrapper:has(> .container > .inner .banner > .inner > .advertising-info)";
        for path in ["/ru/articles/", "/ru/articles/782708/"] {
            let selectors = cosmetic_rules(&format!("https://habr.com{path}")).selectors;
            assert!(selectors.iter().any(|selector| selector == current_slider));
            assert!(selectors
                .iter()
                .any(|selector| selector == ".fixed-banner-wrapper"));
            assert!(selectors
                .iter()
                .any(|selector| selector == ".tm-article-presenter__banner"));
        }
        assert!(!cosmetic_rules("https://example.com/")
            .selectors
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
        let matches_host =
            |mode, page, url: &Url| hosts_block(mode, page, url, site_key(url).unwrap());
        assert!(matches_host(Mode::Standard, "example.com", &ad));
        assert!(!matches_host(Mode::Standard, "doubleclick.net", &ad));
        assert!(matches_host(Mode::Strict, "doubleclick.net", &ad));
        assert!(!matches_host(Mode::Off, "example.com", &ad));
        let lookalike = Url::parse("https://doubleclick.net.example.com/banner.js").unwrap();
        assert!(!matches_host(Mode::Strict, "example.com", &lookalike));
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

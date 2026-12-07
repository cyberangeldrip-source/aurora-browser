use std::cell::RefCell;
use std::rc::Rc;
use tauri::{AppHandle, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, DOMContentLoadedEventHandler, ExecuteScriptCompletedHandler,
    NavigationStartingEventHandler, WebResourceRequestedEventHandler,
};
use windows::core::{w, Interface, HSTRING, PWSTR};

use crate::core::{protection, store::AppState};

pub unsafe fn attach(view: &ICoreWebView2, app: &AppHandle, id: u32) -> windows::core::Result<()> {
    // Chromium rejects a subresource redirect to about:blank as a network error.
    // An empty 204 would still resolve fetch(), including opaque no-CORS requests.
    let response = view
        .cast::<ICoreWebView2_2>()?
        .Environment()?
        .CreateWebResourceResponse(
            None,
            307,
            w!("Blocked by Aurora"),
            w!("Location: about:blank\r\nCache-Control: no-store"),
        )?;
    let cosmetic_app = app.clone();
    let app = app.clone();
    let initial_page = app
        .state::<AppState>()
        .store_guard()
        .tabs
        .tabs
        .iter()
        .find(|tab| tab.id == id)
        .and_then(|tab| page_site(&tab.url));
    let cached_page = Rc::new(RefCell::new(initial_page));
    let starting = cached_page.clone();
    let mut token = 0;
    view.add_NavigationStarting(
        &NavigationStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut raw = PWSTR::null();
                args.Uri(&mut raw)?;
                let address = take_pwstr(raw);
                let page = page_site(&address);
                if page.is_some()
                    || crate::core::urls::internal_path(&address).is_some()
                    || address.starts_with("file:")
                {
                    *starting.borrow_mut() = page;
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut kind = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
        args.ResourceContext(&mut kind)?;
        let request = args.Request()?;
        let mut raw = PWSTR::null();
        if kind == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT
            && !(request
                .Headers()?
                .GetHeader(w!("Sec-Fetch-Dest"), &mut raw)
                .is_ok()
                && matches!(take_pwstr(raw).as_str(), "iframe" | "frame"))
        {
            return Ok(());
        }
        let kind_name = match kind {
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => "subdocument",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => "media",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
            | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH => "xmlhttprequest",
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING => "ping",
            _ => "other",
        };
        let state = app.state::<AppState>();
        let source = cached_page.borrow();
        let Some((page, site)) = source.as_ref() else {
            return Ok(());
        };
        let (mode, private) = {
            let store = state.store_guard();
            let Some(tab) = store.tabs.tabs.iter().find(|tab| tab.id == id) else {
                return Ok(());
            };
            let mode = store.settings.protection_for(site);
            if mode == protection::Mode::Off {
                return Ok(());
            }
            (mode, tab.private)
        };
        let mut raw = PWSTR::null();
        request.Uri(&mut raw)?;
        let target = take_pwstr(raw);
        request.Method(&mut raw)?;
        let method = take_pwstr(raw);
        if !url::Url::parse(&target)
            .is_ok_and(|url| protection::blocks(mode, page, &url, kind_name, &method))
        {
            return Ok(());
        }
        drop(source);
        args.SetResponse(&response)?;
        if !private {
            let bytes = match kind {
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => 30_000,
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => 20_000,
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => 75_000,
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => 24_000,
                _ => 4_000,
            };
            state.record_block(bytes);
        }
        Ok(())
    }));
    view.add_WebResourceRequested(&handler, &mut token)?;
    for pattern in [w!("http://*"), w!("https://*")] {
        let context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
        if let Ok(advanced) = view.cast::<ICoreWebView2_22>() {
            advanced.AddWebResourceRequestedFilterWithRequestSourceKinds(
                pattern,
                context,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        } else {
            view.AddWebResourceRequestedFilter(pattern, context)?;
        }
    }
    view.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
        &DOMContentLoadedEventHandler::create(Box::new(move |sender, _| {
            if let Some(view) = sender {
                apply_cosmetic(view, &cosmetic_app, id)?;
            }
            Ok(())
        })),
        &mut token,
    )?;
    Ok(())
}

unsafe fn apply_cosmetic(
    view: ICoreWebView2,
    app: &AppHandle,
    id: u32,
) -> windows::core::Result<()> {
    let mut raw = PWSTR::null();
    view.Source(&mut raw)?;
    let address = take_pwstr(raw);
    let Ok(url) = url::Url::parse(&address) else {
        return Ok(());
    };
    let Some(site) = protection::site_key(&url).map(str::to_owned) else {
        return Ok(());
    };
    if !cosmetic_enabled(app, id, &site) {
        return Ok(());
    }
    let app = app.clone();
    let target_view = view.clone();
    let callback = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
        if status.is_err() || !cosmetic_enabled(&app, id, &site) {
            return Ok(());
        }
        let Ok((classes, ids)) = serde_json::from_str::<(Vec<String>, Vec<String>)>(&result) else {
            return Ok(());
        };
        let selectors = protection::cosmetic_selectors(&address, &classes, &ids);
        if selectors.is_empty() {
            return Ok(());
        }
        let script = format!(
            r#"(() => {{
                if (location.href !== {}) return;
                const styles = new CSSStyleSheet();
                for (const selector of {}) {{
                    try {{ styles.insertRule(selector + ' {{ display: none !important; }}'); }} catch {{}}
                }}
                document.adoptedStyleSheets = [...document.adoptedStyleSheets, styles];
            }})()"#,
            serde_json::json!(address),
            serde_json::json!(selectors),
        );
        target_view.ExecuteScript(
            &HSTRING::from(script),
            None::<&ICoreWebView2ExecuteScriptCompletedHandler>,
        )
    }));
    view.ExecuteScript(w!(r#"(() => {
        const classes = new Set(), ids = new Set(), elements = document.createTreeWalker(document, 1);
        for (let i = 0, e; i < 5000 && (e = elements.nextNode()); i++) {
            if (e.id && e.id.length < 200 && ids.size < 4096) ids.add(e.id);
            for (const c of e.classList) if (c.length < 200 && classes.size < 4096) classes.add(c);
        }
        return [[...classes], [...ids]];
    })()"#), &callback)
}

fn cosmetic_enabled(app: &AppHandle, id: u32, site: &str) -> bool {
    let state = app.state::<AppState>();
    let store = state.store_guard();
    store.tabs.tabs.iter().any(|tab| tab.id == id)
        && store.settings.protection_for(site) != protection::Mode::Off
}

fn page_site(address: &str) -> Option<(url::Url, String)> {
    let url = url::Url::parse(address).ok()?;
    let site = protection::site_key(&url)?.to_owned();
    Some((url, site))
}

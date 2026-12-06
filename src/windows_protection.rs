use std::cell::RefCell;
use tauri::{AppHandle, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, DOMContentLoadedEventHandler, ExecuteScriptCompletedHandler,
    WebResourceRequestedEventHandler,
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
    let cached_page = RefCell::new(None::<(String, url::Url, String)>);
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
        let mut source = cached_page.borrow_mut();
        let (mode, private) = {
            let store = state.store_guard();
            let Some(tab) = store.tabs.tabs.iter().find(|tab| tab.id == id) else {
                return Ok(());
            };
            if source
                .as_ref()
                .is_none_or(|(address, _, _)| address != &tab.url)
            {
                *source = url::Url::parse(&tab.url).ok().and_then(|page| {
                    let site = protection::site_key(&page)?.to_owned();
                    Some((tab.url.clone(), page, site))
                });
            }
            let Some((_, _, site)) = source.as_ref() else {
                return Ok(());
            };
            let mode = store
                .settings
                .protection_sites
                .get(site)
                .copied()
                .unwrap_or(store.settings.protection_mode);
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
        let (_, page, _) = source.as_ref().expect("checked page");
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
    let mut token = 0;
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
    {
        let Ok(url) = url::Url::parse(&address) else {
            return Ok(());
        };
        let Some(site) = protection::site_key(&url) else {
            return Ok(());
        };
        let state = app.state::<AppState>();
        let store = state.store_guard();
        if !store.tabs.tabs.iter().any(|tab| tab.id == id)
            || store
                .settings
                .protection_sites
                .get(site)
                .copied()
                .unwrap_or(store.settings.protection_mode)
                == protection::Mode::Off
        {
            return Ok(());
        }
    }
    let target_view = view.clone();
    let callback = ExecuteScriptCompletedHandler::create(Box::new(move |status, result| {
        if status.is_err() {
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

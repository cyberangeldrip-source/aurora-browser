use std::cell::RefCell;
use std::rc::Rc;
use tauri::{AppHandle, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, CallDevToolsProtocolMethodCompletedHandler, DOMContentLoadedEventHandler,
    DevToolsProtocolEventReceivedEventHandler, NavigationStartingEventHandler,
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
    let messages = cosmetic_app.clone();
    let document_rules = Rc::new(RefCell::new(None));
    let active_rules = document_rules.clone();
    let mut last_update = None;
    // Keep page cosmetics separate from Tauri's command IPC. The binding
    // accepts only class/id batches and cannot supply arbitrary CSS.
    let receiver = view.GetDevToolsProtocolEventReceiver(w!("Runtime.bindingCalled"))?;
    receiver.add_DevToolsProtocolEventReceived(
        &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |sender, args| {
            let (Some(view), Some(args)) = (sender, args) else {
                return Ok(());
            };
            let now = std::time::Instant::now();
            if last_update.is_some_and(|last| now.duration_since(last).as_millis() < 60) {
                return Ok(());
            }
            let mut raw = PWSTR::null();
            args.ParameterObjectAsJson(&mut raw)?;
            let json = take_pwstr(raw);
            if json.len() > 131_072 {
                return Ok(());
            }
            let Ok(binding) = serde_json::from_str::<Binding>(&json) else {
                return Ok(());
            };
            if binding.name != "__auroraCosmetic" {
                return Ok(());
            }
            last_update = Some(now);
            let Ok((classes, ids)) =
                serde_json::from_str::<(Vec<String>, Vec<String>)>(&binding.payload)
            else {
                return Ok(());
            };
            if classes.len() + ids.len() > 512 {
                return Ok(());
            }
            view.Source(&mut raw)?;
            let address = take_pwstr(raw);
            let Some((url, site)) = page_site(&address) else {
                return Ok(());
            };
            if !cosmetic_enabled(&messages, id, &site) {
                return Ok(());
            }
            let rules = active_rules.borrow();
            let Some((origin, exceptions)) = rules.as_ref() else {
                return Ok(());
            };
            if &url.origin() != origin {
                return Ok(());
            }
            let selectors = protection::dynamic_selectors(exceptions, &classes, &ids);
            drop(rules);
            if !selectors.is_empty() {
                inject_selectors(&view, &address, &selectors, false)?;
            }
            Ok(())
        })),
        &mut token,
    )?;
    // WebView2 delivers bindingCalled only while Runtime events are enabled.
    let ready = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    view.CallDevToolsProtocolMethod(w!("Runtime.enable"), w!("{}"), &ready)?;
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    view.CallDevToolsProtocolMethod(
        w!("Runtime.addBinding"),
        w!(r#"{"name":"__auroraCosmetic"}"#),
        &done,
    )?;
    view.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
        &DOMContentLoadedEventHandler::create(Box::new(move |sender, _| {
            // Hold the event receiver for the lifetime of this WebView.
            let _receiver = &receiver;
            let Some(view) = sender else { return Ok(()) };
            let mut raw = PWSTR::null();
            document_rules.borrow_mut().take();
            view.Source(&mut raw)?;
            let address = take_pwstr(raw);
            let Some((url, site)) = page_site(&address) else {
                return Ok(());
            };
            if cosmetic_enabled(&cosmetic_app, id, &site) {
                let rules = protection::cosmetic_rules(&address);
                let observe = rules.exceptions.is_some();
                *document_rules.borrow_mut() = rules
                    .exceptions
                    .map(|exceptions| (url.origin(), exceptions));
                if observe || !rules.selectors.is_empty() {
                    inject_selectors(&view, &address, &rules.selectors, observe)?;
                }
            }
            Ok(())
        })),
        &mut token,
    )?;
    Ok(())
}

#[derive(serde::Deserialize)]
struct Binding {
    name: String,
    payload: String,
}

unsafe fn inject_selectors(
    view: &ICoreWebView2,
    address: &str,
    selectors: &[String],
    observe: bool,
) -> windows::core::Result<()> {
    let observer = if observe {
        include_str!("../ui/cosmetic.js")
    } else {
        ""
    };
    let script = format!(
        r#"(() => {{
            if (location.href.split('#')[0] !== {}) return;
            const styles = new CSSStyleSheet();
            for (const selector of {}) {{
                try {{ styles.insertRule(selector + ' {{ display: none !important; }}', styles.cssRules.length); }} catch {{}}
            }}
            if (styles.cssRules.length) document.adoptedStyleSheets = [...document.adoptedStyleSheets, styles];
            {observer}
        }})()"#,
        serde_json::json!(address.split('#').next().unwrap_or_default()),
        serde_json::json!(selectors),
    );
    view.ExecuteScript(
        &HSTRING::from(script),
        None::<&ICoreWebView2ExecuteScriptCompletedHandler>,
    )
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

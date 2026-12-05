use tauri::{AppHandle, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{take_pwstr, WebResourceRequestedEventHandler};
use windows::core::{w, Interface, PWSTR};

use crate::core::{protection, store::AppState};

pub unsafe fn attach(view: &ICoreWebView2, app: &AppHandle, id: u32) -> windows::core::Result<()> {
    let response = view
        .cast::<ICoreWebView2_2>()?
        .Environment()?
        .CreateWebResourceResponse(None, 204, w!("No Content"), w!("Cache-Control: no-store"))?;
    let app = app.clone();
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut kind = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
        args.ResourceContext(&mut kind)?;
        if kind == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
            return Ok(());
        }
        let state = app.state::<AppState>();
        let private = {
            let store = state.store_guard();
            let Some(tab) = store.tabs.tabs.iter().find(|tab| tab.id == id) else {
                return Ok(());
            };
            let Ok(page) = url::Url::parse(&tab.url) else {
                return Ok(());
            };
            let Some(site) = protection::site_key(&page) else {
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
            let mut raw = PWSTR::null();
            args.Request()?.Uri(&mut raw)?;
            let request = take_pwstr(raw);
            if !url::Url::parse(&request).is_ok_and(|url| protection::blocks(mode, site, &url)) {
                return Ok(());
            }
            tab.private
        };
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
    Ok(())
}

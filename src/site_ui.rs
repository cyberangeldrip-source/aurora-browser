use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Manager, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, BasicAuthenticationRequestedEventHandler,
    CallDevToolsProtocolMethodCompletedHandler, ClearBrowsingDataCompletedHandler,
    ContextMenuRequestedEventHandler, GetNonDefaultPermissionSettingsCompletedHandler,
    LaunchingExternalUriSchemeEventHandler, PermissionRequestedEventHandler,
    ScriptDialogOpeningEventHandler, SetPermissionStateCompletedHandler,
};
use windows::core::{Interface, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Shell::{
    AssocQueryStringW, ShellExecuteW, ASSOCF_IS_PROTOCOL, ASSOCSTR_FRIENDLYAPPNAME,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::{
    browser,
    core::{store::AppState, urls},
    layout,
};

const PERMISSIONS: &[(COREWEBVIEW2_PERMISSION_KIND, &str, &str)] = &[
    (
        COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
        "notifications",
        "Уведомления",
    ),
    (COREWEBVIEW2_PERMISSION_KIND_CAMERA, "camera", "Камера"),
    (
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        "microphone",
        "Микрофон",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
        "location",
        "Местоположение",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
        "clipboard",
        "Чтение буфера обмена",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
        "downloads",
        "Несколько загрузок",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY,
        "autoplay",
        "Автовоспроизведение",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS,
        "fonts",
        "Локальные шрифты",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
        "sensors",
        "Датчики",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
        "midi",
        "Устройства MIDI",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE,
        "files",
        "Доступ к файлам",
    ),
    (
        COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT,
        "windows",
        "Управление окнами",
    ),
];

#[derive(Clone, Serialize)]
struct MenuRow {
    label: String,
    #[serde(skip)]
    name: String,
    command: Option<i32>,
    enabled: bool,
    checked: bool,
    separator: bool,
    children: Vec<MenuRow>,
}

impl MenuRow {
    fn allows(&self, wanted: i32) -> bool {
        self.enabled
            && (self.command == Some(wanted)
                || self.children.iter().any(|child| child.allows(wanted)))
    }
}

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Content {
    Permission {
        site: String,
        label: &'static str,
        persistent: bool,
    },
    Script {
        site: String,
        dialog: &'static str,
        message: String,
        initial: String,
        closing: bool,
    },
    External {
        site: String,
        application: String,
    },
    Authentication {
        site: String,
        encrypted: bool,
    },
    PageMenu {
        x: f64,
        y: f64,
        items: Vec<MenuRow>,
        link: bool,
        page_background: bool,
    },
}

#[derive(Clone, Serialize)]
pub struct SiteRequest {
    id: u64,
    tab: u32,
    #[serde(flatten)]
    content: Content,
}

enum Native {
    Permission(
        ICoreWebView2PermissionRequestedEventArgs,
        ICoreWebView2PermissionRequestedEventArgs3,
    ),
    Script(ICoreWebView2ScriptDialogOpeningEventArgs),
    External(String),
    Authentication(ICoreWebView2BasicAuthenticationRequestedEventArgs),
    PageMenu(ICoreWebView2ContextMenuRequestedEventArgs, Option<String>),
}

struct Pending {
    request: SiteRequest,
    native: Native,
    deferral: ICoreWebView2Deferral,
    expires: Instant,
}

thread_local! {
    static NEXT: Cell<u64> = const { Cell::new(1) };
    static PENDING: RefCell<VecDeque<Pending>> = const { RefCell::new(VecDeque::new()) };
}

fn read_string(
    read: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>,
) -> windows::core::Result<String> {
    let mut value = PWSTR::null();
    read(&mut value)?;
    Ok(take_pwstr(value))
}

fn web_origin(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    urls::is_web(&url).then(|| url.origin().ascii_serialization())
}

fn active_tab(app: &AppHandle) -> u32 {
    app.state::<AppState>().store_guard().tabs.active_id
}

fn notify(app: &AppHandle) {
    browser::emit(app, "au://site-ui", ());
}

fn enqueue(
    app: &AppHandle,
    tab: u32,
    content: Content,
    native: Native,
    deferral: ICoreWebView2Deferral,
) {
    let id = NEXT.with(|next| next.replace(next.get() + 1));
    let item = Pending {
        request: SiteRequest { id, tab, content },
        native,
        deferral,
        expires: Instant::now() + Duration::from_secs(60),
    };
    let rejected = PENDING.with_borrow_mut(|pending| {
        if pending.len() >= 24
            || pending
                .iter()
                .filter(|request| request.request.tab == tab)
                .count()
                >= 4
        {
            return Some(item);
        }
        pending.push_back(item);
        None
    });
    if rejected.is_none() {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            browser::defer(&handle, move |app| {
                cancel_matching(&app, |item| item.id == id);
            });
        });
    }
    match rejected {
        None if tab == active_tab(app) => {
            let handle = app.clone();
            browser::defer(&handle, move |app| {
                if active_tab(&app) == tab {
                    notify(&app);
                }
            });
        }
        Some(item) => {
            let _ = item.complete(app, "cancel", "", None, None);
        }
        _ => {}
    }
}

impl Pending {
    fn complete(
        self,
        app: &AppHandle,
        action: &str,
        text: &str,
        command: Option<i32>,
        credentials: Option<Credentials>,
    ) -> Result<(), String> {
        let action = if self.expires > Instant::now() {
            action
        } else {
            "cancel"
        };
        if action != "accept"
            && matches!(self.request.content, Content::Script { closing: true, .. })
        {
            crate::windows::cancel_tab_close(self.request.tab);
            crate::closing::cancel(app, self.request.tab);
        }
        let mut external = None;
        let mut link = None;
        let mut result = Ok(());
        unsafe {
            match self.native {
                Native::Permission(args, extended) => {
                    let persistent = matches!(
                        &self.request.content,
                        Content::Permission {
                            persistent: true,
                            ..
                        }
                    );
                    let allowed = matches!(action, "allow" | "allow_once");
                    let _ = extended
                        .SetSavesInProfile(persistent && matches!(action, "allow" | "block"));
                    let _ = args.SetState(if allowed {
                        COREWEBVIEW2_PERMISSION_STATE_ALLOW
                    } else {
                        COREWEBVIEW2_PERMISSION_STATE_DENY
                    });
                }
                Native::Script(args) if action == "accept" => {
                    if matches!(
                        &self.request.content,
                        Content::Script {
                            dialog: "prompt",
                            ..
                        }
                    ) {
                        let _ = args.SetResultText(&HSTRING::from(text));
                    }
                    let _ = args.Accept();
                }
                Native::PageMenu(args, address) => {
                    if matches!(action, "link_foreground" | "link_background") {
                        link = address;
                    }
                    if let (Some(command), Content::PageMenu { items, .. }) =
                        (command, self.request.content)
                    {
                        if items.iter().any(|item| item.allows(command)) {
                            let _ = args.SetSelectedCommandId(command);
                        }
                    }
                }
                Native::External(address) if action == "accept" => {
                    external = url::Url::parse(&address).ok();
                }
                Native::Authentication(args) if action == "accept" => {
                    if let Some(credentials) = credentials {
                        if credentials.username.len() > 4096 || credentials.password.len() > 16384 {
                            let _ = self.deferral.Complete();
                            return Err("Слишком длинное имя пользователя или пароль".into());
                        }
                        result = (|| {
                            let response = args.Response()?;
                            response.SetUserName(&HSTRING::from(credentials.username.as_str()))?;
                            response.SetPassword(&HSTRING::from(credentials.password.as_str()))?;
                            args.SetCancel(false)
                        })()
                        .map_err(|error: windows::core::Error| error.to_string());
                    }
                }
                _ => {}
            }
            let _ = self.deferral.Complete();
        }
        if let Some(address) = link {
            return browser::open_page_link(
                app,
                self.request.tab,
                address,
                action == "link_background",
            );
        }
        external.as_ref().map_or(result, open_external)
    }
}

fn cancel_matching(app: &AppHandle, matches: impl Fn(&SiteRequest) -> bool) {
    let canceled = PENDING.with_borrow_mut(|pending| {
        let all = std::mem::take(pending);
        let (canceled, rest) = all
            .into_iter()
            .partition::<VecDeque<_>, _>(|item| matches(&item.request));
        *pending = rest;
        canceled
    });
    if !canceled.is_empty() {
        for item in canceled {
            let _ = item.complete(app, "cancel", "", None, None);
        }
        notify(app);
    }
}

pub fn cancel_tab(app: &AppHandle, tab: u32) {
    cancel_matching(app, |item| item.tab == tab);
}

pub fn cancel_page_menu(app: &AppHandle) {
    cancel_matching(app, |item| matches!(item.content, Content::PageMenu { .. }));
}

pub fn cancel_external(app: &AppHandle, tab: u32) {
    cancel_matching(app, |item| {
        item.tab == tab && matches!(item.content, Content::External { .. })
    });
}

pub fn cancel_all(app: &AppHandle) {
    cancel_matching(app, |_| true);
}

#[tauri::command]
pub async fn site_request(app: AppHandle) -> Result<Option<SiteRequest>, String> {
    browser::on_main(app, |app| {
        let tab = active_tab(app);
        Ok(PENDING.with_borrow(|pending| {
            pending
                .iter()
                .find(|item| item.request.tab == tab)
                .map(|item| item.request.clone())
        }))
    })
    .await
}

#[tauri::command]
pub async fn resolve_site_request(
    app: AppHandle,
    id: u64,
    action: String,
    text: Option<String>,
    command: Option<i32>,
    credentials: Option<Credentials>,
) -> Result<(), String> {
    browser::on_main(app, move |app| {
        let active = active_tab(app);
        let item = PENDING.with_borrow_mut(|pending| {
            let index = pending.iter().position(|item| {
                item.request.id == id && (action == "cancel" || item.request.tab == active)
            })?;
            pending.remove(index)
        });
        if let Some(item) = item {
            let text: String = text.unwrap_or_default().chars().take(16384).collect();
            let result = item.complete(app, &action, &text, command, credentials);
            notify(app);
            return result;
        }
        Ok(())
    })
    .await
}

#[derive(serde::Deserialize, zeroize::ZeroizeOnDrop)]
pub struct Credentials {
    username: String,
    password: String,
}

fn attach_authentication(
    view: &ICoreWebView2,
    app: &AppHandle,
    tab: u32,
) -> windows::core::Result<()> {
    let handle = app.clone();
    unsafe {
        view.cast::<ICoreWebView2_10>()?
            .add_BasicAuthenticationRequested(
                &BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    args.SetCancel(true)?;
                    let address = read_string(|out| args.Uri(out))?;
                    let Some(site) = web_origin(&address) else {
                        return Ok(());
                    };
                    let deferral = args.GetDeferral()?;
                    let encrypted = site.starts_with("https://");
                    enqueue(
                        &handle,
                        tab,
                        Content::Authentication { site, encrypted },
                        Native::Authentication(args),
                        deferral,
                    );
                    Ok(())
                })),
                &mut 0,
            )
    }
}

fn application_name(scheme: &str) -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut len = buffer.len() as u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_IS_PROTOCOL,
            ASSOCSTR_FRIENDLYAPPNAME,
            &HSTRING::from(scheme),
            PCWSTR::null(),
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut len,
        )
        .ok()
        .ok()?;
    }
    let name = String::from_utf16_lossy(buffer.get(..len.saturating_sub(1) as usize)?);
    (!name.is_empty()).then_some(name)
}

fn open_external(address: &url::Url) -> Result<(), String> {
    if !urls::external_protocol(address) {
        return Err("Эта ссылка не поддерживается".into());
    }
    let result = unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            &HSTRING::from(address.as_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err("Windows не смогла открыть приложение для этой ссылки".into())
    }
}

pub unsafe fn external_popup(
    app: &AppHandle,
    tab: u32,
    origin: &url::Url,
    url: &url::Url,
    args: &ICoreWebView2NewWindowRequestedEventArgs,
) -> windows::core::Result<()> {
    unsafe { args.SetHandled(true)? };
    if tab != active_tab(app) || !urls::is_web(origin) {
        return Ok(());
    }
    let Some(application) = application_name(url.scheme()) else {
        browser::emit(app, "au://notice", "Приложение для этой ссылки не найдено");
        return Ok(());
    };
    let site = origin.origin().ascii_serialization();
    let deferral = unsafe { args.GetDeferral()? };
    enqueue(
        app,
        tab,
        Content::External { site, application },
        Native::External(url.as_str().to_owned()),
        deferral,
    );
    Ok(())
}

pub unsafe fn attach_external(
    view: &ICoreWebView2,
    app: &AppHandle,
    tab: u32,
    handled: std::rc::Rc<Cell<bool>>,
) -> windows::core::Result<()> {
    let handle = app.clone();
    let view = view.cast::<ICoreWebView2_18>()?;
    unsafe {
        view.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                args.SetCancel(true)?;
                handled.set(true);
                let mut initiated = BOOL::default();
                args.IsUserInitiated(&mut initiated)?;
                if !initiated.as_bool() || active_tab(&handle) != tab {
                    return Ok(());
                }
                let Some(site) = web_origin(&read_string(|out| args.InitiatingOrigin(out))?) else {
                    return Ok(());
                };
                let address = read_string(|out| args.Uri(out))?;
                let Ok(url) = url::Url::parse(&address) else {
                    return Ok(());
                };
                if !urls::external_protocol(&url) {
                    return Ok(());
                }
                let application = application_name(url.scheme())
                    .unwrap_or_else(|| format!("Приложение Windows для {}", url.scheme()));
                let deferral = args.GetDeferral()?;
                enqueue(
                    &handle,
                    tab,
                    Content::External { site, application },
                    Native::External(address),
                    deferral,
                );
                Ok(())
            })),
            &mut 0,
        )
    }
}

unsafe fn menu_rows(
    items: &ICoreWebView2ContextMenuItemCollection,
    depth: u8,
    budget: &mut u32,
) -> windows::core::Result<Vec<MenuRow>> {
    let mut count = 0;
    unsafe { items.Count(&mut count)? };
    let mut rows = Vec::new();
    if depth > 12 || count > *budget {
        return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
            0x80004005_u32 as i32,
        )));
    }
    *budget -= count;
    for index in 0..count {
        unsafe {
            let item = items.GetValueAtIndex(index)?;
            let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND::default();
            item.Kind(&mut kind)?;
            let separator = kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR;
            let submenu = kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU;
            let mut enabled = BOOL::default();
            let mut checked = BOOL::default();
            let mut command = None;
            let mut children = Vec::new();
            let label = if separator {
                String::new()
            } else {
                read_string(|out| item.Label(out))?
            };
            if !separator {
                item.IsEnabled(&mut enabled)?;
                if submenu {
                    children = menu_rows(&item.Children()?, depth + 1, budget)?;
                } else {
                    let mut id = 0;
                    item.CommandId(&mut id)?;
                    command = Some(id);
                    if matches!(
                        kind,
                        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_CHECK_BOX
                            | COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_RADIO
                    ) {
                        item.IsChecked(&mut checked)?;
                    }
                }
            }
            rows.push(MenuRow {
                label,
                name: if separator {
                    String::new()
                } else {
                    read_string(|out| item.Name(out)).unwrap_or_default()
                },
                command,
                enabled: enabled.as_bool(),
                checked: checked.as_bool(),
                separator,
                children,
            });
        }
    }
    Ok(rows)
}

pub unsafe fn attach(view: &ICoreWebView2, app: &AppHandle, tab: u32) {
    let _ = attach_authentication(view, app, tab);
    unsafe {
        let handle = app.clone();
        let _ = view.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                args.PermissionKind(&mut kind)?;
                let Some((_, _, label)) = PERMISSIONS.iter().find(|(value, _, _)| *value == kind)
                else {
                    return Ok(());
                };
                let Ok(extended) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() else {
                    return Ok(());
                };
                let Some(site) = web_origin(&read_string(|out| args.Uri(out))?) else {
                    return Ok(());
                };
                extended.SetSavesInProfile(false)?;
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                let deferral = args.GetDeferral()?;
                let persistent = !browser::is_private(&handle, tab);
                enqueue(
                    &handle,
                    tab,
                    Content::Permission {
                        site,
                        label,
                        persistent,
                    },
                    Native::Permission(args, extended),
                    deferral,
                );
                Ok(())
            })),
            &mut 0,
        );

        let handle = app.clone();
        if view
            .add_ScriptDialogOpening(
                &ScriptDialogOpeningEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = COREWEBVIEW2_SCRIPT_DIALOG_KIND::default();
                    args.Kind(&mut kind)?;
                    let dialog = match kind {
                        COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT => "alert",
                        COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM => "confirm",
                        COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT => "prompt",
                        COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD => "beforeunload",
                        _ => return Ok(()),
                    };
                    let uri = read_string(|out| args.Uri(out))?;
                    let site = web_origin(&uri).unwrap_or_else(|| "Открытая страница".into());
                    let message = read_string(|out| args.Message(out))?
                        .chars()
                        .take(4000)
                        .collect();
                    let initial = read_string(|out| args.DefaultText(out))?
                        .chars()
                        .take(4096)
                        .collect();
                    let closing =
                        dialog == "beforeunload" && crate::windows::tab_close_pending(tab);
                    let deferral = args.GetDeferral()?;
                    enqueue(
                        &handle,
                        tab,
                        Content::Script {
                            site,
                            dialog,
                            message,
                            initial,
                            closing,
                        },
                        Native::Script(args),
                        deferral,
                    );
                    if closing && active_tab(&handle) != tab {
                        browser::defer(&handle, move |app| {
                            if crate::windows::tab_close_pending(tab) {
                                if let Err(error) = browser::activate(&app, tab, false) {
                                    browser::emit(&app, "au://notice", error);
                                    cancel_tab(&app, tab);
                                }
                            }
                        });
                    }
                    Ok(())
                })),
                &mut 0,
            )
            .is_ok()
        {
            if let Ok(settings) = view.Settings() {
                let _ = settings.SetAreDefaultScriptDialogsEnabled(false);
            }
        }

        let handle = app.clone();
        let context_installed = view.cast::<ICoreWebView2_11>().is_ok_and(|context| {
            context
                .add_ContextMenuRequested(
                    &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else { return Ok(()) };
                        // Claim the event before reading its target or menu entries.
                        args.SetHandled(true)?;
                        if active_tab(&handle) != tab {
                            return Ok(());
                        }
                        let Ok(mut items) = menu_rows(&args.MenuItems()?, 0, &mut 1024) else {
                            return Ok(());
                        };
                        if items.is_empty() {
                            return Ok(());
                        }
                        let target = args.ContextMenuTarget()?;
                        let mut kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND::default();
                        target.Kind(&mut kind)?;
                        let mut has_link = BOOL::default();
                        target.HasLinkUri(&mut has_link)?;
                        let link = has_link
                            .as_bool()
                            .then(|| read_string(|out| target.LinkUri(out)).ok())
                            .flatten()
                            .filter(|value| {
                                url::Url::parse(value).is_ok_and(|url| urls::is_web(&url))
                            });
                        if link.is_some() {
                            items.retain(|item| item.name != "openLinkInNewWindow");
                        }
                        let mut point = POINT::default();
                        args.Location(&mut point)?;
                        let strip = layout::metrics(&handle).map_or(0.0, |(_, _, strip, _)| strip);
                        let ratio = handle
                            .get_window("main")
                            .and_then(|window| window.scale_factor().ok())
                            .unwrap_or(1.0);
                        let deferral = args.GetDeferral()?;
                        cancel_page_menu(&handle);
                        let content = Content::PageMenu {
                            x: f64::from(point.x) / ratio,
                            y: f64::from(point.y) / ratio + strip,
                            items,
                            link: link.is_some(),
                            page_background: kind == COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_PAGE,
                        };
                        enqueue(
                            &handle,
                            tab,
                            content,
                            Native::PageMenu(args, link),
                            deferral,
                        );
                        Ok(())
                    })),
                    &mut 0,
                )
                .is_ok()
        });
        if !context_installed {
            if let Ok(settings) = view.Settings() {
                let _ = settings.SetAreDefaultContextMenusEnabled(false);
            }
        }
    }
}

#[derive(Serialize)]
pub struct PermissionList {
    site: String,
    private: bool,
    values: Vec<(&'static str, &'static str, &'static str)>,
}

fn current_site(app: &AppHandle) -> Result<(Webview, String, bool), String> {
    let state = app.state::<AppState>();
    let store = state.store_guard();
    let tab = store.active().ok_or("Нет активной вкладки")?;
    let origin = web_origin(&tab.url).ok_or("Разрешения доступны на сайтах")?;
    let view = app.get_webview(&tab.label).ok_or("Вкладка закрыта")?;
    Ok((view, origin, tab.private))
}

unsafe fn permission_profile(
    view: &ICoreWebView2,
    origin: &str,
) -> windows::core::Result<ICoreWebView2Profile4> {
    unsafe {
        let actual = read_string(|out| view.Source(out))?;
        if web_origin(&actual).as_deref() != Some(origin) {
            return Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                0x80004005_u32 as i32,
            )));
        }
        view.cast::<ICoreWebView2_13>()?.Profile()?.cast()
    }
}

#[tauri::command]
pub async fn site_permissions(app: AppHandle) -> Result<PermissionList, String> {
    let (view, site, private) = current_site(&app)?;
    let list_site = site.clone();
    let (send, mut receive) = tauri::async_runtime::channel(1);
    view.with_webview(move |platform| unsafe {
        let callback = GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(
            move |result, entries| {
                let mut values = BTreeMap::new();
                if let (Ok(()), Some(entries)) = (result, entries) {
                    let mut count = 0;
                    let _ = entries.Count(&mut count);
                    for index in 0..count {
                        let Ok(entry) = entries.GetValueAtIndex(index) else {
                            continue;
                        };
                        let origin = read_string(|out| entry.PermissionOrigin(out)).ok();
                        if origin.as_deref().and_then(web_origin).as_deref()
                            != Some(list_site.as_str())
                        {
                            continue;
                        }
                        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                        let mut state = COREWEBVIEW2_PERMISSION_STATE::default();
                        if entry.PermissionKind(&mut kind).is_ok()
                            && entry.PermissionState(&mut state).is_ok()
                        {
                            values.insert(
                                kind.0,
                                if state == COREWEBVIEW2_PERMISSION_STATE_ALLOW {
                                    "allow"
                                } else {
                                    "block"
                                },
                            );
                        }
                    }
                } else {
                    let _ = send.try_send(Err("Не удалось прочитать разрешения сайта"));
                    return Ok(());
                }
                let list = PERMISSIONS
                    .iter()
                    .map(|(kind, id, label)| (*id, *label, *values.get(&kind.0).unwrap_or(&"ask")))
                    .collect();
                let _ = send.try_send(Ok(PermissionList {
                    site: list_site,
                    private,
                    values: list,
                }));
                Ok(())
            },
        ));
        let _ = platform.controller().CoreWebView2().and_then(|view| {
            permission_profile(&view, &site)?.GetNonDefaultPermissionSettings(&callback)
        });
    })
    .map_err(|error| error.to_string())?;
    receive
        .recv()
        .await
        .unwrap_or(Err("Разрешения сайта недоступны"))
        .map_err(str::to_owned)
}

#[tauri::command]
pub async fn set_site_permission(
    app: AppHandle,
    site: String,
    kind: String,
    choice: String,
) -> Result<(), String> {
    let (view, origin, private) = current_site(&app)?;
    if private || site != origin {
        return Err("Сайт изменился или открыт в приватной вкладке".into());
    }
    let permission = PERMISSIONS
        .iter()
        .find(|(_, id, _)| *id == kind)
        .map(|(kind, _, _)| *kind)
        .ok_or("Неизвестный тип разрешения")?;
    let state = match choice.as_str() {
        "ask" => COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
        "allow" => COREWEBVIEW2_PERMISSION_STATE_ALLOW,
        "block" => COREWEBVIEW2_PERMISSION_STATE_DENY,
        _ => return Err("Неизвестное состояние разрешения".into()),
    };
    let (send, mut receive) = tauri::async_runtime::channel(1);
    view.with_webview(move |platform| unsafe {
        let callback = SetPermissionStateCompletedHandler::create(Box::new(move |result| {
            let _ = send.try_send(result.map_err(|error| error.to_string()));
            Ok(())
        }));
        let _ = platform.controller().CoreWebView2().and_then(|view| {
            permission_profile(&view, &origin)?.SetPermissionState(
                permission,
                &HSTRING::from(origin.as_str()),
                state,
                &callback,
            )
        });
    })
    .map_err(|error| error.to_string())?;
    receive
        .recv()
        .await
        .unwrap_or_else(|| Err("Не удалось изменить разрешение сайта".into()))
}

#[tauri::command]
pub async fn clear_current_site_data(app: AppHandle, site: String) -> Result<(), String> {
    let (view, origin, _) = current_site(&app)?;
    if site != origin {
        return Err("Сайт изменился. Откройте настройки сайта ещё раз.".into());
    }
    let params = serde_json::json!({
        "origin": origin,
        "storageTypes": "cookies,local_storage,indexeddb,cache_storage,service_workers,storage_buckets,file_systems,websql"
    }).to_string();
    let (send, mut receive) = tauri::async_runtime::channel(1);
    let label = view.label().to_owned();
    view.with_webview(move |platform| unsafe {
        let current = browser::active_webview(&app);
        if current.as_ref().map(Webview::label) != Some(label.as_str()) {
            let _ = send.try_send(Err("Вкладка изменилась".into()));
            return;
        }
        let done = send.clone();
        let result = (|| {
            let native = platform
                .controller()
                .CoreWebView2()
                .map_err(|error| error.to_string())?;
            let actual =
                read_string(|out| native.Source(out)).map_err(|error| error.to_string())?;
            if web_origin(&actual).as_deref() != Some(site.as_str()) {
                return Err("Сайт изменился".into());
            }
            let callback =
                CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, _| {
                    let _ = done.try_send(result.map_err(|error| error.to_string()));
                    Ok(())
                }));
            native
                .CallDevToolsProtocolMethod(
                    windows::core::w!("Storage.clearDataForOrigin"),
                    &HSTRING::from(params),
                    &callback,
                )
                .map_err(|error| error.to_string())
        })();
        if result.is_err() {
            let _ = send.try_send(result);
        }
    })
    .map_err(|error| error.to_string())?;
    tokio::time::timeout(std::time::Duration::from_secs(8), receive.recv())
        .await
        .map_err(|_| "Очистка данных сайта не завершилась вовремя")?
        .unwrap_or_else(|| Err("Вкладка закрыта".into()))
}

#[tauri::command]
pub async fn clear_profile_site_data(
    app: AppHandle,
    cookies: bool,
    storage: bool,
    cache: bool,
) -> Result<(), String> {
    let mut kinds = COREWEBVIEW2_BROWSING_DATA_KINDS::default();
    if cookies {
        kinds |= COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES;
    }
    if storage {
        kinds |= COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_DOM_STORAGE;
    }
    if cache {
        kinds |= COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE;
    }
    if kinds == COREWEBVIEW2_BROWSING_DATA_KINDS::default() {
        return Err("Выберите данные для очистки".into());
    }
    let view = {
        let state = app.state::<AppState>();
        let label = state
            .store_guard()
            .active()
            .filter(|tab| !tab.private)
            .map(|tab| tab.label.clone());
        label
            .and_then(|label| app.get_webview(&label))
            .ok_or("Откройте обычную вкладку для очистки данных профиля")?
    };
    let (send, mut receive) = tauri::async_runtime::channel(1);
    view.with_webview(move |platform| unsafe {
        let completion = send.clone();
        let result = (|| {
            let profile = platform
                .controller()
                .CoreWebView2()?
                .cast::<ICoreWebView2_13>()?
                .Profile()?;
            let mut private = BOOL::default();
            profile.IsInPrivateModeEnabled(&mut private)?;
            if private.as_bool() {
                return Err(windows::core::Error::new(
                    windows::Win32::Foundation::E_ACCESSDENIED,
                    "Откройте обычную вкладку для очистки данных профиля",
                ));
            }
            let callback = ClearBrowsingDataCompletedHandler::create(Box::new(move |result| {
                let _ = completion.try_send(result.map_err(|error| error.to_string()));
                Ok(())
            }));
            profile
                .cast::<ICoreWebView2Profile2>()?
                .ClearBrowsingData(kinds, &callback)?;
            Ok::<_, windows::core::Error>(())
        })();
        if let Err(error) = result {
            let _ = send.try_send(Err(error.to_string()));
        }
    })
    .map_err(|error| error.to_string())?;
    tokio::time::timeout(Duration::from_secs(30), receive.recv())
        .await
        .map_err(|_| "WebView2 ещё не подтвердил очистку данных")?
        .unwrap_or_else(|| Err("WebView2 не подтвердил очистку данных".into()))
}

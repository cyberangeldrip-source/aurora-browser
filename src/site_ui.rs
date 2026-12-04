use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;
use tauri::{AppHandle, Manager, Webview};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, ContextMenuRequestedEventHandler, GetNonDefaultPermissionSettingsCompletedHandler,
    PermissionRequestedEventHandler, ScriptDialogOpeningEventHandler,
    SetPermissionStateCompletedHandler,
};
use windows::core::{Interface, BOOL, HSTRING, PWSTR};
use windows::Win32::Foundation::POINT;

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
    },
    PageMenu {
        x: f64,
        y: f64,
        items: Vec<MenuRow>,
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
    PageMenu(ICoreWebView2ContextMenuRequestedEventArgs),
}

struct Pending {
    request: SiteRequest,
    native: Native,
    deferral: ICoreWebView2Deferral,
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
    match rejected {
        None if tab == active_tab(app) => {
            let handle = app.clone();
            browser::defer(&handle, move |app| {
                if active_tab(&app) == tab {
                    browser::media_fullscreen(&app, tab, false);
                    notify(&app);
                }
            });
        }
        Some(item) => item.complete("cancel", "", None),
        _ => {}
    }
}

impl Pending {
    fn complete(self, action: &str, text: &str, command: Option<i32>) {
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
                Native::PageMenu(args) => {
                    if let (Some(command), Content::PageMenu { items, .. }) =
                        (command, self.request.content)
                    {
                        if items.iter().any(|item| item.allows(command)) {
                            let _ = args.SetSelectedCommandId(command);
                        }
                    }
                }
                _ => {}
            }
            let _ = self.deferral.Complete();
        }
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
            item.complete("cancel", "", None);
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
            item.complete(&action, &text, command);
            notify(app);
        }
        Ok(())
    })
    .await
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
                    let deferral = args.GetDeferral()?;
                    enqueue(
                        &handle,
                        tab,
                        Content::Script {
                            site,
                            dialog,
                            message,
                            initial,
                        },
                        Native::Script(args),
                        deferral,
                    );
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
        if let Ok(context) = view.cast::<ICoreWebView2_11>() {
            let _ = context.add_ContextMenuRequested(
                &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    if active_tab(&handle) != tab
                        || handle
                            .state::<AppState>()
                            .media_fullscreen
                            .load(std::sync::atomic::Ordering::Relaxed)
                            != 0
                    {
                        return Ok(());
                    }
                    let Ok(items) = menu_rows(&args.MenuItems()?, 0, &mut 1024) else {
                        return Ok(());
                    };
                    if items.is_empty() {
                        return Ok(());
                    }
                    let mut point = POINT::default();
                    args.Location(&mut point)?;
                    let strip = layout::metrics(&handle).map_or(0.0, |(_, _, strip, _)| strip);
                    let ratio = handle
                        .get_window("main")
                        .and_then(|window| window.scale_factor().ok())
                        .unwrap_or(1.0);
                    let deferral = args.GetDeferral()?;
                    let _ = args.SetHandled(true);
                    cancel_page_menu(&handle);
                    let content = Content::PageMenu {
                        x: f64::from(point.x) / ratio,
                        y: f64::from(point.y) / ratio + strip,
                        items,
                    };
                    enqueue(&handle, tab, content, Native::PageMenu(args), deferral);
                    Ok(())
                })),
                &mut 0,
            );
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

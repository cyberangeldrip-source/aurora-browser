use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    FindActiveMatchIndexChangedEventHandler, FindMatchCountChangedEventHandler,
    FindStartCompletedHandler,
};
use windows::core::{Interface, HSTRING};

use crate::{browser, core::store::AppState};

#[derive(Clone, Copy, PartialEq)]
struct Search {
    revision: u32,
    ready: bool,
}

#[derive(Clone)]
struct NativeFind {
    session: ICoreWebView2Find,
    environment: ICoreWebView2Environment15,
    search: Rc<Cell<Option<Search>>>,
}

thread_local! {
    static FINDERS: RefCell<HashMap<u32, NativeFind>> = RefCell::new(HashMap::new());
}

#[derive(Serialize, Clone)]
struct MatchStatus {
    tab: u32,
    revision: u32,
    index: i32,
    count: i32,
    failed: bool,
}

fn emit_status(
    app: &AppHandle,
    tab: u32,
    revision: u32,
    session: &ICoreWebView2Find,
    failed: bool,
) -> windows::core::Result<()> {
    let (mut index, mut count) = (0, 0);
    if !failed {
        unsafe {
            session.ActiveMatchIndex(&mut index)?;
            session.MatchCount(&mut count)?;
        }
    }
    browser::emit(
        app,
        "au://find",
        MatchStatus {
            tab,
            revision,
            index,
            count,
            failed,
        },
    );
    Ok(())
}

pub fn attach(view: &ICoreWebView2, app: &AppHandle, tab: u32) -> windows::core::Result<()> {
    let (session, environment) = unsafe {
        (
            view.cast::<ICoreWebView2_28>()?.Find()?,
            view.cast::<ICoreWebView2_2>()?
                .Environment()?
                .cast::<ICoreWebView2Environment15>()?,
        )
    };
    let search = Rc::new(Cell::new(None::<Search>));
    let create_handler = || {
        let state = search.clone();
        let app = app.clone();
        move |sender: Option<ICoreWebView2Find>, _| {
            if let (Some(sender), Some(search)) =
                (sender, state.get().filter(|search| search.ready))
            {
                emit_status(&app, tab, search.revision, &sender, false)?;
            }
            Ok(())
        }
    };
    unsafe {
        session.add_ActiveMatchIndexChanged(
            &FindActiveMatchIndexChangedEventHandler::create(Box::new(create_handler())),
            &mut 0,
        )?;
        session.add_MatchCountChanged(
            &FindMatchCountChangedEventHandler::create(Box::new(create_handler())),
            &mut 0,
        )?;
    }
    FINDERS.with_borrow_mut(|views| {
        views.insert(
            tab,
            NativeFind {
                session,
                environment,
                search,
            },
        );
    });
    Ok(())
}

fn native(tab: u32) -> Option<NativeFind> {
    FINDERS.with_borrow(|views| views.get(&tab).cloned())
}

pub fn stop(tab: u32) {
    if let Some(finder) = native(tab) {
        if finder.search.take().is_some() {
            let _ = unsafe { finder.session.Stop() };
        }
    }
}

pub fn detach(tab: u32) {
    stop(tab);
    FINDERS.with_borrow_mut(|views| views.remove(&tab));
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FindAction {
    Check,
    Start { query: String, revision: u32 },
    Next,
    Previous,
    Stop,
}

#[tauri::command]
pub async fn find_page(app: AppHandle, tab: u32, action: FindAction) -> Result<bool, String> {
    browser::on_main(app, move |app| {
        if matches!(action, FindAction::Stop) {
            stop(tab);
            return Ok(true);
        }
        if app.state::<AppState>().store_guard().tabs.active_id != tab {
            return Ok(false);
        }
        let Some(finder) = native(tab) else {
            return Ok(false);
        };
        unsafe {
            match action {
                FindAction::Check => Ok(()),
                FindAction::Start { query, revision } => start(app, tab, finder, query, revision),
                FindAction::Next => finder.session.FindNext(),
                FindAction::Previous => finder.session.FindPrevious(),
                FindAction::Stop => unreachable!(),
            }
        }
        .map(|_| true)
        .map_err(|error| error.to_string())
    })
    .await
}

fn start(
    app: &AppHandle,
    tab: u32,
    finder: NativeFind,
    query: String,
    revision: u32,
) -> windows::core::Result<()> {
    if query.is_empty() || query.len() > 4096 {
        stop(tab);
        return Ok(());
    }
    unsafe {
        let options = finder.environment.CreateFindOptions()?;
        options.SetFindTerm(&HSTRING::from(query))?;
        options.SetSuppressDefaultFindDialog(true)?;
        options.SetShouldHighlightAllMatches(true)?;
        let search = Search {
            revision,
            ready: false,
        };
        finder.search.set(Some(search));
        let state = finder.search.clone();
        let native_session = finder.session.clone();
        let app = app.clone();
        let result = finder.session.Start(
            &options,
            &FindStartCompletedHandler::create(Box::new(move |result| {
                if state.get() == Some(search) {
                    state.set(Some(Search {
                        ready: result.is_ok(),
                        ..search
                    }));
                    emit_status(&app, tab, revision, &native_session, result.is_err())?;
                }
                Ok(())
            })),
        );
        if result.is_err() {
            finder.search.set(None);
        }
        result
    }
}

//! Deny replacement documents and browser permission grants. Same-origin
//! application scripts remain trusted IPC callers; remote values must stay data.

use crate::webview_policy::{AppDocument, NavigationPolicy};
use dioxus::desktop::{Config, wry};

pub(super) fn configure(config: Config) -> Config {
    let navigation = NavigationPolicy::new(AppDocument::current());
    config
        .with_webview_builder(move |builder| {
            // Keep the application document unloaded while native profile
            // permission overrides are revoked. The blank navigation is denied.
            #[cfg(windows)]
            let builder = builder.with_url("about:blank");
            builder
                .with_navigation_handler(move |url| navigation.allows(&url))
                .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
                .with_clipboard(false)
        })
        .with_on_webview_created(deny_browser_permissions)
}

#[cfg(windows)]
fn deny_browser_permissions(webview: &wry::WebView) -> wry::Result<()> {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL, ICoreWebView2_13, ICoreWebView2_22,
            ICoreWebView2PermissionRequestedEventArgs3, ICoreWebView2Profile4,
        },
        NavigationStartingEventHandler, PermissionRequestedEventHandler,
        WebResourceRequestedEventHandler,
    };
    use windows_core::{HSTRING, Interface, PWSTR};
    use wry::WebViewExtWindows;

    let controller = webview.controller();
    // Wry creates this controller on the UI thread; callbacks remain owned by
    // the COM WebView until its destruction. Registration failure aborts launch.
    let core = unsafe { controller.CoreWebView2() }
        .map_err(|error| wry::Error::WebView2Error(error.into()))?;
    let mut token = 0;
    let environment = webview.environment();
    let denied = unsafe {
        environment.CreateWebResourceResponse(
            None,
            403,
            &HSTRING::from("Blocked"),
            &HSTRING::from("Content-Type: text/plain\r\nX-Content-Type-Options: nosniff"),
        )
    }
    .map_err(|error| wry::Error::WebView2Error(error.into()))?;
    // Register before the first application navigation. The source-kinds API
    // also covers cross-origin frames; older runtimes fail initialization.
    unsafe {
        core.cast::<ICoreWebView2_22>().and_then(|core| {
            core.AddWebResourceRequestedFilterWithRequestSourceKinds(
                &HSTRING::from("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )
        })
    }
    .map_err(|error| wry::Error::WebView2Error(error.into()))?;
    unsafe {
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    // Wry has additional filters on this same event for assets.
                    let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                    args.ResourceContext(&mut context)?;
                    if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                        let mut uri = PWSTR::null();
                        let allowed = args.Request().and_then(|request| {
                            request.Uri(&mut uri)?;
                            Ok(webview2_com::take_pwstr(uri) == AppDocument::current().url())
                        });
                        if !matches!(allowed, Ok(true)) {
                            args.SetResponse(&denied)?;
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )
    }
    .map_err(|error| wry::Error::WebView2Error(error.into()))?;
    unsafe {
        core.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    args.cast::<ICoreWebView2PermissionRequestedEventArgs3>()?
                        .SetSavesInProfile(false)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }
    .map_err(|error| wry::Error::WebView2Error(error.into()))?;
    unsafe {
        core.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }
    .map_err(|error| wry::Error::WebView2Error(error.into()))?;
    let profile = unsafe {
        core.cast::<ICoreWebView2_13>()
            .and_then(|core| core.Profile())
            .and_then(|profile| profile.cast::<ICoreWebView2Profile4>())
    }
    .map_err(|error| wry::Error::WebView2Error(error.into()))?;
    revoke_saved_permissions(&profile).map_err(wry::Error::WebView2Error)?;
    webview.load_url(AppDocument::current().url())
}

#[cfg(windows)]
fn revoke_saved_permissions(
    profile: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Profile4,
) -> webview2_com::Result<()> {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_STATE_DENY,
        SetPermissionStateCompletedHandler,
    };
    use windows_core::HSTRING;

    for (kind, origin) in saved_allows(profile)? {
        let profile = profile.clone();
        SetPermissionStateCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                unsafe {
                    profile.SetPermissionState(
                        kind,
                        &HSTRING::from(origin),
                        COREWEBVIEW2_PERMISSION_STATE_DENY,
                        &handler,
                    )
                }
                .map_err(Into::into)
            }),
            Box::new(|status| status),
        )?;
    }
    if !saved_allows(profile)?.is_empty() {
        return Err(webview2_com::Error::CallbackError(
            "WebView2 retained an ALLOW permission after revocation".into(),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn saved_allows(
    profile: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Profile4,
) -> webview2_com::Result<
    Vec<(
        webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_KIND,
        String,
    )>,
> {
    use std::{cell::RefCell, rc::Rc};
    use webview2_com::{
        GetNonDefaultPermissionSettingsCompletedHandler,
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION, COREWEBVIEW2_PERMISSION_STATE_ALLOW,
            COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
        },
    };
    use windows_core::PWSTR;

    let result = Rc::new(RefCell::new(None));
    let completed = result.clone();
    let profile = profile.clone();
    GetNonDefaultPermissionSettingsCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            profile
                .GetNonDefaultPermissionSettings(&handler)
                .map_err(Into::into)
        }),
        Box::new(move |status, settings| {
            status?;
            if let Some(settings) = settings {
                let mut entries = Vec::new();
                let mut count = 0;
                unsafe { settings.Count(&mut count)? };
                for index in 0..count {
                    let mut kind = COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION;
                    let mut state = COREWEBVIEW2_PERMISSION_STATE_DEFAULT;
                    unsafe {
                        let setting = settings.GetValueAtIndex(index)?;
                        setting.PermissionKind(&mut kind)?;
                        setting.PermissionState(&mut state)?;
                        if state == COREWEBVIEW2_PERMISSION_STATE_ALLOW {
                            let mut origin = PWSTR::null();
                            setting.PermissionOrigin(&mut origin)?;
                            entries.push((kind, webview2_com::take_pwstr(origin)));
                        }
                    }
                }
                *completed.borrow_mut() = Some(entries);
            }
            Ok(())
        }),
    )?;
    result.borrow_mut().take().ok_or_else(|| {
        webview2_com::Error::CallbackError("WebView2 omitted permission settings".into())
    })
}

#[cfg(not(windows))]
fn deny_browser_permissions(_webview: &wry::WebView) -> wry::Result<()> {
    Ok(())
}

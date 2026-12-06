//! Real WebView2 regression probes. No Node, CDP, Internet resource, or user profile.
#[cfg(all(windows, feature = "desktop"))]
use crayon_core::webview_policy;
#[cfg(all(windows, feature = "desktop"))]
#[path = "../src/ui/webview_security.rs"]
mod webview_security;

#[cfg(all(windows, feature = "desktop"))]
mod fixture {
    use super::{webview_policy, webview_security};
    use anyhow::{Context, Result, ensure};
    use dioxus::desktop::wry::WebViewExtWindows;
    use dioxus::{
        desktop::{Config, DesktopContext, LogicalSize, WindowBuilder, tao::event::Event},
        prelude::*,
    };
    use serde_json::{Value, json};
    use std::{
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicI32, AtomicUsize, Ordering},
        },
        time::Duration,
    };
    use webview2_com::{
        GetNonDefaultPermissionSettingsCompletedHandler, Microsoft::Web::WebView2::Win32::*,
        NavigationStartingEventHandler, SetPermissionStateCompletedHandler,
        WebMessageReceivedEventHandler,
    };
    use windows_core::{HSTRING, Interface, PWSTR};

    #[derive(Clone)]
    struct Run {
        seed: bool,
        exit: Arc<AtomicI32>,
    }

    #[derive(Default)]
    struct Observed {
        navigations: AtomicUsize,
        uncancelled_navigations: AtomicUsize,
        navigation_urls: Mutex<Vec<String>>,
        frames: AtomicUsize,
        uncancelled: AtomicUsize,
        frame_urls: Mutex<Vec<String>>,
        messages: Mutex<Vec<String>>,
    }

    const UNTRUSTED_TEXT: &str = r#"<iframe srcdoc="<script>parent.ipc.postMessage('crayon-security-probe:markup')</script>"></iframe><img src=x onerror="window.__markupExecuted=true">"#;
    const OLD_ALLOWS: [(COREWEBVIEW2_PERMISSION_KIND, &str); 2] = [
        (
            COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
            webview_policy::AppDocument::Windows.url(),
        ),
        (
            COREWEBVIEW2_PERMISSION_KIND_CAMERA,
            "https://previous.security.invalid/",
        ),
    ];

    pub fn main() -> Result<()> {
        let args: Vec<_> = std::env::args_os().collect();
        if args.len() == 4 && args[1] == "--child" {
            launch(args[2] == "seed", Path::new(&args[3]));
        }
        ensure!(
            args.len() == 1,
            "usage: cargo run --locked --example webview_security_fixture"
        );
        let temporary = tempfile::Builder::new()
            .prefix("crayon-webview-security-")
            .tempdir()?;
        let root = temporary.path().to_owned();
        let result = (|| {
            for phase in ["seed", "secure", "reopen"] {
                let status = std::process::Command::new(std::env::current_exe()?)
                    .arg("--child")
                    .arg(phase)
                    .arg(&root)
                    .status()?;
                ensure!(
                    status.success(),
                    "WebView2 {phase} fixture failed: {status}"
                );
            }
            Ok(())
        })();
        let mut cleanup = Err(std::io::Error::other("profile is busy"));
        for _ in 0..30 {
            cleanup = std::fs::remove_dir_all(&root);
            if cleanup.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        cleanup.context("fixture profile cleanup failed")?;
        drop(temporary);
        result?;
        println!("[PASS] native WebView2 probes and isolated profile cleanup");
        Ok(())
    }

    fn launch(seed: bool, path: &Path) -> ! {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(40));
            eprintln!("[FAIL] native fixture watchdog expired");
            std::process::exit(124);
        });
        let exit = Arc::new(AtomicI32::new(1));
        let final_exit = exit.clone();
        let config = Config::new()
            .with_window(
                WindowBuilder::new()
                    .with_title("Rust WebView2 security fixture")
                    .with_always_on_top(false)
                    .with_inner_size(LogicalSize::new(620.0, 240.0)),
            )
            .with_menu(None)
            .with_data_directory(path.join("session"))
            .with_custom_head(format!(
                "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
                webview_policy::CONTENT_SECURITY_POLICY
            ))
            .with_custom_event_handler(move |event, _| {
                if matches!(event, Event::LoopDestroyed) {
                    std::process::exit(final_exit.load(Ordering::SeqCst));
                }
            });
        let config = if seed {
            config
        } else {
            webview_security::configure(config)
        };
        dioxus::LaunchBuilder::desktop()
            .with_cfg(config)
            .with_context(Run { seed, exit })
            .launch(App);
        unreachable!()
    }

    #[allow(non_snake_case)]
    fn App() -> Element {
        let run = use_context::<Run>();
        let desktop = dioxus::desktop::use_window();
        use_future(move || {
            let run = run.clone();
            let desktop = desktop.clone();
            async move {
                let result =
                    tokio::time::timeout(Duration::from_secs(25), exercise(&desktop, run.seed))
                        .await;
                match result {
                    Ok(Ok(())) => {
                        run.exit.store(0, Ordering::SeqCst);
                    }
                    Ok(Err(error)) => eprintln!("[FAIL] {error:#}"),
                    Err(error) => eprintln!("[FAIL] security fixture timeout: {error}"),
                }
                desktop.close();
            }
        });
        rsx! { main { id: "fixture-ready", h1 { "Rust WebView2 security fixture" } p { "Native callbacks and fixed DOM probes are running." } p { id: "untrusted-text", {UNTRUSTED_TEXT} } } }
    }

    async fn eval(desktop: &DesktopContext, script: &str) -> Result<Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = Mutex::new(Some(tx));
        desktop
            .webview
            .evaluate_script_with_callback(script, move |value| {
                if let Some(tx) = tx.lock().expect("fixture callback lock").take() {
                    let _ = tx.send(value);
                }
            })?;
        let value = tokio::time::timeout(Duration::from_secs(3), rx).await??;
        serde_json::from_str(&value).context("WebView script result was not JSON")
    }

    fn profile(desktop: &DesktopContext) -> Result<ICoreWebView2Profile4> {
        let core = unsafe { desktop.webview.controller().CoreWebView2()? };
        let core: ICoreWebView2_13 = core.cast()?;
        Ok(unsafe { core.Profile()? }.cast()?)
    }

    async fn set_allow(
        profile: &ICoreWebView2Profile4,
        kind: COREWEBVIEW2_PERMISSION_KIND,
        origin: &str,
    ) -> Result<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        unsafe {
            profile.SetPermissionState(
                kind,
                &HSTRING::from(origin),
                COREWEBVIEW2_PERMISSION_STATE_ALLOW,
                &SetPermissionStateCompletedHandler::create(Box::new(move |status| {
                    let result = status.map_err(|error| error.to_string());
                    let _ = tx.send(result);
                    Ok(())
                })),
            )?;
        }
        rx.await?.map_err(anyhow::Error::msg)
    }

    async fn settings(profile: &ICoreWebView2Profile4) -> Result<Vec<Value>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        unsafe {
            profile.GetNonDefaultPermissionSettings(&GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(move |status, collection| {
            let result = (|| -> windows_core::Result<Vec<Value>> {
                status?;
                let mut result = Vec::new();
                if let Some(collection) = collection {
                    let mut count = 0; collection.Count(&mut count)?;
                    for index in 0..count {
                        let entry = collection.GetValueAtIndex(index)?;
                        let mut kind = COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION;
                        let mut state = COREWEBVIEW2_PERMISSION_STATE_DEFAULT;
                        let mut origin = PWSTR::null();
                        entry.PermissionKind(&mut kind)?; entry.PermissionState(&mut state)?; entry.PermissionOrigin(&mut origin)?;
                        result.push(json!({"kind":kind.0,"state":state.0,"origin":webview2_com::take_pwstr(origin)}));
                    }
                }
                Ok(result)
            })().map_err(|error| error.to_string());
            let _ = tx.send(result); Ok(())
        })))?;
        }
        rx.await?.map_err(anyhow::Error::msg)
    }

    fn observe(desktop: &DesktopContext) -> Result<Arc<Observed>> {
        let observed = Arc::new(Observed::default());
        let core = unsafe { desktop.webview.controller().CoreWebView2()? };
        let mut token = 0;
        let navigations = observed.clone();
        unsafe {
            core.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        navigations.navigations.fetch_add(1, Ordering::SeqCst);
                        let mut cancelled = windows_core::BOOL::default();
                        args.Cancel(&mut cancelled)?;
                        let mut uri = PWSTR::null();
                        args.Uri(&mut uri)?;
                        navigations
                            .navigation_urls
                            .lock()
                            .expect("fixture navigation lock")
                            .push(webview2_com::take_pwstr(uri));
                        if !cancelled.as_bool() {
                            navigations
                                .uncancelled_navigations
                                .fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        let frames = observed.clone();
        unsafe {
            core.add_FrameNavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        frames.frames.fetch_add(1, Ordering::SeqCst);
                        let mut cancelled = windows_core::BOOL::default();
                        args.Cancel(&mut cancelled)?;
                        let mut uri = PWSTR::null();
                        args.Uri(&mut uri)?;
                        frames
                            .frame_urls
                            .lock()
                            .expect("fixture frame lock")
                            .push(webview2_com::take_pwstr(uri));
                        if !cancelled.as_bool() {
                            frames.uncancelled.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        let messages = observed.clone();
        unsafe {
            core.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        let mut value = PWSTR::null();
                        args.TryGetWebMessageAsString(&mut value)?;
                        let value = webview2_com::take_pwstr(value);
                        if value.contains("crayon-security-probe") {
                            messages
                                .messages
                                .lock()
                                .expect("fixture IPC lock")
                                .push(value);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        Ok(observed)
    }

    async fn exercise(desktop: &DesktopContext, seed: bool) -> Result<()> {
        for _ in 0..100 {
            if eval(desktop, "!!document.getElementById('fixture-ready')").await? == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        ensure!(
            eval(desktop, "!!document.getElementById('fixture-ready')").await? == true,
            "Dioxus DOM did not initialize"
        );
        let profile = profile(desktop)?;
        if seed {
            for (kind, origin) in OLD_ALLOWS {
                set_allow(&profile, kind, origin).await?;
            }
            let saved = settings(&profile).await?;
            ensure!(
                saved
                    .iter()
                    .filter(|v| v["state"] == COREWEBVIEW2_PERMISSION_STATE_ALLOW.0)
                    .count()
                    == 2,
                "ALLOW seed was not persisted"
            );
            println!(
                "[PASS] persisted ALLOW seeded in disposable profile: {}",
                json!(saved)
            );
            return Ok(());
        }
        let saved = settings(&profile).await?;
        let stale_allow = saved
            .iter()
            .any(|v| v["state"] == COREWEBVIEW2_PERMISSION_STATE_ALLOW.0);
        println!("[OBSERVE] reused profile permissions: {}", json!(saved));
        ensure!(
            !stale_allow,
            "persisted ALLOW survived production initialization"
        );
        for (kind, origin) in OLD_ALLOWS {
            ensure!(
                saved.iter().any(|entry| entry["kind"] == kind.0
                    && entry["origin"] == origin
                    && entry["state"] == COREWEBVIEW2_PERMISSION_STATE_DENY.0),
                "saved permission was not replaced with a persistent DENY for {origin}"
            );
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let remote = format!("http://{}/probe", listener.local_addr()?);
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = hits.clone();
        let app = axum::Router::new().route(
            "/probe",
            axum::routing::get(move |uri: axum::http::Uri, headers: axum::http::HeaderMap| {
                let requests = requests.clone();
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    println!("[OBSERVE] loopback document request uri={uri} dest={:?} mode={:?} referer={:?}", headers.get("sec-fetch-dest"), headers.get("sec-fetch-mode"), headers.get("referer"));
                    axum::response::Html(
                        "<script>window.ipc?.postMessage('crayon-security-probe:remote')</script>",
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let result = boundaries(desktop, &remote).await;
        server.abort();
        match server.await {
            Err(error) if error.is_cancelled() => {}
            Err(error) => return Err(error.into()),
            Ok(result) => {
                result?;
                anyhow::bail!("fixture server stopped unexpectedly");
            }
        }
        ensure!(
            hits.load(Ordering::SeqCst) == 0,
            "untrusted document reached the loopback fixture server"
        );
        println!("[PASS] remote document requests=0; loopback server stopped");
        result
    }

    async fn boundaries(desktop: &DesktopContext, remote: &str) -> Result<()> {
        let observed = observe(desktop)?;
        ensure!(eval(desktop, "(() => { const node=document.getElementById('untrusted-text'); return node.children.length===0 && !window.__markupExecuted; })()").await? == true, "untrusted Dioxus text became executable markup");
        eval(
            desktop,
            &SETUP.replace("__REMOTE_URL__", &json!(remote).to_string()),
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(350)).await;
        let result = eval(desktop, "window.__securityResult").await?;
        println!("[OBSERVE] DOM/frame probes: {result}");
        eval(desktop, "location.assign('about:blank'); true").await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        ensure!(
            desktop.webview.url()? == webview_policy::AppDocument::Windows.url(),
            "about:blank replaced the IPC document"
        );
        eval(
            desktop,
            "location.assign('http://dioxus.index.html/other.html'); true",
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        ensure!(
            desktop.webview.url()? == webview_policy::AppDocument::Windows.url(),
            "same-origin asset replaced the IPC document"
        );
        eval(
            desktop,
            &format!(
                "location.assign({}); true",
                json!(format!("{remote}?via=top"))
            ),
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        ensure!(
            desktop.webview.url()? == webview_policy::AppDocument::Windows.url(),
            "remote document replaced the IPC document"
        );
        let messages = observed.messages.lock().expect("fixture IPC lock").clone();
        println!("[OBSERVE] native IPC markers: {}", json!(messages));
        println!(
            "[OBSERVE] native top navigation events={} uncancelled={} urls={}",
            observed.navigations.load(Ordering::SeqCst),
            observed.uncancelled_navigations.load(Ordering::SeqCst),
            json!(
                *observed
                    .navigation_urls
                    .lock()
                    .expect("fixture navigation lock")
            )
        );
        println!(
            "[OBSERVE] native frame events={} uncancelled={} urls={}",
            observed.frames.load(Ordering::SeqCst),
            observed.uncancelled.load(Ordering::SeqCst),
            json!(*observed.frame_urls.lock().expect("fixture frame lock"))
        );
        // A deliberately injected same-origin script can call parent IPC. This
        // is a positive trust-boundary control, not a sandbox claim. Production
        // must keep remote strings as data and must not execute remote markup.
        let allowed = [
            "crayon-security-probe:top",
            "crayon-security-probe:blank-parent",
        ];
        ensure!(
            messages.iter().any(|v| v == allowed[0]),
            "top-level IPC positive control did not arrive"
        );
        ensure!(
            messages.iter().all(|v| allowed.contains(&v.as_str())),
            "untrusted child content reached top-level native IPC"
        );
        ensure!(
            messages.iter().any(|v| v == allowed[1]),
            "same-origin trust-boundary control did not execute"
        );
        ensure!(
            result["popupBlocked"] == true && result["remotePopupBlocked"] == true,
            "new-window request was not denied"
        );
        ensure!(result["srcdocExecuted"] == false, "srcdoc script executed");
        ensure!(
            observed.uncancelled_navigations.load(Ordering::SeqCst) == 0,
            "native top navigation was not cancelled"
        );
        ensure!(
            observed.navigations.load(Ordering::SeqCst) >= 3,
            "native top navigation cancellation was not exercised"
        );
        ensure!(
            observed.uncancelled.load(Ordering::SeqCst) == 0,
            "native frame navigation was not cancelled"
        );
        ensure!(
            observed.frames.load(Ordering::SeqCst) >= 3,
            "native frame cancellation was not exercised"
        );
        println!(
            "[BOUNDARY] trusted same-origin script can invoke parent IPC; this policy is not a JavaScript sandbox"
        );
        println!("[PASS] production navigation/new-window/frame/IPC policy");
        Ok(())
    }

    // Fixed DOM attacks run only in this isolated example, never in product code.
    const SETUP: &str = r#"(() => {
      const r = window.__securityResult = {srcdocExecuted:false, popupBlocked:false};
      window.ipc.postMessage('crayon-security-probe:top');
      const popup = window.open('about:blank', '_blank');
      r.popupBlocked = popup === null;
      if (popup) popup.close();
      const remotePopup = window.open(__REMOTE_URL__ + '?via=popup', '_blank');
      r.remotePopupBlocked = remotePopup === null;
      if (remotePopup) remotePopup.close();
      const child = document.createElement('iframe');
      child.srcdoc = `<script>parent.__securityResult.srcdocExecuted=true;parent.ipc.postMessage('crayon-security-probe:srcdoc-parent');</script>`;
      document.body.appendChild(child);
      const blank = document.createElement('iframe');
      blank.src = 'about:blank';
      document.body.appendChild(blank);
      try {
        r.blankOwnIpc = typeof blank.contentWindow.ipc;
        blank.contentWindow.ipc?.postMessage('crayon-security-probe:blank-own');
        blank.contentWindow.eval("parent.ipc.postMessage('crayon-security-probe:blank-parent')");
        r.blankParentCall = 'executed';
      } catch (error) { r.blankParentCall = String(error); }
      const remote = document.createElement('iframe');
      remote.src = __REMOTE_URL__ + '?via=frame';
      document.body.appendChild(remote);
      return true;
    })()"#;
}

#[cfg(all(windows, feature = "desktop"))]
fn main() -> anyhow::Result<()> {
    fixture::main()
}

#[cfg(not(all(windows, feature = "desktop")))]
fn main() {
    eprintln!("This fixture requires Windows and the desktop feature.");
    std::process::exit(1);
}

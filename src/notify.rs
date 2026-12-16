//! Desktop notifications for new messages, through the system's own service
//! (the freedesktop notification daemon on Linux, toasts on Windows) so they
//! follow the user's do-not-disturb and look native, at no memory cost here.

/// Shows one notification. Failures are ignored: a missing notification
/// daemon shouldn't get in the way of chatting.
pub async fn show(title: String, body: String) {
    imp::show(title, body).await;
}

#[cfg(target_os = "linux")]
mod imp {
    use ashpd::zbus;
    use std::collections::HashMap;
    use tokio::sync::OnceCell;

    /// One session bus connection for the whole run, made on the first message.
    static BUS: OnceCell<Option<zbus::Connection>> = OnceCell::const_new();

    pub async fn show(title: String, body: String) {
        let Some(bus) = BUS.get_or_init(|| async { zbus::Connection::session().await.ok() }).await else {
            return;
        };
        let hints: HashMap<&str, zbus::Variant<'_>> =
            HashMap::from([("desktop-entry", "rusdcord".into()), ("category", "im.received".into())]);
        let _ = bus
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &("rusdcord", 0u32, "", title.as_str(), body.as_str(), Vec::<&str>::new(), hints, -1i32),
            )
            .await;
    }
}

#[cfg(windows)]
mod imp {
    use tauri_winrt_notification::Toast;

    pub async fn show(title: String, body: String) {
        // Toasts talk to COM synchronously, so keep them off the UI's threads.
        // The PowerShell id is the one that works for a program that wasn't installed.
        let _ = tokio::task::spawn_blocking(move || Toast::new(Toast::POWERSHELL_APP_ID).title(&title).text1(&body).show()).await;
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    pub async fn show(_: String, _: String) {}
}

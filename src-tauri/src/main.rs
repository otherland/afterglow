#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod credits;
mod github;
mod history;

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{
    tray::{MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, PhysicalPosition, Rect, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};

const PANEL: &str = "panel";
const PANEL_SIZE: (f64, f64) = (420.0, 600.0);
static CLOSED_AT_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[derive(Default)]
struct Status {
    headline: String,
    lines: Vec<(&'static str, String)>,
    error: Option<String>,
    resets: String,
}

struct Meter {
    tray: TrayIcon,
    status: Mutex<Status>,
    config_path: PathBuf,
    history_path: PathBuf,
    busy: AtomicBool,
}

fn open_config(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open")
        .arg("-t")
        .arg(path)
        .spawn();
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("notepad.exe").arg(path).spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let result = std::process::Command::new("xdg-open").arg(path).spawn();
    result
        .map(|_| ())
        .map_err(|e| format!("Cannot open settings: {e}"))
}

impl Meter {
    fn page(&self) -> String {
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let samples = history::load(&self.history_path);
        let resets = if status.resets.is_empty() {
            samples.last().map(|s| s.resets.clone()).unwrap_or_default()
        } else {
            status.resets.clone()
        };
        let entitlement = samples.last().map_or(0.0, |s| s.entitlement);
        let days = history::month(&samples, &resets);
        let mut panel = format!("<h2>{}</h2><div class=\"kv\">", escape(&status.headline));
        for (label, value) in &status.lines {
            panel.push_str(&format!(
                "<div><span>{label}</span><b>{}</b></div>",
                escape(value)
            ));
        }
        panel.push_str("</div>");
        if let Some(error) = &status.error {
            panel.push_str(&format!("<p class=\"err\">{}</p>", escape(error)));
        }
        panel.push_str(
            r#"<div class="btns"><button id="refresh">Refresh now</button><button id="config">Open settings</button><button id="quit">Quit</button></div>
<p class="foot">Afterglow 0.1.0 · Unofficial · 10-minute refresh</p>
<script>
const act=n=>fetch('/action/'+n);
document.getElementById('refresh').onclick=e=>{e.target.textContent='Refreshing…';act('refresh').then(()=>setTimeout(()=>location.reload(),3500))};
document.getElementById('config').onclick=()=>act('config').then(()=>location.reload());
document.getElementById('quit').onclick=()=>act('quit');
</script>"#,
        );
        history::html(
            &days,
            entitlement,
            &history::date_of(now_ms() / 1000),
            &panel,
        )
    }

    fn update(&self, result: Result<credits::Credits, String>) -> tauri::Result<()> {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        match result {
            Ok(data) => {
                let quota = data.credits;
                let summary = format!(
                    "{}: {:.1}%",
                    credits::level(quota.percent_remaining),
                    quota.percent_remaining
                );
                self.tray
                    .set_tooltip(Some(format!("Afterglow — {summary}")))?;
                #[cfg(target_os = "macos")]
                self.tray
                    .set_title(Some(format!("{:.1}%", quota.percent_remaining)))?;
                let now = now_ms() / 1000;
                if let Err(e) = history::record(
                    &self.history_path,
                    history::Sample {
                        t: now,
                        used: quota.credits_used,
                        entitlement: quota.entitlement,
                        resets: data.resets.clone(),
                    },
                ) {
                    eprintln!("Afterglow: {e}");
                }
                let utc_seconds = now % 86400;
                status.headline = summary;
                status.error = None;
                status.resets = data.resets.clone();
                status.lines = vec![
                    ("Credits remaining", quota.quota_remaining.to_string()),
                    ("Monthly allowance", quota.entitlement.to_string()),
                    ("Credits used", quota.credits_used.to_string()),
                    ("Percent remaining", format!("{}%", quota.percent_remaining)),
                    ("Resets", data.resets),
                    ("Plan", data.plan),
                    (
                        "API reported",
                        quota
                            .timestamp_utc
                            .unwrap_or_else(|| "timestamp unavailable".into()),
                    ),
                    (
                        "Last checked",
                        format!(
                            "{:02}:{:02} UTC",
                            utc_seconds / 3600,
                            utc_seconds % 3600 / 60
                        ),
                    ),
                ];
                eprintln!("Afterglow: tray refreshed successfully");
            }
            Err(error) => {
                eprintln!("Afterglow: {error}");
                self.tray
                    .set_tooltip(Some("Afterglow — balance unavailable"))?;
                #[cfg(target_os = "macos")]
                self.tray.set_title(Some("?"))?;
                status.headline = "Balance unavailable".into();
                status.lines.clear();
                status.error = Some(error);
            }
        }
        Ok(())
    }

    fn request(self: &Arc<Self>) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let meter = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let result = match std::fs::read(&meter.config_path)
                .map_err(|e| format!("Cannot read {}: {e}", meter.config_path.display()))
                .and_then(|bytes| {
                    serde_json::from_slice::<github::Config>(&bytes)
                        .map_err(|e| format!("Invalid config.json: {e}"))
                }) {
                Ok(config) => github::fetch(&config).await,
                Err(error) => Err(error),
            };
            if let Err(e) = meter.update(result) {
                eprintln!("Afterglow: cannot update tray: {e}");
            }
            meter.busy.store(false, Ordering::SeqCst);
        });
    }
}

fn toggle_panel(app: &AppHandle, rect: Rect) {
    if let Some(window) = app.get_webview_window(PANEL) {
        let _ = window.destroy();
        return;
    }
    // Clicking the icon blurs the open panel first; don't reopen it immediately.
    if now_ms().saturating_sub(CLOSED_AT_MS.load(Ordering::SeqCst)) < 300 {
        return;
    }
    #[cfg(windows)]
    let address = "http://graph.localhost/";
    #[cfg(not(windows))]
    let address = "graph://localhost/";
    let url = match address.parse() {
        Ok(url) => url,
        Err(e) => return eprintln!("Afterglow: bad panel URL: {e}"),
    };
    let window = match WebviewWindowBuilder::new(app, PANEL, WebviewUrl::External(url))
        .inner_size(PANEL_SIZE.0, PANEL_SIZE.1)
        .decorations(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .build()
    {
        Ok(window) => window,
        Err(e) => return eprintln!("Afterglow: cannot open panel: {e}"),
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    let icon_pos = rect.position.to_physical::<f64>(scale);
    let icon_size = rect.size.to_physical::<f64>(scale);
    let x = (icon_pos.x + icon_size.width / 2.0 - PANEL_SIZE.0 * scale / 2.0).max(0.0);
    let _ = window.set_position(PhysicalPosition::new(
        x,
        icon_pos.y + icon_size.height + 4.0,
    ));
    let handle = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::Focused(false) = event {
            CLOSED_AT_MS.store(now_ms(), Ordering::SeqCst);
            let _ = handle.destroy();
        }
    });
    let _ = window.show();
    let _ = window.set_focus();
}

fn main() {
    tauri::Builder::default()
        .register_uri_scheme_protocol("graph", |ctx, request| {
            let app = ctx.app_handle();
            let respond = |status: u16, body: Vec<u8>| {
                tauri::http::Response::builder()
                    .status(status)
                    .header("Content-Type", "text/html; charset=utf-8")
                    .body(body)
                    .unwrap_or_default()
            };
            let Some(meter) = app.try_state::<Arc<Meter>>() else {
                return respond(503, Vec::new());
            };
            match request.uri().path() {
                "/action/refresh" => {
                    Arc::clone(&meter).request();
                    respond(204, Vec::new())
                }
                "/action/config" => {
                    if let Err(error) = open_config(&meter.config_path) {
                        meter
                            .status
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .error = Some(error);
                    }
                    respond(204, Vec::new())
                }
                "/action/quit" => {
                    app.exit(0);
                    respond(204, Vec::new())
                }
                _ => respond(200, meter.page().into_bytes()),
            }
        })
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let config_dir = app.path().app_config_dir()?;
            std::fs::create_dir_all(&config_dir)?;
            let config_path = config_dir.join("config.json");
            if !config_path.exists() {
                std::fs::write(
                    &config_path,
                    serde_json::to_vec_pretty(&github::Config::default())?,
                )?;
            }
            let history_path = config_dir.join("history.json");
            // A monochrome ring is legible as a template icon in both macOS appearances.
            let mut rgba = vec![0u8; 22 * 22 * 4];
            for y in 0..22 {
                for x in 0..22 {
                    let distance = ((x as f64 - 10.5).powi(2) + (y as f64 - 10.5).powi(2)).sqrt();
                    if (6.0..9.0).contains(&distance) {
                        let i = (y * 22 + x) * 4;
                        rgba[i..i + 4].copy_from_slice(&[110, 110, 110, 255]);
                    }
                }
            }
            let tray = TrayIconBuilder::with_id("afterglow")
                .icon(tauri::image::Image::new_owned(rgba, 22, 22))
                .icon_as_template(true)
                .tooltip("Afterglow — checking credits")
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        rect,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_panel(tray.app_handle(), rect);
                    }
                })
                .build(app)?;
            let meter = Arc::new(Meter {
                tray,
                status: Mutex::new(Status {
                    headline: "Checking Copilot credits…".into(),
                    ..Status::default()
                }),
                config_path,
                history_path,
                busy: AtomicBool::new(false),
            });
            app.manage(Arc::clone(&meter));
            meter.request();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(600)).await;
                    meter.request();
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Afterglow could not start")
        .run(|_app, event| {
            // Closing the panel destroys the last window; keep the tray app alive.
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                if code.is_none() {
                    api.prevent_exit();
                }
            }
        });
}

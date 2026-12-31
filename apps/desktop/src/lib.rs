use gateway_core::proxy::{build_router, spawn_log_cleanup, GatewayOptions, GatewayState};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WindowEvent};

struct AdminToken(String);
struct GatewayAddr(String);

#[tauri::command]
fn admin_token(state: tauri::State<'_, AdminToken>) -> String {
    state.0.clone()
}

#[tauri::command]
fn gateway_addr(state: tauri::State<'_, GatewayAddr>) -> String {
    state.0.clone()
}

#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            admin_token,
            gateway_addr,
            app_version
        ])
        .setup(|app| {
            let data_dir = dirs::data_local_dir()
                .unwrap_or_else(|| std::env::temp_dir())
                .join("model-hub");
            std::fs::create_dir_all(&data_dir)?;
            let bind = "127.0.0.1:13456".to_string();
            let opts = GatewayOptions {
                bind: bind.clone(),
                data_dir,
                admin_token: None,
            };
            let gw = GatewayState::new(&opts)?;
            app.manage(AdminToken(gw.admin_token.clone()));
            app.manage(GatewayAddr(format!("http://{}", bind)));

            tauri::async_runtime::spawn(async move {
                spawn_log_cleanup(&gw);
                match tokio::net::TcpListener::bind(&opts.bind).await {
                    Ok(listener) => {
                        if let Err(e) = axum::serve(listener, build_router(gw)).await {
                            eprintln!("gateway server error: {}", e);
                        }
                    }
                    Err(e) => eprintln!("failed to bind {}: {}", opts.bind, e),
                }
            });

            // 系统托盘：关闭窗口后隐藏到托盘，网关继续在后台运行
            let show_item = MenuItem::with_id(app, "show", "显示主界面", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "退出 Model Hub", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &quit_item])?;
            let mut tray = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip("Model Hub · 网关运行中 http://127.0.0.1:13456")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main_window(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

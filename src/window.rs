//! Ventana nativa (GTK4 + WebKitGTK 6.0) para la interfaz local.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::{gio, Application, ApplicationWindow, InterfaceColorScheme};
use gtk4 as gtk;
use serde::{Deserialize, Serialize};
use webkit6::glib;
use webkit6::prelude::*;
use webkit6::WebView;

const APP_ID: &str = "org.galeria.VisorFotos";

/// Dentro de Flatpak el id de la aplicación GTK debe coincidir con el del
/// sandbox; si no, fallan portales como el de accesibilidad de WebKit.
fn app_id() -> String {
    std::env::var("FLATPAK_ID")
        .ok()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| APP_ID.to_string())
}

/// Tamaño y estado de la ventana nativa entre ejecuciones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub width: i32,
    pub height: i32,
    #[serde(default)]
    pub maximized: bool,
}

/// Indica si hay una sesión gráfica disponible para abrir la ventana nativa.
pub fn has_display() -> bool {
    let has_env = |name: &str| {
        std::env::var_os(name)
            .map(|value| !value.is_empty())
            .unwrap_or(false)
    };
    has_env("WAYLAND_DISPLAY") || has_env("DISPLAY")
}

/// Abre la interfaz en una ventana propia y bloquea hasta que se cierra.
/// Devuelve el tamaño final para recordarlo en la próxima ejecución.
pub fn run(url: &str, geometry: Option<WindowGeometry>) -> Result<Option<WindowGeometry>, String> {
    let app = Application::builder()
        .application_id(&app_id())
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let url = url.to_string();
    let saved = Rc::new(RefCell::new(None));
    let saved_for_window = Rc::clone(&saved);
    app.connect_activate(move |app| {
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_interface_color_scheme(InterfaceColorScheme::Dark);
        }

        let (default_width, default_height) = geometry
            .map(|geometry| (geometry.width, geometry.height))
            .unwrap_or((1440, 920));
        let window = ApplicationWindow::builder()
            .application(app)
            .title("Visor de Fotos")
            .default_width(default_width)
            .default_height(default_height)
            .width_request(720)
            .height_request(520)
            .build();
        if geometry.map(|geometry| geometry.maximized).unwrap_or(false) {
            window.maximize();
        }
        {
            let saved = Rc::clone(&saved_for_window);
            window.connect_close_request(move |window| {
                // La superficie refleja el tamaño actual aunque la ventana se
                // haya redimensionado desde el gestor de ventanas.
                let (width, height) = window
                    .surface()
                    .map(|surface| (surface.width(), surface.height()))
                    .unwrap_or((window.width(), window.height()));
                *saved.borrow_mut() = Some(WindowGeometry {
                    width: width.max(720),
                    height: height.max(520),
                    maximized: window.is_maximized(),
                });
                glib::Propagation::Proceed
            });
        }

        let webview = WebView::new();
        webview.set_background_color(&gtk::gdk::RGBA::new(0.035, 0.039, 0.05, 1.0));
        if let Some(settings) = webkit6::prelude::WebViewExt::settings(&webview) {
            settings.set_enable_developer_extras(false);
        }
        if let Some(session) = webkit6::prelude::WebViewExt::network_session(&webview) {
            session.connect_download_started(|_session, download| {
                let suggested = download
                    .response()
                    .and_then(|response| response.suggested_filename())
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| "visor_fotos_respaldo.json".to_string());
                if let Some(destination) = unique_download_path(&suggested) {
                    download.set_destination(&destination.to_string_lossy());
                }
            });
        }
        webview.load_uri(&url);

        window.set_child(Some(&webview));
        window.present();
    });

    // No pasar los argumentos propios del servidor (--port, --no-open…)
    // a GTK, que los interpretaría como opciones desconocidas.
    let program = std::env::args()
        .next()
        .unwrap_or_else(|| "visor_fotos".to_string());
    app.run_with_args(&[program]);
    let geometry = *saved.borrow();
    Ok(geometry)
}

fn downloads_dir() -> PathBuf {
    glib::user_special_dir(glib::UserDirectory::Downloads)
        .unwrap_or_else(|| glib::home_dir().join("Downloads"))
}

/// Calcula una ruta de descarga sin sobrescribir archivos existentes.
fn unique_download_path(suggested: &str) -> Option<PathBuf> {
    let clean_name = Path::new(suggested)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("visor_fotos_respaldo.json");
    let dir = downloads_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let candidate = dir.join(clean_name);
    if !candidate.exists() {
        return Some(candidate);
    }
    let path = Path::new(clean_name);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("visor_fotos_respaldo");
    let extension = path.extension().and_then(|value| value.to_str());
    for index in 1..1000 {
        let name = match extension {
            Some(ext) => format!("{stem}-{index}.{ext}"),
            None => format!("{stem}-{index}"),
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

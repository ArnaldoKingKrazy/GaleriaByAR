//! Visor de Fotos: servidor local Axum + frontend estático.

mod albums;
mod api;
mod backup;
mod config;
mod face_detect;
mod faces;
mod marks;
mod locks;
mod media;
mod orientation;
mod paths;
mod photo_edit;
mod scanner;
mod storage;
mod thumbs;
mod video_edit;
mod watcher;
mod window;

use std::env;
use std::ffi::OsString;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use axum::Router;
use tokio::net::TcpListener;
use tower_http::services::{ServeDir, ServeFile};

use crate::api::AppState;
use crate::paths::AppPaths;

const APP_NAME: &str = "Visor de Fotos";
const STATIC_ENV: &str = "VISOR_FOTOS_STATIC_DIR";
const GST_PLUGIN_DIR: &str = "gstreamer-1.0";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Options {
    port: u16,
    no_open: bool,
    browser: bool,
    static_dir: Option<PathBuf>,
    show_help: bool,
    show_version: bool,
}

fn parse_args<I>(args: I) -> Result<Options, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut options = Options::default();
    let mut args = args.into_iter();

    while let Some(arg) = args.next() {
        let Some(text) = arg.to_str() else {
            return Err("argumento no válido (no es UTF-8)".to_string());
        };
        match text {
            "-h" | "--help" => options.show_help = true,
            "-V" | "--version" => options.show_version = true,
            "--no-open" => options.no_open = true,
            "--browser" => options.browser = true,
            "--port" => {
                let value = args
                    .next()
                    .ok_or_else(|| "falta el valor de --port".to_string())?;
                options.port = parse_port(&value)?;
            }
            "--static-dir" => {
                let value = args
                    .next()
                    .ok_or_else(|| "falta el valor de --static-dir".to_string())?;
                options.static_dir = Some(PathBuf::from(value));
            }
            _ if text.starts_with("--port=") => {
                let value = &text["--port=".len()..];
                options.port = value
                    .parse::<u16>()
                    .map_err(|_| format!("puerto no válido: {value}"))?;
            }
            _ if text.starts_with("--static-dir=") => {
                let value = &text["--static-dir=".len()..];
                if value.is_empty() {
                    return Err("--static-dir no puede estar vacío".to_string());
                }
                options.static_dir = Some(PathBuf::from(value));
            }
            other => return Err(format!("opción desconocida: {other}")),
        }
    }
    Ok(options)
}

fn parse_port(value: &OsString) -> Result<u16, String> {
    let text = value
        .to_str()
        .ok_or_else(|| "el puerto no es UTF-8".to_string())?;
    text.parse::<u16>()
        .map_err(|_| format!("puerto no válido: {text}"))
}

fn help_text() -> String {
    format!(
        "{APP_NAME} {version}\n\
         Visor de fotos local con álbumes virtuales y respaldo.\n\n\
         USO:\n\
         \x20 visor_fotos [OPCIONES]\n\n\
         OPCIONES:\n\
         \x20 --port <PUERTO>        Puerto local (por defecto uno libre; escucha solo en 127.0.0.1)\n\
         \x20 --browser             Abre la interfaz en el navegador en lugar de la ventana nativa\n\
         \x20 --no-open             No abre ventana ni navegador (solo servidor local)\n\
         \x20 --static-dir <RUTA>   Directorio que contiene index.html, styles.css y app.js\n\
         \x20 -h, --help            Muestra esta ayuda\n\
         \x20 -V, --version         Muestra la versión\n\n\
         Variables: XDG_CONFIG_HOME, XDG_CACHE_HOME y {STATIC_ENV}.\n",
        version = env!("CARGO_PKG_VERSION")
    )
}

fn index_exists(dir: &Path) -> bool {
    dir.join("index.html").is_file()
}

fn push_static_candidate(found: &mut Vec<PathBuf>, base: &Path, relative: &[&str]) {
    let mut candidate = base.to_path_buf();
    for part in relative {
        candidate.push(part);
    }
    if index_exists(&candidate) {
        found.push(candidate);
    }
}

/// Busca `static/` de forma compatible con la ejecución desde `target/release`,
/// desde un AppDir/AppImage y desde el directorio del proyecto.
fn static_dir_candidates(
    appdir: Option<&Path>,
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
    manifest_dir: &Path,
) -> Vec<PathBuf> {
    let mut found = Vec::new();

    // 1. AppImage / AppDir (APPDIR apunta a la raíz del AppDir montado).
    if let Some(appdir) = appdir {
        push_static_candidate(
            &mut found,
            appdir,
            &["usr", "share", "visor_fotos", "static"],
        );
        push_static_candidate(&mut found, appdir, &["static"]);
    }

    // 2. Relativo al ejecutable: instalación, AppDir/usr/bin o target/release.
    if let Some(exe_dir) = exe_dir {
        push_static_candidate(&mut found, exe_dir, &["static"]);
        push_static_candidate(
            &mut found,
            exe_dir,
            &["..", "share", "visor_fotos", "static"],
        );
        push_static_candidate(&mut found, exe_dir, &["..", "..", "static"]);
    }

    // 3. Directorio de trabajo actual.
    if let Some(cwd) = cwd {
        push_static_candidate(&mut found, cwd, &["static"]);
    }

    // 4. Directorio del proyecto en tiempo de compilación (desarrollo).
    push_static_candidate(&mut found, manifest_dir, &["static"]);

    found
}

fn resolve_static_dir(explicit: Option<PathBuf>) -> io::Result<PathBuf> {
    if let Some(dir) = explicit {
        if index_exists(&dir) {
            return fs_canonicalize(&dir);
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "el directorio de estáticos indicado no contiene index.html: {}",
                dir.display()
            ),
        ));
    }

    let appdir = env::var_os("APPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let cwd = env::current_dir().ok();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let candidates = static_dir_candidates(
        appdir.as_deref(),
        exe_dir.as_deref(),
        cwd.as_deref(),
        &manifest_dir,
    );
    for candidate in candidates {
        if let Ok(canonical) = fs_canonicalize(&candidate) {
            return Ok(canonical);
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no se encontró el directorio static/ con index.html (usa --static-dir o VISOR_FOTOS_STATIC_DIR)",
    ))
}

fn fs_canonicalize(path: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(path)
}

fn models_exist(dir: &Path) -> bool {
    dir.join("yunet.onnx").is_file() && dir.join("sface.onnx").is_file()
}

fn push_models_candidate(found: &mut Vec<PathBuf>, base: &Path, relative: &[&str]) {
    let mut candidate = base.to_path_buf();
    for part in relative {
        candidate.push(part);
    }
    if models_exist(&candidate) {
        found.push(candidate);
    }
}

/// Busca los modelos ONNX de rostros igual que `static/`: AppDir, junto al
/// ejecutable, directorio de trabajo y directorio del proyecto.
fn models_dir_candidates(
    appdir: Option<&Path>,
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
    manifest_dir: &Path,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if let Some(appdir) = appdir {
        push_models_candidate(&mut found, appdir, &["usr", "share", "visor_fotos", "models"]);
        push_models_candidate(&mut found, appdir, &["models"]);
    }
    if let Some(exe_dir) = exe_dir {
        push_models_candidate(&mut found, exe_dir, &["models"]);
        push_models_candidate(&mut found, exe_dir, &["..", "share", "visor_fotos", "models"]);
        push_models_candidate(&mut found, exe_dir, &["..", "..", "vendor", "models"]);
    }
    if let Some(cwd) = cwd {
        push_models_candidate(&mut found, cwd, &["vendor", "models"]);
    }
    push_models_candidate(&mut found, manifest_dir, &["vendor", "models"]);
    found
}

fn resolve_models_dir() -> Option<PathBuf> {
    let appdir = env::var_os("APPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let cwd = env::current_dir().ok();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    models_dir_candidates(
        appdir.as_deref(),
        exe_dir.as_deref(),
        cwd.as_deref(),
        &manifest_dir,
    )
    .into_iter()
    .find(|candidate| models_exist(candidate))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// Añade los plugins de GStreamer incluidos con el proyecto a la ruta de
/// búsqueda de GStreamer.
///
/// WebKitGTK reproduce vídeo con GStreamer, pero los demultiplexores de
/// MP4/WebM/MKV/Ogg/AVI viven en `gst-plugins-good` y `gst-plugins-base`, que no
/// siempre están instalados. Los plugins incluidos permiten reproducir los
/// formatos soportados sin depender de esos paquetes del sistema.
fn setup_gstreamer_plugins() {
    let Some(dir) = resolve_gstreamer_plugin_dir() else {
        return;
    };
    let mut paths = vec![dir];
    if let Some(existing) = env::var_os("GST_PLUGIN_PATH") {
        paths.extend(env::split_paths(&existing));
    }
    if let Ok(joined) = env::join_paths(paths) {
        env::set_var("GST_PLUGIN_PATH", joined);
    }
}

/// Busca el directorio de plugins incluidos en el AppImage, junto al
/// ejecutable o en el árbol de desarrollo.
fn resolve_gstreamer_plugin_dir() -> Option<PathBuf> {
    let appdir = env::var_os("APPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let cwd = env::current_dir().ok();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let mut candidates = Vec::new();
    if let Some(appdir) = appdir.as_deref() {
        candidates.push(appdir.join("usr/share/visor_fotos").join(GST_PLUGIN_DIR));
    }
    if let Some(exe_dir) = exe_dir.as_deref() {
        candidates.push(exe_dir.join("../share/visor_fotos").join(GST_PLUGIN_DIR));
        candidates.push(exe_dir.join(GST_PLUGIN_DIR));
    }
    if let Some(cwd) = cwd.as_deref() {
        candidates.push(cwd.join("vendor").join(GST_PLUGIN_DIR));
    }
    candidates.push(manifest_dir.join("vendor").join(GST_PLUGIN_DIR));

    candidates.into_iter().find(|dir| dir.is_dir())
}

fn gst_element_available(name: &str) -> bool {
    Command::new("gst-inspect-1.0")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Comprueba que las herramientas de vídeo estén disponibles.
///
/// Sin `ffprobe` los vídeos no exponen duración ni dimensiones; sin
/// `ffmpeg` no se puede extraer el póster de portada. Sin los demultiplexores
/// de GStreamer el vídeo no se puede reproducir en el Lightbox.
fn check_media_tools() -> Vec<String> {
    let mut missing = Vec::new();
    for tool in ["ffprobe", "ffmpeg"] {
        if !media::tool_available(tool) {
            missing.push(format!(
                "`{tool}` no está disponible: los vídeos no tendrán duración ni póster."
            ));
        }
    }
    let gst_missing: Vec<&str> = ["qtdemux", "matroskademux", "oggdemux"]
        .into_iter()
        .filter(|element| !gst_element_available(element))
        .collect();
    if !gst_missing.is_empty() {
        missing.push(format!(
            "faltan los demultiplexores de GStreamer ({}): los vídeos no se podrán reproducir. \
             Instala `gst-plugins-good` y `gst-plugins-base`, o conserva vendor/gstreamer-1.0.",
            gst_missing.join(", ")
        ));
    }
    missing
}

async fn run() -> Result<(), String> {
    setup_gstreamer_plugins();
    let options = parse_args(env::args_os().skip(1))
        .map_err(|error| format!("{error}\nUsa --help para ver las opciones."))?;
    if options.show_help {
        print!("{}", help_text());
        return Ok(());
    }
    if options.show_version {
        println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let paths = AppPaths::resolve().map_err(|error| error.to_string())?;
    paths.ensure().map_err(|error| {
        format!(
            "no se pudieron crear los directorios de estado {} y caché {}: {error}",
            paths.config_dir().display(),
            paths.cache_dir().display()
        )
    })?;

    let mut startup_warnings = Vec::new();

    let loaded_config = config::load_or_init(&paths).map_err(|error| {
        format!(
            "no se pudo cargar {}: {error}",
            paths.config_file().display()
        )
    })?;
    if let Some(warning) = loaded_config.warning {
        startup_warnings.push(warning);
    }

    // Limpieza de la caché de miniaturas en segundo plano con los límites
    // configurados: no retrasa el arranque y solo borra lo caducado o lo que
    // exceda el tamaño máximo.
    {
        let service = thumbs::ThumbService::new(paths.thumbs_dir());
        let preferences = loaded_config.config.preferences.clone();
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                service
                    .cleanup_blocking(preferences.cache_max_age_days, preferences.cache_max_bytes)
            })
            .await;
        });
    }

    let loaded_albums = albums::load_or_init(&paths).map_err(|error| {
        format!(
            "no se pudo cargar {}: {error}",
            paths.albums_file().display()
        )
    })?;
    if let Some(warning) = loaded_albums.warning {
        startup_warnings.push(warning);
    }

    let loaded_marks = marks::load_or_init(&paths).map_err(|error| {
        format!(
            "no se pudo cargar {}: {error}",
            paths.marks_file().display()
        )
    })?;
    if let Some(warning) = loaded_marks.warning {
        startup_warnings.push(warning);
    }

    let loaded_faces = faces::load_or_init(&paths).map_err(|error| {
        format!(
            "no se pudo cargar {}: {error}",
            paths.faces_file().display()
        )
    })?;
    if let Some(warning) = loaded_faces.warning {
        startup_warnings.push(warning);
    }

    let loaded_locks = locks::load_or_init(&paths).map_err(|error| {
        format!(
            "no se pudo cargar {}: {error}",
            paths.locks_file().display()
        )
    })?;
    if let Some(warning) = loaded_locks.warning {
        startup_warnings.push(warning);
    }
    let models_dir = match resolve_models_dir() {
        Some(dir) => dir,
        None => {
            startup_warnings.push(
                "Los modelos de rostros no están instalados: la sección Rostros no podrá analizar fotos."
                    .to_string(),
            );
            paths.cache_dir().join("models")
        }
    };

    for warning in check_media_tools() {
        startup_warnings.push(warning);
    }

    let explicit_static = options.static_dir.or_else(|| {
        env::var_os(STATIC_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    let static_dir = resolve_static_dir(explicit_static).map_err(|error| error.to_string())?;

    let state = AppState::new(
        paths.clone(),
        loaded_config.config,
        loaded_albums.store,
        loaded_marks.store,
        loaded_faces.store,
        loaded_locks.store,
        models_dir,
        startup_warnings.clone(),
    );

    let static_service = ServeDir::new(&static_dir)
        .append_index_html_on_directories(true)
        .fallback(ServeFile::new(static_dir.join("index.html")));
    let app = Router::new()
        .nest("/api", api::router(state))
        .fallback_service(static_service);

    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, options.port));
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("no se pudo abrir el puerto local {address}: {error}"))?;
    let local_address = listener
        .local_addr()
        .map_err(|error| format!("no se pudo obtener la dirección local: {error}"))?;
    let url = format!("http://127.0.0.1:{}/", local_address.port());

    println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
    println!("  URL:          {url}");
    println!("  Configuración: {}", paths.config_file().display());
    println!("  Álbumes:       {}", paths.albums_file().display());
    println!("  Miniaturas:    {}", paths.thumbs_dir().display());
    println!("  Estáticos:     {}", static_dir.display());
    for warning in &startup_warnings {
        eprintln!("  Aviso: {warning}");
    }
    println!("Pulsa Ctrl+C para detener el servidor.");

    if options.no_open {
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal())
            .await
            .map_err(|error| format!("el servidor se detuvo con error: {error}"))?;
        return Ok(());
    }

    if !options.browser && window::has_display() {
        // El servidor sigue atendiendo en los hilos del runtime de Tokio
        // mientras la ventana nativa ocupa el hilo principal. No se instala
        // aquí el manejador de señales: al cerrar la ventana se aborta la
        // tarea y Ctrl+C/SIGTERM terminan el proceso completo con normalidad.
        let server = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                eprintln!("Error: el servidor se detuvo con error: {error}");
            }
        });
        let native_url = format!("{url}?native=1");
        let window_state_file = paths.window_state_file();
        let geometry = storage::read_json::<window::WindowGeometry>(&window_state_file)
            .ok()
            .flatten();
        match window::run(&native_url, geometry) {
            Ok(saved) => {
                if let Some(saved) = saved {
                    let _ = storage::atomic_write_json(&window_state_file, &saved);
                }
                server.abort();
                return Ok(());
            }
            Err(error) => {
                eprintln!(
                    "No se pudo abrir la ventana nativa ({error}); se abrirá en el navegador."
                );
                open_in_browser(&url);
                let _ = server.await;
                return Ok(());
            }
        }
    }

    open_in_browser(&url);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| format!("el servidor se detuvo con error: {error}"))?;
    Ok(())
}

fn open_in_browser(url: &str) {
    match Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_) => {}
        Err(error) => eprintln!(
            "No se pudo abrir el navegador automáticamente ({error}); abre {url} manualmente."
        ),
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch_index(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html>").unwrap();
    }

    #[test]
    fn parses_arguments() {
        let options = parse_args([
            OsString::from("--no-open"),
            OsString::from("--port"),
            OsString::from("8123"),
            OsString::from("--static-dir"),
            OsString::from("/tmp/static"),
        ])
        .unwrap();
        assert_eq!(options.port, 8123);
        assert!(options.no_open);
        assert!(!options.browser);
        assert_eq!(options.static_dir, Some(PathBuf::from("/tmp/static")));

        let browser = parse_args([OsString::from("--browser")]).unwrap();
        assert!(browser.browser);
        assert!(!browser.no_open);

        let equals = parse_args([
            OsString::from("--port=9000"),
            OsString::from("--static-dir=/srv/web"),
        ])
        .unwrap();
        assert_eq!(equals.port, 9000);
        assert_eq!(equals.static_dir, Some(PathBuf::from("/srv/web")));

        assert!(parse_args([OsString::from("--port"), OsString::from("99999")]).is_err());
        assert!(parse_args([OsString::from("--desconocido")]).is_err());
    }

    #[test]
    fn finds_static_from_target_release_layout() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let expected = project.join("static");
        touch_index(&expected);
        let exe_dir = project.join("target/release");
        std::fs::create_dir_all(&exe_dir).unwrap();

        let candidates =
            static_dir_candidates(None, Some(&exe_dir), None, &project.join("no-manifest"));
        let expected_canonical = std::fs::canonicalize(&expected).unwrap();
        assert!(candidates.iter().any(|candidate| {
            std::fs::canonicalize(candidate)
                .map(|canonical| canonical == expected_canonical)
                .unwrap_or(false)
        }));
    }

    #[test]
    fn finds_static_from_appdir_layout() {
        let dir = tempfile::tempdir().unwrap();
        let appdir = dir.path().join("AppDir");
        let expected = appdir.join("usr/share/visor_fotos/static");
        touch_index(&expected);
        let exe_dir = appdir.join("usr/bin");

        let candidates = static_dir_candidates(
            Some(&appdir),
            Some(&exe_dir),
            None,
            &dir.path().join("no-manifest"),
        );
        assert_eq!(candidates.first(), Some(&expected));
    }

    #[test]
    fn explicit_static_dir_takes_precedence_and_is_validated() {
        let dir = tempfile::tempdir().unwrap();
        let explicit = dir.path().join("mis-estaticos");
        touch_index(&explicit);
        let resolved = resolve_static_dir(Some(explicit.clone())).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(explicit).unwrap());

        let missing = dir.path().join("no-existe");
        assert!(resolve_static_dir(Some(missing)).is_err());
    }
}

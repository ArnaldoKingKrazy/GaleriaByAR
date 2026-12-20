# Plan de Desarrollo: Visor de Fotos Local (Rust + HTML/CSS/JS + AppImage)

Aplicación local-first, ultraligera y de bajo consumo de RAM para visualizar fotos en **CachyOS Linux**. Combina un backend de alto rendimiento en **Rust** con una interfaz web moderna inspirada en **Google Photos**, un visor **Lightbox** limpio, **álbumes virtuales sin mover ni copiar archivos**, **respaldo/restauración** de configuraciones y álbumes, validación de **ruta exacta de carpetas** y empaquetado final como **AppImage**.

---

## 1. Arquitectura y Stack Tecnológico

* **Backend (Rust):**
  * **Framework HTTP:** `axum` + `tokio` (asíncrono, rápido y modular).
  * **Escaneo de archivos:** `walkdir` (recorrido recursivo rápido de carpetas).
  * **Procesamiento de imágenes y miniaturas:** `image` (o `fast_image_resize`) para generar miniaturas en **WebP** en caché.
  * **Metadatos y fechas:** `kamadak-exif` (lectura de fecha real de captura EXIF con fallback a `metadata.modified()`).
  * **Diálogos nativos (KDE/Wayland):** `rfd` (*Rusty File Dialog*) o `kdialog` para seleccionar carpetas y rutas de respaldo.
  * **Papelera segura:** `trash` (para enviar fotos a la papelera del sistema en lugar de borrarlas permanentemente).
  * **Serialización y persistencia:** `serde` + `serde_json` para `config.json`, `albums.json` y archivos de respaldo.
  * **Archivos estáticos:** `tower-http` (`ServeDir`) para servir `index.html`, `styles.css` y `app.js`.

* **Rutas de Estado Persistentes (Linux / XDG):**
  * Configuración y álbumes en `~/.config/visor_fotos/` (respetando `XDG_CONFIG_HOME`).
  * Caché de miniaturas WebP en `~/.cache/visor_fotos/` (respetando `XDG_CACHE_HOME`).
  * Nunca escribir estado dentro del directorio del ejecutable ni del bundle del AppImage.

* **Frontend (HTML5 / CSS3 / Vanilla JS):**
  * Sin frameworks pesados (cero build step, cero `node_modules`).
  * Estética **Dark Mode minimalista** con toques sutiles de *glassmorphism* en barras y botones flotantes.
  * `loading="lazy"` y `decoding="async"` para gestión eficiente de memoria en el navegador.

---

## 2. Estructura del Proyecto

```text
visor_fotos/
├── Cargo.toml
├── PLAN.md
├── src/
│   ├── main.rs             # Inicialización de Axum, rutas API y apertura opcional del navegador
│   ├── paths.rs            # Resolución de rutas XDG (~/.config/visor_fotos y ~/.cache/visor_fotos)
│   ├── config.rs           # Lectura/escritura de config.json y vista predeterminada
│   ├── albums.rs           # Álbumes virtuales y validación de existencia de ruta exacta
│   ├── backup.rs           # Exportación y restauración de configuraciones y álbumes
│   ├── scanner.rs          # Escaneo con walkdir, filtrado de extensiones y lectura EXIF
│   ├── thumbs.rs           # Generación y caché de miniaturas WebP (ej. altura 320px)
│   └── api.rs              # Endpoints REST (carpetas, vista, álbumes, respaldo, fotos, papelera)
└── static/
    ├── index.html          # Estructura principal, modal de carpetas/álbumes/respaldos y Lightbox
    ├── styles.css          # Layout justificado tipo Google Photos + animaciones Lightbox
    └── app.js              # Consumo de API, agrupación por fecha, zoom/pan y atajos

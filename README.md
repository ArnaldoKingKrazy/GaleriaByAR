# Visor de Fotos

Visor de fotos local para Linux (KDE/Wayland incluido), con backend Rust/Axum, frontend HTML/CSS/JavaScript sin paso de compilación y ventana nativa propia (GTK4 + WebKitGTK 6.0). Las fotos se leen en su ubicación original; los álbumes son virtuales y no destructivos.

## Descarga e instalación

Los paquetes de la versión 1.0.0 están en [Releases](https://github.com/ArnaldoKingKrazy/GaleriaByAR/releases/latest):

### AppImage

```bash
chmod +x visor_fotos-1.0.0-x86_64.AppImage
./visor_fotos-1.0.0-x86_64.AppImage
```

Es un ejecutable autónomo: no se instala nada. Necesita GTK4 (4.20+) y WebKitGTK 6.0 en el sistema (ver [Requisitos](#requisitos)).

### Flatpak

```bash
flatpak install --user GaleriaByAR.flatpak
flatpak run io.github.ArnaldoKingKrazy.GaleriaByAR
```

Si falta el runtime `org.gnome.Platform//49`, Flatpak ofrece instalarlo desde Flathub durante la instalación. Para desinstalarlo: `flatpak uninstall --user io.github.ArnaldoKingKrazy.GaleriaByAR`.

## Capturas

| Biblioteca | Fotos de una carpeta |
| --- | --- |
| ![Biblioteca](docs/screenshots/01-biblioteca.png) | ![Fotos de una carpeta](docs/screenshots/02-carpeta.png) |

| Visor | Rostros | Cajas de rostros |
| --- | --- | --- |
| ![Visor](docs/screenshots/03-visor.png) | ![Rostros](docs/screenshots/04-rostros.png) | ![Cajas de rostros](docs/screenshots/05-cajas-rostros.png) |

## Características

- **Ventana nativa**: la interfaz se abre en una ventana propia con GTK4 y WebKitGTK 6.0 (sin navegador externo). Opcionalmente se puede abrir en el navegador con `--browser` o dejar solo el servidor con `--no-open`.
- **Biblioteca local**: registra carpetas y escanea imágenes JPEG, PNG, WebP, GIF, BMP, TIFF y vídeos (MP4, WebM, MOV, MKV, AVI) de forma recursiva, omitiendo archivos y carpetas ocultos. Lee fechas EXIF (`DateTimeOriginal`, `DateTimeDigitized`, `DateTime`) con alternativa a la fecha de modificación. Los vídeos exponen dimensión y duración (con `ffprobe`) y su póster en la cuadrícula; la reproducción usa `<video>` con controles nativos del navegador.
- **Miniaturas WebP** sin pérdida, con orientación EXIF aplicada y caché en disco por ruta, tamaño, mtime y altura. TIFF se muestra en el visor mediante una copia convertida a JPEG (la caché se guarda en el mismo directorio). La caché se limpia al arrancar: se borran las miniaturas sin usar en 60 días y, si ocupa más de 2 GB, las usadas hace más tiempo.
- **Actualización automática** (activable en Ajustes): un vigilante `inotify` observa las carpetas registradas, incluidas las subcarpetas nuevas, y avisa al frontend por `/api/events`. La vista afectada se refresca sola pasados unos segundos, reutilizando el índice persistente y el diff del escaneo (solo se relee y actualiza lo cambiado). Si el sistema de archivos no soporta inotify, la app sigue funcionando sin esta función.
- **Índice persistente de metadatos**: los datos ya inspeccionados (dimensiones, fechas EXIF, duración de vídeo…) se guardan en `$XDG_CACHE_HOME/visor_fotos/metadata-index.json`, de modo que al reabrir la aplicación solo se relee lo que cambió (tamaño o fecha de modificación). Las entradas sin usar en 30 días se descartan y el índice se limita a 50 000 rutas.
- **Carpetas grandes**: al abrir una carpeta, el escaneo se envía por lotes en streaming (NDJSON) y la cuadrícula va mostrando cada tanda en cuanto está lista, sin esperar a recorrer todas las subcarpetas. La maquetación se recalcula solo en las secciones de fecha modificadas, las filas fuera de pantalla se omiten al dibujar (`content-visibility`) y las miniaturas solo se piden al acercarse al área visible; al abrir el visor o cambiar de carpeta/vista se pausan y cancelan las peticiones pendientes (las de la vista anterior el servidor las descarta y no genera más de dos miniaturas a la vez). El selector de fotos para álbumes también carga por lotes (120). El escaneo reparte la inspección EXIF/ffprobe entre varios hilos y lee solo las cabeceras EXIF en JPEG, PNG y WebP, sin recorrer la imagen completa.
- **Buscador global** en la barra superior: busca por nombre de archivo y agrupa coincidencias de etiquetas, personas, álbumes y carpetas; Enter abre la vista de resultados. La cuadrícula se maneja con el teclado (flechas o h/j/k/l, Enter para el visor, espacio para seleccionar, `f` favorito y `e` editar) y la barra de selección permite etiquetar, puntuar con estrellas y girar en lote. En vistas con varias fechas, una línea de tiempo lateral salta de un año o mes a otro.
- **Álbumes virtuales**: guardan referencias exactas `{path, folder}`. Nunca copian, mueven ni borran fotos al crear/editar álbumes. Si una carpeta o archivo falta, la referencia se muestra como *ruta faltante* y se puede quitar manualmente; el álbum no se rompe ni se borra. La entrada *Álbumes* de la barra lateral abre una vista general con una tarjeta y vista previa en mosaico de cada álbum; un clic (o Enter) abre el álbum, y la tarjeta incluye una «×» para eliminarlo y un botón de volver dentro del álbum. Dentro de un álbum las fotos se muestran en una colección plana, **sin agrupar por fecha**.
- **Vista predeterminada** (`all`, `folder` o `album`) configurable desde la interfaz con el botón *Fijar vista*.
- **Árbol de carpetas en la barra lateral**: cada carpeta registrada muestra sus subcarpetas como nodos expandibles. Al pulsar un subnodo se filtra la vista a esa carpeta; al pulsar la carpeta raíz se muestran todas sus subcarpetas (escaneo recursivo).
- **Tipo de presentación elegible**: cuadrícula justificada (por relación de aspecto), cuadrícula uniforme de miniaturas cuadradas o lista vertical con nombre, dimensiones, tamaño y fecha. La elección se guarda en `config.json`.
- **Interfaz estilo galería**: la entrada *Todas las fotos* es un explorador de carpetas con tarjetas al estilo Álbumes (incluida una miniatura de portada): se entra carpeta a carpeta con migas de pan y botón *Atrás*, y se pueden ver las fotos de la carpeta sin salir de esa sección. Dentro de una carpeta las fotos se agrupan por fecha (nunca en álbumes). Incluye selección múltiple, estados vacíos claros, avisos y notificaciones. El botón *Fijar vista* se oculta cuando la vista ya es la predeterminada (solo queda la insignia).
- **Vídeos largos**: a partir de 10 minutos se abren al instante con su póster y controles (sin forzar la reproducción), para que el búfer empiece cuando el usuario pulsa play; el indicador de carga tiene un tope y nunca se queda girando. El panel de información muestra los códecs de vídeo y audio. Si el vídeo original no carga, el visor prepara automáticamente una versión compatible (copia del flujo y recodificación solo del audio a AAC/Opus en una versión MP4/WebM guardada en caché) y la usa como src del `<video>`; también se puede lanzar manualmente con **«Preparar para ver»**. La versión preparada se reproduce con búsqueda normal (se borran las más antiguas al superar 20 GB).
- **Lightbox oscuro**: controles que se ocultan automáticamente a los 2 s, zoom con rueda o doble clic en el punto del cursor, paneo arrastrando, navegación con teclado, panel de información y botones para girar 90° a izquierda o derecha. El giro se guarda en la etiqueta EXIF `Orientation` del archivo original (JPEG, PNG, WebP o TIFF) sin recodificar los píxeles, de modo que otras aplicaciones muestran la foto con la orientación elegida. El panel de información incluye marcadores, etiquetas y las personas detectadas en la foto, con acceso directo a su vista.
- **Editor propio de fotos y vídeo** (botón *Editar* o tecla `E` en el visor), sin demos ni marcas de agua:
  - Fotos JPEG, PNG, WebP y TIFF: recorte arrastrable, giro de 90°, volteo, brillo, contraste, saturación, deshacer/rehacer y restablecer. La vista previa se dibuja en un canvas con las mismas operaciones que aplica el servidor, que procesa los píxeles a resolución completa. Al guardar se escribe un temporal junto al original y se sustituye de forma atómica, conservando el formato, los permisos y la fecha de captura. La fecha de captura o modificación se conserva para que la foto no cambie de posición. Antes de reemplazar el archivo se conserva el original como `.nombre.visor-bak` (última versión, activable en Ajustes).
  - Vídeos MP4/M4V/MOV/MKV (H.264/AAC), WebM (VP9/Opus), OGV/OGG (Theora/Vorbis) y AVI (MPEG-4/MP3): recorte de inicio/fin, giro, volteo, recorte de encuadre y silencio, con progreso real y cancelación que detiene `ffmpeg` y borra los temporales; la fecha original del vídeo se conserva para que no salte de posición. Si `ffmpeg`/`ffprobe` no están disponibles, la edición de vídeo se desactiva con un aviso.
- **Ajustes** (rueda dentada en la barra superior, junto a Actualizar y al icono de atajos de teclado), organizados en pestañas *Apariencia*, *Galería*, *Edición*, *Caché y datos*, *Respaldo* e *Información* (versión, creador y tecnologías usadas): tema (oscuro, claro o automático), color de acento, cabecera compacta, barra lateral compacta, mostrar u ocultar las rutas de carpetas, tamaño de las miniaturas, orden de la galería (fecha ascendente/descendente, nombre, tamaño), segundos de la presentación automática, actualización automática, copia de seguridad antes de editar, calidad JPEG y de vídeo, exclusiones de la biblioteca, caducidad y tamaño máximo de la caché de miniaturas y caducidad del índice de metadatos. Se guardan en `config.json`: apariencia, tamaño, orden y copias se aplican al instante; los límites de caché y del índice al reiniciar.
- **Apariencia**: tema claro/oscuro/automático y color de acento personalizable (se propaga por botones, focos y controles activos). El visor de fotos a pantalla completa mantiene su fondo oscuro.
- **Presentación automática** en el visor (botón ▶ o tecla `P`), con intervalo configurable (2–60 s). Las fotos avanzan por temporizador y los vídeos al terminar; al llegar al final vuelve a la primera.
- **Exclusiones de biblioteca**: patrones con `*` y `?` (por nombre o ruta completa) para no escanear archivos o carpetas concretas, aplicables sin reiniciar.
- **Calidad de guardado**: calidad JPEG al editar fotos (50–100) y calidad de vídeo (rápida, equilibrada o alta), que ajusta preset y CRF de H.264/VP9.
- **Ventana recordada**: tamaño y estado maximizado de la ventana nativa se conservan entre ejecuciones en `$XDG_CONFIG_HOME/visor_fotos/window.json`.
- **Favoritos, estrellas y etiquetas**: cada foto o vídeo puede marcarse como favorito, puntuarse de 0 a 5 estrellas y etiquetarse libremente desde el visor (corazón en la barra superior, estrellas en la barra inferior y etiquetas en el panel de información). Las entradas **Favoritos** y **Etiquetas** de la barra lateral reúnen las fotos marcadas y las etiquetas usadas (estas como botones compactos). Desde la cabecera de la vista de etiquetas se crean nuevas, cada una se puede renombrar o eliminar, y en el visor aparecen como sugerencias para añadirlas a la foto sin perder el campo libre. Se guardan en `marks.json` sin tocar los archivos originales, se muestran como insignia en la cuadrícula y se incluyen en el respaldo.
- **Carpetas protegidas con contraseña**: desde el icono de candado de la barra superior se protege cualquier carpeta registrada (hash Argon2id con sal en `locks.json`; nunca se guarda la contraseña). Mientras está bloqueada no se escanea ni aparece en la barra lateral, el árbol, los álbumes o las búsquedas, y sus fotos no se sirven por la API; se desbloquea para la sesión desde el mismo panel y se vuelve a bloquear por inactividad (1–120 min, configurable) o al cerrar la aplicación. El candado protege el acceso dentro de la app, no cifra los archivos.
- **Archivos ocultos**: por defecto se omiten los nombres que empiezan por punto; una carpeta oculta registrada a mano sí se escanea y la preferencia «Incluir archivos ocultos» (Ajustes → Galería) hace que también entren sus archivos y subcarpetas ocultas.
- **Rostros**: la sección *Rostros* (barra lateral, tras Etiquetas) detecta caras al abrirla y las agrupa por parecido, con dos pestañas: *Con nombre* (predeterminada, avatares circulares de cada persona) y *Sin nombre* (grupos anónimos). Puedes nombrar un grupo, fusionarlo con una persona existente («Enviar a»), renombrarlo (fusiona grupos), quitarle el nombre o descartarlo con *Eliminar grupo* si no interesa (las fotos no se tocan). Dentro de un grupo sin nombre, una foto (menú contextual) o varias a la vez (selección → *Enviar a persona*) se pueden asignar a una persona existente o nueva. Cada persona puede usar como avatar la cara que elijas (*Cambiar foto*) y, desde su vista de fotos, quitar una foto que no corresponda (sus caras dejan de agruparse con ella). La inferencia es local (YuNet para detectar y SFace para el vector de 128 dimensiones, con `tract`; los modelos ONNX se incluyen en `vendor/models`), nunca envía fotos fuera del equipo. Las cajas y nombres se guardan en `faces.json` (sin tocar las fotos) y los vectores en una caché regenerable; cada foto se analiza una vez por fecha+tamaño, con progreso y cancelación desde la cabecera. Incluye avatares recortados de cada cara, vista de fotos por persona o grupo, menú contextual para nombrar y respaldo.
- **Portada de álbum elegible**: el botón *Portada* de la cabecera del álbum abre un selector con sus fotos (también se puede fijar desde el visor) y *Quitar portada* vuelve a la automática. La portada manual encabeza el mosaico de la tarjeta del álbum.
- **Menú contextual propio** en las tarjetas y en el visor (abrir, editar, favorito, girar, añadir a álbum, mover a papelera y copiar ruta), en lugar del menú del navegador.
- **Papelera del sistema**: las fotos seleccionadas o la foto actual del visor se envían a la papelera con el crate `trash`; las referencias de álbum se conservan como rutas faltantes.
- **Respaldo y restauración** (también desde la pestaña *Respaldo* de Ajustes): exporta/importa la configuración y los álbumes como JSON legible, con validación estructural previa, escritura atómica y copias `.pre-restore-*` antes de restaurar.
- **Persistencia XDG**: nunca guarda estado junto al binario ni dentro del AppImage.

## Estado y rutas XDG

| Dato | Ruta |
| --- | --- |
| Configuración y vista predeterminada | `$XDG_CONFIG_HOME/visor_fotos/config.json` (o `~/.config/visor_fotos/config.json`) |
| Álbumes virtuales | `$XDG_CONFIG_HOME/visor_fotos/albums.json` (o `~/.config/visor_fotos/albums.json`) |
| Miniaturas WebP | `$XDG_CACHE_HOME/visor_fotos/thumbs` (o `~/.cache/visor_fotos/thumbs`) |
| Favoritos, estrellas y etiquetas | `$XDG_CONFIG_HOME/visor_fotos/marks.json` (o `~/.config/visor_fotos/marks.json`) |
| Rostros detectados y personas asignadas | `$XDG_CONFIG_HOME/visor_fotos/faces.json` (o `~/.config/visor_fotos/faces.json`) |
| Carpetas protegidas (solo hash y sal) | `$XDG_CONFIG_HOME/visor_fotos/locks.json` (o `~/.config/visor_fotos/locks.json`) |
| Vectores de reconocimiento facial | `$XDG_CACHE_HOME/visor_fotos/face-embeddings.json` (o `~/.cache/visor_fotos/face-embeddings.json`) |
| Índice de metadatos del escáner | `$XDG_CACHE_HOME/visor_fotos/metadata-index.json` (o `~/.cache/visor_fotos/metadata-index.json`) |
| Vídeos preparados para reproducir | `$XDG_CACHE_HOME/visor_fotos/video` (o `~/.cache/visor_fotos/video`) |
| Tamaño y estado de la ventana | `$XDG_CONFIG_HOME/visor_fotos/window.json` (o `~/.config/visor_fotos/window.json`) |
| Copias previas a restauración | `*.pre-restore-<fecha>` junto a `config.json` y `albums.json` |

Si `config.json` o `albums.json` contienen JSON inválido o una estructura incompatible, se preservan como `*.invalido-<fecha>` y se recrean unos valores por defecto, mostrando un aviso en la interfaz.

## Requisitos

- Linux con Rust estable (probado con `rustc`/`cargo` 1.99).
- Bibliotecas de desarrollo y ejecución `gtk4` (4.20 o superior) y `webkitgtk-6.0` (WebKitGTK 6.0). En CachyOS/Arch: `sudo pacman -S --needed base-devel pkgconf gtk4 webkitgtk-6.0`.
- Para desarrollo: `cargo`, `node` (opcional, para `node --check static/app.js`).
- En el escritorio: un portal XDG/GTK para los diálogos nativos de carpetas y archivos (`rfd`), una papelera compatible con freedesktop (`trash`) y `xdg-open` solo si se usa `--browser` o no hay sesión gráfica.
- Para vídeos: `ffprobe` (metadatos) y `ffmpeg` (póster y edición). El AppImage puede incluir ambos empaquetados (ver más abajo); si no, se usan los del sistema. La reproducción en el Lightbox usa GStreamer a través de WebKitGTK: el proyecto incluye en `vendor/gstreamer-1.0/` los demultiplexores de MP4/MOV, WebM/MKV, Ogg y AVI (`qtdemux`, `matroskademux`, `oggdemux`, `avidemux`), así que no hace falta `gst-plugins-good`/`gst-plugins-base` en el sistema. Los decodificadores (H.264, VP8, VP9, AAC, MP3…) sí los aporta el sistema (`gst-libav`, `gst-plugins-bad`, `gst-plugins-ugly`); si falta el códec, el vídeo se muestra con su póster pero no reproduce, y el visor muestra el mensaje de error estándar en lugar de la imagen.
- Rostros: no necesita dependencias del sistema; los modelos ONNX de `vendor/models` se empaquetan en el AppImage y la inferencia se ejecuta con `tract` en Rust puro.
- Para AppImage: `appimagetool` (o `curl` para que el script lo descargue) y `rsvg-convert` si quieres regenerar el PNG del icono. El AppImage no incluye GTK4 ni WebKitGTK: se usan las bibliotecas del sistema.

## Desarrollo y ejecución

```bash
cd /home/aerc/Proyectos/GaleriaByAR

# Ejecutar en desarrollo (abre la ventana nativa)
cargo run

# Opciones de línea de comandos
cargo run -- --no-open --port 8123
cargo run -- --browser --port 8123
cargo run -- --static-dir ./static
```

Opciones disponibles:

```text
visor_fotos [OPCIONES]

  --port <PUERTO>        Puerto local (por defecto uno libre; escucha solo en 127.0.0.1)
  --browser              Abre la interfaz en el navegador en lugar de la ventana nativa
  --no-open              No abre ventana ni navegador (solo servidor local)
  --static-dir <RUTA>    Directorio que contiene index.html, styles.css y app.js
  -h, --help             Muestra la ayuda
  -V, --version          Muestra la versión
```

Variables de entorno: `XDG_CONFIG_HOME`, `XDG_CACHE_HOME` y `VISOR_FOTOS_STATIC_DIR` (equivalente a `--static-dir`, con prioridad de `--static-dir`).

### Resolución de `static/`

El binario busca `index.html` en este orden:

1. `--static-dir` o `VISOR_FOTOS_STATIC_DIR`.
2. `$APPDIR/usr/share/visor_fotos/static` y `$APPDIR/static` (AppImage/AppDir).
3. Relativo al ejecutable: `./static`, `../share/visor_fotos/static` (instalación o `AppDir/usr/bin`) y `../../static` (`target/release`).
4. `./static` en el directorio de trabajo actual.
5. `static/` del proyecto en tiempo de compilación.

## Uso

1. Abre la aplicación y pulsa **Añadir carpeta** (botón `+` en *Carpetas*). Puedes usar el diálogo nativo del sistema o escribir una ruta absoluta.
2. Navega por **Todas las fotos** (tarjetas de carpetas), una carpeta o un álbum desde la barra lateral.
3. Elige el **tipo de vista** en la cabecera: cuadrícula justificada, cuadrícula uniforme o lista. Se recuerda entre sesiones. En las vistas de carpeta las fotos se agrupan por fecha; en los álbumes no hay agrupación por fecha. En carpetas con muchos elementos la lista se amplía automáticamente al desplazarse o con el botón *Mostrar más*, mientras las miniaturas se cargan de forma diferida.
4. Pulsa **Seleccionar** (o mantén `Ctrl`/`⌘` al hacer clic) para elegir varias fotos y:
   - añadirlas a un álbum existente o crear uno nuevo,
   - quitarlas de un álbum (si estás viendo un álbum),
   - moverlas a la papelera del sistema.
5. En un álbum, **Añadir fotos** abre un selector con la biblioteca completa. Las fotos que ya estaban se omiten y se informa del recuento.
6. **Fijar vista** guarda la vista actual (todas, carpeta o álbum) como vista inicial en `config.json`.
7. **Respaldo** permite descargar el JSON (en la ventana nativa se guarda en la carpeta de descargas del usuario sin sobrescribir), guardarlo con el diálogo del sistema o restaurar un respaldo validado.

### Lightbox

| Acción | Control |
| --- | --- |
| Foto anterior / siguiente | `←` / `→` o botones laterales |
| Cerrar visor (o panel de información) | `Esc` o botón `×` |
| Pantalla completa | `F` |
| Panel de información | `I` |
| Presentación automática | `P` o botón ▶ |
| Mover a la papelera | `Supr` (pide confirmación) |
| Zoom | Rueda del ratón o doble clic (100% ↔ 250%) |
| Paneo | Arrastrar con el botón izquierdo cuando hay zoom |
| Zoom por pasos / ajustar | Botones `+`, `−`, `100%`, o teclas `+`, `−`, `0` |

Los controles del lightbox se ocultan automáticamente tras 2 segundos sin movimiento y reaparecen al mover el puntero o pulsar una tecla.

## API local

El servidor escucha solo en `127.0.0.1` y sirve la API bajo `/api`:

| Método | Ruta | Descripción |
| --- | --- | --- |
| `GET` | `/api/health` | Estado del servidor |
| `GET` | `/api/bootstrap` | Configuración, álbumes, vista resuelta y avisos de arranque |
| `GET` | `/api/config` | Configuración actual |
| `PUT` | `/api/config/default-view` | Fija la vista predeterminada (`{"kind":"all"}`, `{"kind":"folder","path":"..."}` o `{"kind":"album","album_id":"..."}`) |
| `PUT` | `/api/config/view-mode` | Cambia el tipo de vista (`{"view_mode":"justified"\|"grid"\|"list"}`) |
| `PUT` | `/api/config/preferences` | Cambia las preferencias (miniaturas, orden, copia al editar, límites de caché e índice) |
| `GET` | `/api/folders` | Carpetas registradas y si existen |
| `POST` | `/api/folders` | Añade una carpeta (`{"path":"/ruta"}`) |
| `POST` | `/api/folders/pick` | Abre el diálogo nativo y añade la carpeta elegida |
| `DELETE` | `/api/folders` | Quita una carpeta de la biblioteca (`{"path":"/ruta"}`) sin borrar archivos |
| `GET` | `/api/photos` | Escanea todas las carpetas o una concreta (`?folder=/ruta`, que admite subcarpetas de una carpeta registrada) |
| `GET` | `/api/photo?path=...` | Sirve el archivo original autorizado; acepta peticiones `Range` (necesario para reproducir vídeos). TIFF se sirve como JPEG convertido |
| `GET` | `/api/thumb?path=...&h=320` | Sirve o genera la miniatura WebP (`h` entre 64 y 640); para vídeos usa `ffmpeg` para extraer un fotograma |
| `POST` | `/api/photo/orientation` | Gira 90° y guarda la orientación EXIF (`{"path":"...","direction":"cw"\|"ccw"}`) |
| `POST` | `/api/photo/edit` | Aplica recorte, giro, volteo y ajustes y sustituye la foto original (`{"path":"...","edit":{...}}`) |
| `POST` | `/api/video/edit` | Edita un vídeo con `ffmpeg`; responde NDJSON con progreso y resultado (`{"path":"...","edit":{...}}`) |
| `POST` | `/api/video/prepare` | Prepara una versión compatible en caché (`{"path":"..."}`), con progreso NDJSON |
| `GET` | `/api/video/prepared/{id}` | Sirve un vídeo preparado (admite `Range`) |
| `GET` | `/api/tree?folder=/ruta` | Árbol de subcarpetas de una carpeta registrada (todas las si no hay `folder`) |
| `POST` | `/api/folder-covers` | Portada de cada carpeta del explorador (`{"folders":["/ruta", ...]}`) |
| `GET` | `/api/albums` | Lista resúmenes de álbumes |
| `POST` | `/api/albums` | Crea un álbum (`{"name":"..."}`) |
| `PUT` | `/api/albums/{id}/cover` | Fija (`{"path":"..."}`) o quita (`{"path":null}`) la portada manual |
| `PATCH` | `/api/albums/{id}` | Renombra un álbum |
| `DELETE` | `/api/albums/{id}` | Elimina el álbum y sus referencias; no toca las fotos |
| `GET` | `/api/albums/{id}/photos` | Fotos disponibles y rutas faltantes del álbum |
| `POST` | `/api/albums/{id}/items` | Añade referencias (`{"items":[{"path":"...","folder":"..."}]}`) |
| `DELETE` | `/api/albums/{id}/items` | Quita referencias del álbum |
| `GET` | `/api/marks` | Favoritos, estrellas y etiquetas guardados |
| `GET` | `/api/favorites` | Fotos marcadas como favoritas |
| `GET` | `/api/tags` | Etiquetas conocidas y número de fotos de cada una |
| `PUT` | `/api/tags` | Crea una etiqueta (`{"name":"viaje"}`) |
| `PATCH` | `/api/tags` | Renombra o fusiona etiquetas (`{"from":"viaje","to":"vacaciones"}`) |
| `DELETE` | `/api/tags` | Elimina una etiqueta de todas las fotos (`{"name":"viaje"}`) |
| `GET` | `/api/tags/photos?tag=...` | Fotos que llevan una etiqueta |
| `PUT` | `/api/marks` | Guarda el marcador de una foto (`{"path":"...","mark":{"favorite":true,"rating":4,"tags":["playa"]}}`) |
| `POST` | `/api/trash` | Mueve fotos a la papelera (`{"items":[{"path":"...","folder":"..."}]}`) |
| `GET` | `/api/backup/export` | Descarga el respaldo JSON |
| `POST` | `/api/backup/save` | Guarda el respaldo con el diálogo nativo |
| `POST` | `/api/backup/restore` | Restaura desde el cuerpo JSON |
| `POST` | `/api/backup/restore-file` | Restaura eligiendo el archivo con el diálogo nativo |

Formato del respaldo:

```json
{
  "format": "visor_fotos_backup",
  "version": 1,
  "exported_at": "...",
  "app_version": "0.1.0",
  "config": { "version": 1, "default_view": { "kind": "all" }, "view_mode": "justified", "folders": [] },
  "albums": { "version": 1, "albums": [] }
}
```

## Pruebas

```bash
cargo test
cargo clippy --all-targets -- -D warnings
node --check static/app.js
```

Las pruebas unitarias cubren persistencia atómica y recuperación de JSON inválido, validación de configuración y respaldos, referencias exactas y rutas faltantes en álbumes, escaneo/EXIF/dimensiones, caché de miniaturas WebP y resolución de estáticos. El flujo completo de la API (incluida la papelera) y de la interfaz se verificó con pruebas de humo sobre un servidor local.

## AppImage

Preparación incluida:

```text
packaging/AppRun                 Inicia usr/bin/visor_fotos y exporta APPDIR/VISOR_FOTOS_STATIC_DIR
packaging/visor-fotos.desktop    Entrada de escritorio
packaging/visor-fotos.svg/.png   Icono de la aplicación
scripts/build-appimage.sh        Monta build/AppDir y ejecuta appimagetool
```

Construir el AppImage:

```bash
./scripts/build-appimage.sh
# Resultado: dist/visor_fotos-<versión>-<arquitectura>.AppImage
```

Antes de construir el AppImage puedes descargar `ffmpeg`/`ffprobe` estáticos (GPLv3, de johnvansickle.com) con:

```bash
./scripts/fetch-ffmpeg.sh
# Los guarda en vendor/ffmpeg/ y el AppImage los incluye automáticamente.
```

Son unos 153 MB en disco (~40 MB comprimidos dentro del AppImage) y evitan depender del `ffmpeg` del sistema para reproducir pósteres, metadatos y editar vídeo. Si no se descargan, el AppImage sigue funcionando con las herramientas del sistema cuando existan.

El script:

1. Ejecuta `cargo build --release`.
2. Crea `build/AppDir` con:
   - `usr/bin/visor_fotos`,
   - `usr/share/visor_fotos/static/{index.html,styles.css,app.js}`,
   - `usr/share/visor_fotos/gstreamer-1.0/` y, si están en `vendor/`, `usr/share/visor_fotos/ffmpeg/{ffmpeg,ffprobe}`,
   - `AppRun`, `visor-fotos.desktop`, iconos y metadatos en `usr/share/...`.
3. Usa `appimagetool` del sistema o, si no está instalado, descarga el AppImage oficial `continuous` en `build/` y lo ejecuta con `--appimage-extract-and-run` para no depender de FUSE.
4. Genera el AppImage en `dist/` con permisos de ejecución.

Instalar `appimagetool` en CachyOS/Arch (opcional si el script lo descarga):

```bash
# Desde AUR con paru o yay
paru -S appimagetool-bin
# o
yay -S appimagetool-bin
```

También puedes indicar una herramienta concreta con `APPIMAGETOOL=/ruta/appimagetool ./scripts/build-appimage.sh`.

Ejecutar el AppImage:

```bash
chmod +x dist/visor_fotos-0.1.0-x86_64.AppImage
./dist/visor_fotos-0.1.0-x86_64.AppImage
```

Al ejecutarse, `AppRun` exporta `APPDIR` y `VISOR_FOTOS_STATIC_DIR="$APPDIR/usr/share/visor_fotos/static"`, de modo que el binario encuentra el frontend dentro del AppImage montado. Si el AppImage incluye `ffmpeg`/`ffprobe`, `AppRun` exporta `VISOR_FOTOS_FFMPEG_DIR` y los antepone al `PATH`; el backend prefiere esas copias frente a las del sistema. La configuración, los álbumes, el índice de metadatos y las miniaturas se siguen guardando únicamente en las rutas XDG del usuario.

> **Dependencias del sistema:** la ventana nativa usa GTK4 y WebKitGTK 6.0 del sistema; el AppImage no las empaqueta. En CachyOS/Arch instala `gtk4 webkitgtk-6.0`. Si no hay sesión gráfica o se pasa `--browser`, la interfaz se abre en el navegador.

## Flatpak

El repositorio incluye el manifiesto y el script para empaquetar como Flatpak:

```bash
sudo pacman -S --needed flatpak flatpak-builder
./scripts/build-flatpak.sh
flatpak run io.github.ArnaldoKingKrazy.GaleriaByAR
```

El script instala el runtime `org.gnome.Platform//49`, su SDK y la extensión de Rust, genera `cargo-sources.json` desde `Cargo.lock` (con `flatpak-cargo-generator`) y produce `dist/GaleriaByAR.flatpak`. El manifiesto vive en `packaging/flatpak/` con su metainfo AppStream, icono y desktop file propios del identificador de la app. El runtime 49 está marcado como fin de vida: para migrar a GNOME 50 hay que cambiar `runtime-version` en el manifiesto y la rama de la extensión de Rust (`25.08` → `26.08`).

### Notas para KDE/Wayland

- Por defecto se abre la ventana nativa GTK4/WebKitGTK 6.0; `--browser` usa `xdg-open` y `--no-open` deja solo el servidor local.
- Los diálogos de carpeta/archivo usan `rfd` con soporte de portal XDG y Wayland (si no hay portal disponible, se puede escribir la ruta manualmente en el diálogo de añadir carpeta).
- La papelera usa la implementación freedesktop de `trash`, compatible con KDE.

## Estructura del proyecto

```text
Cargo.toml
plan.md
src/
  main.rs       Arranque, CLI, resolución de estáticos y servidor Axum
  window.rs     Ventana nativa GTK4 + WebKitGTK 6.0 y descargas
  api.rs        Rutas /api, autorización y operaciones
  config.rs     Configuración, vista predeterminada y tipo de vista
  albums.rs     Álbumes virtuales, referencias exactas y faltantes
  backup.rs     Respaldo, validación y restauración
  marks.rs      Favoritos, estrellas y etiquetas por foto
  scanner.rs    Escaneo de imágenes, EXIF, índice persistente y DTO de foto
  thumbs.rs     Miniaturas WebP, caché y limpieza
  photo_edit.rs Edición de fotos: recorte, giro, volteo y color
  video_edit.rs Edición de vídeo con ffmpeg (progreso y cancelación)
  orientation.rs Orientación EXIF y metadatos tras recodificar
  media.rs      ffprobe/ffmpeg (del sistema o empaquetados)
  watcher.rs    Vigilancia de carpetas con inotify
  paths.rs      Rutas XDG
  storage.rs    Escritura atómica de JSON y utilidades
static/
  index.html
  styles.css
  app.js
packaging/
  AppRun
  visor-fotos.desktop
  visor-fotos.svg
  visor-fotos.png
scripts/
  build-appimage.sh
  fetch-ffmpeg.sh
```

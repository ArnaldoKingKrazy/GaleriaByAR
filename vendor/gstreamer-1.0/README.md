# Plugins de GStreamer incluidos

Copias de los plugins necesarios para que WebKitGTK pueda reproducir los
formatos de vídeo soportados por Visor de Fotos sin depender de que el sistema
tenga instalados `gst-plugins-good` y `gst-plugins-base`.

- Origen: paquetes de Arch Linux `gst-plugins-good` 1.28.10-2 y
  `gst-plugins-base` 1.28.10-2 (`x86_64`), de <https://gstreamer.freedesktop.org/>.
- Licencia: LGPL-2.1-or-later (GStreamer).
- Arquitectura: `x86_64`. En otras arquitecturas instala `gst-plugins-good` y
  `gst-plugins-base` del sistema.

Plugins incluidos:

| Archivo | Elementos principales |
| --- | --- |
| `libgstisomp4.so` | `qtdemux`, `mp4mux` (MP4, MOV, M4V, 3GP) |
| `libgstmatroska.so` | `matroskademux` (MKV, WebM) |
| `libgstogg.so` | `oggdemux` (OGG, OGV) |
| `libgstavi.so` | `avidemux` (AVI) |
| `libgstaudioparsers.so` | `aacparse`, `mpegaudioparse`, `flacparse`… |
| `libgsttheora.so`, `libgstvorbis.so`, `libgstopus.so` | decodificadores Ogg |
| `libgstwavparse.so` | `wavparse` |
| `libgstautodetect.so` | `autoaudiosink`, `autovideosink` |

Los decodificadores (H.264, VP8, VP9, AAC, MP3…) los aportan el sistema
(`gst-libav`, `gst-plugins-bad`, `gst-plugins-ugly`) o WebKitGTK. Si el sistema
tiene una versión de GStreamer incompatible, estos plugins pueden no cargarse:
en ese caso instala `gst-plugins-good` y `gst-plugins-base` con tu gestor de
paquetes.

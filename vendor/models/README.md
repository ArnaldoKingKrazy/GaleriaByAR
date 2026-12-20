# Modelos de rostros

Modelos ONNX usados por la sección **Rostros** (inferencia local con `tract`,
sin enviar nada fuera del equipo):

| Archivo | Uso | Origen | Licencia |
| --- | --- | --- | --- |
| `yunet.onnx` | Detección de caras y 5 puntos de referencia | [OpenCV Zoo · face_detection_yunet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) (`face_detection_yunet_2023mar.onnx`) | MIT |
| `sface.onnx` | Vector de reconocimiento facial de 128 dimensiones | [OpenCV Zoo · face_recognition_sface](https://github.com/opencv/opencv_zoo/tree/main/models/face_recognition_sface) (`face_recognition_sface_2021dec.onnx`) | Apache-2.0 |

YuNet: W. Wu et al., *YuNet: A Tiny Millisecond-level Face Detector*.
SFace: Y. Zhong et al., *SFace: Sigmoid-Constrained Hypersphere Loss for Robust Face Recognition*.

El modelo incluye su propia normalización interna: la entrada de SFace son
píxeles RGB tal cual (0-255) redimensionados a 112×112 tras alinear la cara
con la plantilla de 5 puntos de ArcFace. La entrada de YuNet es 640×640 en BGR
(0-255).

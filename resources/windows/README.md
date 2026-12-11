# Recursos de Windows

- `AppIcon.ico`: el icono del `.exe` (lo incrusta `build.rs`). Lo genera `scripts/make-icon.sh` con las capas de Kebi, la mascota (`resources/brand/kebi`).
- `selfie_segmentation_landscape.onnx`: el modelo que recorta a la persona para quitar el fondo de la cámara
  (`crates/platform-windows/src/segment.rs`).

## Modelo de segmentación de personas

Es **MediaPipe Selfie Segmentation**, versión apaisada, de Google (licencia Apache 2.0), en la conversión a ONNX que
publica onnx-community: <https://huggingface.co/onnx-community/mediapipe_selfie_segmentation_landscape>
(`onnx/model.onnx`). El original está en <https://github.com/google-ai-edge/mediapipe>
(`mediapipe/modules/selfie_segmentation/`).

- Entrada `pixel_values`: `[lote, 3, 144, 256]`, RGB en 0..1 sin normalizar.
- Salida `alphas`: `[lote, 1, 144, 256]`, probabilidad de persona en 0..1.
- SHA-256: `7a0adcfdb1715d3b0ff0f61486d8a181c33f4a208343a5abfccbc6540e872d24` (462 338 bytes), sin modificar.

El archivo declara la versión 10 del formato ONNX, y el Windows ML que trae Windows 11 sólo acepta hasta la 9. La 10
sólo añade tipos de 4 bits que el modelo no usa, así que al cargarlo se declara la 9 (`model_bytes` en `segment.rs`).
Necesita opset 14 (por `HardSwish`): con un Windows ML más antiguo no carga y la cámara se ve entera.

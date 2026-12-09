//! Texto con DirectWrite, dibujado con Direct2D sobre un mapa de bits en
//! memoria (BGRA con alfa premultiplicado, el formato de las fuentes).

use std::sync::OnceLock;
use windows_numerics::Vector2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{BOOL, HSTRING, w};

/// Tipo de letra, por su aspecto: cada uno se resuelve a una fuente instalada.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    System,
    Rounded,
    Serif,
    Mono,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// Tamaño de letra en píxeles.
    pub size: f32,
    pub rgb: u32,
    pub family: Family,
    /// Peso tipográfico (400 normal, 700 negrita).
    pub weight: u16,
    /// Cifras de ancho fijo (el texto no baila al cambiar los números).
    pub tabular: bool,
}

/// Caja redondeada detrás del texto.
#[derive(Clone, Debug, PartialEq)]
pub struct Background {
    pub rgb: u32,
    pub opacity: f32,
    pub radius: f32,
    pub padding: f32,
}

/// Imagen BGRA de 8 bits con alfa premultiplicado, filas seguidas sin relleno.
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

struct Factories {
    write: IDWriteFactory,
    draw: ID2D1Factory,
    images: IWICImagingFactory,
    fonts: Option<IDWriteFontCollection>,
}

// SAFETY: las tres fábricas se crean en modo multihilo (DirectWrite
// compartida, Direct2D `MULTI_THREADED`, WIC de hilo libre).
unsafe impl Send for Factories {}
// SAFETY: ver `Send`.
unsafe impl Sync for Factories {}

fn factories() -> Option<&'static Factories> {
    static SHARED: OnceLock<Option<Factories>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            crate::mf::startup();
            // SAFETY: crea objetos COM del sistema; los punteros de salida apuntan a locales.
            let created: windows::core::Result<Factories> = (|| unsafe {
                let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
                let draw: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)?;
                let images: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
                let mut fonts = None;
                let _ = write.GetSystemFontCollection(&mut fonts, false);
                Ok(Factories { write, draw, images, fonts })
            })();
            created.map_err(|e| log::error!("No se pudo preparar DirectWrite: {e}")).ok()
        })
        .as_ref()
}

fn color(rgb: u32, alpha: f32) -> D2D1_COLOR_F {
    let channel = |shift: u32| ((rgb >> shift) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: channel(16), g: channel(8), b: channel(0), a: alpha }
}

impl Factories {
    /// La primera fuente instalada de las que sirven para `family`.
    fn family_name(&self, family: Family) -> HSTRING {
        let candidates: &[&str] = match family {
            Family::System => &["Segoe UI Variable Display", "Segoe UI"],
            Family::Rounded => &["Arial Rounded MT Bold", "Segoe UI Variable Display", "Segoe UI"],
            Family::Serif => &["Georgia", "Cambria", "Times New Roman"],
            Family::Mono => &["Cascadia Mono", "Consolas", "Courier New"],
        };
        let installed = |name: &&&str| {
            let Some(fonts) = &self.fonts else { return false };
            let (mut index, mut exists) = (0u32, BOOL(0));
            // SAFETY: punteros a locales; el nombre vive durante la llamada.
            unsafe { fonts.FindFamilyName(&HSTRING::from(**name), &mut index, &mut exists) }.is_ok() && exists.as_bool()
        };
        HSTRING::from(*candidates.iter().find(installed).unwrap_or(&"Segoe UI"))
    }

    unsafe fn layout(&self, text: &str, style: &Style) -> windows::core::Result<(IDWriteTextLayout, f32, f32)> {
        let size = style.size.clamp(4.0, 2000.0);
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: las cadenas y estructuras viven durante cada llamada.
        unsafe {
            let format = self.write.CreateTextFormat(
                &self.family_name(style.family),
                None,
                DWRITE_FONT_WEIGHT(i32::from(style.weight.clamp(100, 950))),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!(""),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let layout = self.write.CreateTextLayout(&wide, &format, 16384.0, 16384.0)?;
            if style.tabular {
                let typography = self.write.CreateTypography()?;
                typography.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, parameter: 1 })?;
                layout.SetTypography(&typography, DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 })?;
            }
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok((layout, metrics.widthIncludingTrailingWhitespace.ceil(), metrics.height.ceil()))
        }
    }

    unsafe fn render(&self, text: &str, style: &Style, background: Option<&Background>) -> windows::core::Result<Bitmap> {
        // SAFETY: objetos COM de este bloque; el mapa de bits se lee sólo
        // mientras está bloqueado y dentro del tamaño que declara.
        unsafe {
            let (layout, text_width, text_height) = self.layout(text, style)?;
            let padding = background.map_or(0.0, |b| b.padding.clamp(0.0, 1000.0).round());
            let (width, height) = (text_width + padding * 2.0, text_height + padding * 2.0);
            if width < 1.0 || height < 1.0 || width > 16384.0 || height > 16384.0 {
                return Err(windows::core::Error::empty());
            }
            let (w, h) = (width as u32, height as u32);
            let bitmap = self.images.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let target = self.draw.CreateWicBitmapRenderTarget(&bitmap, &properties)?;
            target.BeginDraw();
            target.Clear(Some(&color(0, 0.0)));
            // Sobre fondo transparente no hay subpíxeles que valgan: escala de grises.
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            if let Some(background) = background {
                let radius = background.radius.max(0.0).min(width.min(height) / 2.0);
                let brush = target.CreateSolidColorBrush(&color(background.rgb, background.opacity.clamp(0.0, 1.0)), None)?;
                let shape = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: 0.0, top: 0.0, right: width, bottom: height },
                    radiusX: radius,
                    radiusY: radius,
                };
                target.FillRoundedRectangle(&shape, &brush);
            }
            let brush = target.CreateSolidColorBrush(&color(style.rgb, 1.0), None)?;
            target.DrawTextLayout(Vector2 { X: padding, Y: padding }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            target.EndDraw(None, None)?;

            let area = WICRect { X: 0, Y: 0, Width: w as i32, Height: h as i32 };
            let lock = bitmap.Lock(&area, WICBitmapLockRead.0 as u32)?;
            let stride = lock.GetStride()? as usize;
            let (mut len, mut data) = (0u32, std::ptr::null_mut());
            lock.GetDataPointer(&mut len, &mut data)?;
            let row = w as usize * 4;
            if data.is_null() || stride < row || (len as usize) < stride * (h as usize - 1) + row {
                return Err(windows::core::Error::empty());
            }
            let mut bgra = vec![0u8; row * h as usize];
            for (y, line) in bgra.chunks_exact_mut(row).enumerate() {
                std::ptr::copy_nonoverlapping(data.add(y * stride), line.as_mut_ptr(), row);
            }
            Ok(Bitmap { width: w, height: h, bgra })
        }
    }
}

/// Tamaño en píxeles que ocupa `text` (sin fondo).
pub fn measure(text: &str, style: &Style) -> Option<(f32, f32)> {
    if text.is_empty() {
        return None;
    }
    // SAFETY: `layout` sólo usa objetos de las fábricas compartidas.
    let (_, width, height) = unsafe { factories()?.layout(text, style) }.ok()?;
    Some((width, height))
}

/// Dibuja `text` (con su caja de fondo, si se pide) en una imagen de su tamaño.
pub fn render(text: &str, style: &Style, background: Option<&Background>) -> Option<Bitmap> {
    if text.is_empty() {
        return None;
    }
    // SAFETY: `render` sólo usa objetos de las fábricas compartidas.
    unsafe { factories()?.render(text, style, background) }
        .map_err(|e| log::warn!("No se pudo dibujar el texto: {e}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(size: f32) -> Style {
        Style { size, rgb: 0xFF8000, family: Family::System, weight: 700, tabular: true }
    }

    #[test]
    fn renders_text_with_its_color_and_background() {
        let plain = render("Hola 12:34", &style(48.0), None).unwrap();
        assert_eq!(plain.bgra.len(), (plain.width * plain.height * 4) as usize);
        assert_eq!(measure("Hola 12:34", &style(48.0)), Some((plain.width as f32, plain.height as f32)));
        // Hay píxeles opacos del color pedido (B, G, R) y la esquina es transparente.
        assert!(plain.bgra.chunks_exact(4).any(|p| p == [0, 128, 255, 255]));
        assert_eq!(&plain.bgra[..4], &[0, 0, 0, 0]);

        let background = Background { rgb: 0x000000, opacity: 0.5, radius: 12.0, padding: 20.0 };
        let boxed = render("Hola 12:34", &style(48.0), Some(&background)).unwrap();
        assert_eq!((boxed.width, boxed.height), (plain.width + 40, plain.height + 40));
        // El centro del borde superior es fondo al 50 %; la esquina redondeada, transparente.
        let top = (boxed.width as usize / 2) * 4;
        assert!((126..=129).contains(&boxed.bgra[top + 3]), "alfa {}", boxed.bgra[top + 3]);
        assert_eq!(boxed.bgra[3], 0);
    }

    #[test]
    fn tabular_digits_keep_the_width_and_size_scales() {
        let narrow = measure("11:11", &style(60.0)).unwrap();
        let wide = measure("00:00", &style(60.0)).unwrap();
        assert_eq!(narrow, wide);
        let big = measure("00:00", &style(120.0)).unwrap();
        assert!(big.0 > wide.0 * 1.8 && big.1 > wide.1 * 1.8);
        for family in [Family::Rounded, Family::Serif, Family::Mono] {
            assert!(render("09:59", &Style { family, ..style(40.0) }, None).is_some(), "{family:?}");
        }
    }
}

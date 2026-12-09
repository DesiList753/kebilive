//! Texto con DirectWrite, dibujado con Direct2D sobre un mapa de bits en
//! memoria (BGRA con alfa premultiplicado, el formato de las fuentes).

use std::sync::OnceLock;
use windows_numerics::{Matrix3x2, Vector2};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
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


// ---------- Tarjetas: cajas, imágenes y textos en una sola imagen ----------

/// Texto de una línea ya medido, listo para ponerlo en una tarjeta.
#[derive(Clone, Debug)]
pub struct Line {
    text: String,
    style: Style,
    pub width: f32,
    pub height: f32,
}

/// Mide `text` en una línea. `None` si está vacío o no se puede medir.
pub fn line(text: &str, style: &Style) -> Option<Line> {
    let (width, height) = measure(text, style)?;
    Some(Line { text: text.to_string(), style: style.clone(), width, height })
}

/// Imagen ya descodificada (BGRA premultiplicado, filas seguidas) que se pinta
/// a su tamaño: quien la pone en una tarjeta la trae ya escalada.
#[derive(Clone, Debug)]
pub struct Image {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

impl Image {
    pub fn from_bgra(width: u32, height: u32, bgra: Vec<u8>) -> Option<Self> {
        let fits = width > 0 && height > 0 && width <= 16384 && height <= 16384;
        (fits && bgra.len() == width as usize * height as usize * 4).then_some(Self { width, height, bgra })
    }
}

/// Rectángulo redondeado relleno de un color. `rect`: x, y, ancho y alto, con
/// el origen arriba a la izquierda.
#[derive(Clone, Debug)]
pub struct Fill {
    pub rect: [f32; 4],
    pub rgb: u32,
    pub alpha: f32,
    pub radius: f32,
}

/// Imagen con su esquina superior izquierda y el radio con que se recorta.
#[derive(Clone, Debug)]
pub struct Picture {
    pub image: Image,
    pub at: (f32, f32),
    pub radius: f32,
}

/// Imagen hecha de rectángulos redondeados (el primero, el fondo), imágenes y
/// textos encima.
#[derive(Clone, Debug, Default)]
pub struct Card {
    pub size: (f32, f32),
    /// Se pintan en orden, antes que las imágenes y los textos.
    pub fills: Vec<Fill>,
    pub images: Vec<Picture>,
    /// Cada texto con la esquina superior izquierda de su caja.
    pub texts: Vec<(Line, (f32, f32))>,
    /// Desenfoque de la sombra de imágenes y textos (0 = sin sombra).
    pub shadow: f32,
}

type Target = ID2D1RenderTarget;

impl Factories {
    /// Imagen de `w`×`h`, transparente, con lo que pinte `draw`.
    unsafe fn paint(&self, w: u32, h: u32, draw: impl FnOnce(&Target) -> windows::core::Result<()>) -> windows::core::Result<Bitmap> {
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err(windows::core::Error::empty());
        }
        // SAFETY: objetos COM de este bloque; el mapa de bits se lee sólo
        // mientras está bloqueado y dentro del tamaño que declara.
        unsafe {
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
            let drawn = draw(&target);
            target.EndDraw(None, None)?;
            drawn?;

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

    unsafe fn fill(&self, target: &Target, fill: &Fill) -> windows::core::Result<()> {
        let [x, y, w, h] = fill.rect;
        let radius = fill.radius.clamp(0.0, (w.min(h) / 2.0).max(0.0));
        // SAFETY: las estructuras viven durante cada llamada.
        unsafe {
            let brush = target.CreateSolidColorBrush(&color(fill.rgb, fill.alpha.clamp(0.0, 1.0)), None)?;
            let rect = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }, &brush);
        }
        Ok(())
    }

    unsafe fn picture(&self, target: &Target, picture: &Picture) -> windows::core::Result<()> {
        let image = &picture.image;
        let (x, y) = picture.at;
        let (w, h) = (image.width as f32, image.height as f32);
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        // SAFETY: `bgra` mide `width`×`height`×4 (lo garantiza `Image::from_bgra`)
        // y Direct2D lo copia durante la llamada.
        unsafe {
            let size = D2D_SIZE_U { width: image.width, height: image.height };
            let bitmap = target.CreateBitmap(size, Some(image.bgra.as_ptr().cast()), image.width * 4, &properties)?;
            let rect = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
            if picture.radius > 0.0 {
                let brush = target.CreateBitmapBrush(&bitmap, None, None)?;
                brush.SetTransform(&Matrix3x2::translation(x, y));
                let radius = picture.radius.min(w.min(h) / 2.0);
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }, &brush);
            } else {
                target.DrawBitmap(&bitmap, Some(&rect), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
        }
        Ok(())
    }

    unsafe fn text(&self, target: &Target, line: &Line, at: (f32, f32)) -> windows::core::Result<()> {
        // SAFETY: objetos COM de este bloque.
        unsafe {
            let (layout, _, _) = self.layout(&line.text, &line.style)?;
            let brush = target.CreateSolidColorBrush(&color(line.style.rgb, 1.0), None)?;
            target.DrawTextLayout(Vector2 { X: at.0, Y: at.1 }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
        Ok(())
    }

    unsafe fn card(&self, card: &Card) -> windows::core::Result<Bitmap> {
        let (w, h) = (card.size.0.ceil(), card.size.1.ceil());
        if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 {
            return Err(windows::core::Error::empty());
        }
        let (w, h) = (w as u32, h as u32);
        // SAFETY: cada paso sólo usa objetos de las fábricas compartidas y el
        // destino que recibe.
        let fills = |target: &Target| card.fills.iter().try_for_each(|fill| unsafe { self.fill(target, fill) });
        let content = |target: &Target| {
            // SAFETY: ver `fills`.
            card.images.iter().try_for_each(|picture| unsafe { self.picture(target, picture) })?;
            // SAFETY: ver `fills`.
            card.texts.iter().try_for_each(|(line, at)| unsafe { self.text(target, line, *at) })
        };
        // SAFETY: `paint` sólo usa objetos de las fábricas compartidas.
        unsafe {
            if card.shadow <= 0.0 {
                return self.paint(w, h, |target| fills(target).and_then(|()| content(target)));
            }
            // Con sombra: el contenido aparte, para sacarla de su silueta.
            let mut below = self.paint(w, h, fills)?;
            let above = self.paint(w, h, content)?;
            let shadow = shadow_of(&above, card.shadow);
            for ((out, shade), top) in below.bgra.chunks_exact_mut(4).zip(&shadow).zip(above.bgra.chunks_exact(4)) {
                over(out, [0, 0, 0, *shade]);
                over(out, [top[0], top[1], top[2], top[3]]);
            }
            Ok(below)
        }
    }
}

/// Pone `src` (premultiplicado) encima de `dst`.
fn over(dst: &mut [u8], src: [u8; 4]) {
    let keep = 255 - u32::from(src[3]);
    for (d, s) in dst.iter_mut().zip(src) {
        *d = (u32::from(s) + (u32::from(*d) * keep + 127) / 255).min(255) as u8;
    }
}

/// Alfa de la sombra de `image`: su silueta desenfocada `blur` píxeles, un
/// poco más abajo y casi negra.
fn shadow_of(image: &Bitmap, blur: f32) -> Vec<u8> {
    let (w, h) = (image.width as usize, image.height as usize);
    let mut alpha: Vec<u8> = image.bgra.chunks_exact(4).map(|p| p[3]).collect();
    let radius = ((blur * 0.5).round() as usize).clamp(1, 64);
    let mut scratch = vec![0u8; alpha.len()];
    // Tres pasadas de media en cada eje se parecen mucho a un desenfoque gaussiano.
    for _ in 0..3 {
        box_blur(&alpha, &mut scratch, w, h, radius, false);
        box_blur(&scratch, &mut alpha, w, h, radius, true);
    }
    let down = (blur * 0.25).round() as usize;
    let mut shadow = vec![0u8; alpha.len()];
    for y in down..h {
        for x in 0..w {
            shadow[y * w + x] = (u32::from(alpha[(y - down) * w + x]) * 9 / 10) as u8;
        }
    }
    shadow
}

/// Media de los `2·radius + 1` vecinos de cada punto, a lo ancho o a lo alto.
fn box_blur(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: usize, vertical: bool) {
    let (lines, len, step, stride) = if vertical { (w, h, w, 1) } else { (h, w, 1, w) };
    let window = (radius * 2 + 1) as u32;
    for line in 0..lines {
        let at = |i: usize| line * stride + i * step;
        let mut sum: u32 = (0..=radius.min(len.saturating_sub(1))).map(|i| u32::from(src[at(i)])).sum();
        for i in 0..len {
            dst[at(i)] = (sum / window) as u8;
            if i + radius + 1 < len {
                sum += u32::from(src[at(i + radius + 1)]);
            }
            if i >= radius {
                sum -= u32::from(src[at(i - radius)]);
            }
        }
    }
}

/// Dibuja `card` en una imagen de su tamaño.
pub fn draw_card(card: &Card) -> Option<Bitmap> {
    // SAFETY: `card` sólo usa objetos de las fábricas compartidas.
    unsafe { factories()?.card(card) }.map_err(|e| log::warn!("No se pudo dibujar la tarjeta: {e}")).ok()
}

#[cfg(test)]
mod card_tests {
    use super::*;

    #[test]
    fn draws_fills_pictures_texts_and_shadow() {
        let style = Style { size: 32.0, rgb: 0xFFFFFF, family: Family::System, weight: 500, tabular: false };
        let hello = line("Hola 👋", &style).unwrap();
        // Una imagen roja opaca de 20×20, recortada en círculo.
        let red = Image::from_bgra(20, 20, [0u8, 0, 255, 255].repeat(400)).unwrap();
        let mut card = Card {
            size: (hello.width + 60.0, 80.0),
            fills: vec![Fill { rect: [0.0, 0.0, hello.width + 60.0, 80.0], rgb: 0x101116, alpha: 1.0, radius: 12.0 }],
            images: vec![Picture { image: red, at: (10.0, 30.0), radius: 10.0 }],
            texts: vec![(hello, (40.0, 20.0))],
            shadow: 0.0,
        };
        let plain = draw_card(&card).unwrap();
        let pixel = |b: &Bitmap, x: u32, y: u32| {
            let i = ((y * b.width + x) * 4) as usize;
            [b.bgra[i], b.bgra[i + 1], b.bgra[i + 2], b.bgra[i + 3]]
        };
        assert_eq!(pixel(&plain, 0, 0)[3], 0, "esquina redondeada");
        assert_eq!(pixel(&plain, 5, 40), [0x16, 0x11, 0x10, 255], "fondo");
        assert_eq!(pixel(&plain, 20, 40), [0, 0, 255, 255], "centro de la imagen");
        assert_eq!(pixel(&plain, 10, 30), [0x16, 0x11, 0x10, 255], "la esquina de la imagen se recorta");
        assert!(plain.bgra.chunks_exact(4).any(|p| p == [255, 255, 255, 255]), "texto blanco");

        // Sin fondo y con sombra: alrededor del texto queda negro translúcido.
        card.fills.clear();
        card.shadow = 8.0;
        let shaded = draw_card(&card).unwrap();
        assert!(shaded.bgra.chunks_exact(4).any(|p| p[0] == 0 && p[2] == 0 && (40..230).contains(&p[3])));
    }

    #[test]
    fn box_blur_keeps_flat_areas_and_spreads_edges() {
        let (w, h) = (9, 3);
        let mut src = vec![0u8; w * h];
        src[w + 4] = 90;
        let mut dst = vec![0u8; w * h];
        box_blur(&src, &mut dst, w, h, 1, false);
        assert_eq!(&dst[w + 3..w + 6], &[30, 30, 30]);
        assert_eq!(dst[w + 2], 0);
        let mut down = vec![0u8; w * h];
        box_blur(&dst, &mut down, w, h, 1, true);
        assert_eq!((down[4], down[w + 4], down[2 * w + 4]), (10, 10, 10));
    }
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

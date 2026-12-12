//! Imagen de una ventana pidiéndole a Windows que la dibuje en memoria
//! (`PrintWindow`), en vez de con la captura de gráficos del sistema.
//!
//! Windows 10 marca con un borde amarillo lo que captura la aplicación y no
//! deja quitarlo; copiar la ventana no lo pone. A cambio pasa por la CPU (va
//! más despacio) y no da imagen con juegos a pantalla completa exclusiva. Se
//! entrega sólo el contenido de la ventana, sin barra de título ni bordes.

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetClientRect, GetCursorInfo, GetIconInfo, GetWindowRect, HICON,
    ICONINFO, IsIconic, PW_RENDERFULLCONTENT,
};

/// Zona de la ventana que ocupa su contenido: origen y tamaño dentro de la
/// imagen de la ventana entera (de `window` píxeles). `None` si no queda nada.
pub(crate) fn client_area(window: (i32, i32), offset: (i32, i32), client: (i32, i32)) -> Option<(usize, usize, usize, usize)> {
    let (x, y) = (offset.0.max(0), offset.1.max(0));
    let width = client.0.min(window.0 - x);
    let height = client.1.min(window.1 - y);
    (width > 0 && height > 0).then_some((x as usize, y as usize, width as usize, height as usize))
}

/// Copia a `out` la zona `area` de una imagen BGRA de `stride` bytes por
/// fila, con la transparencia a tope: GDI no la escribe.
pub(crate) fn copy_opaque(image: &[u8], stride: usize, area: (usize, usize, usize, usize), out: &mut Vec<u8>) {
    let (x, y, width, height) = area;
    out.clear();
    out.reserve(width * height * 4);
    for row in 0..height {
        let start = (y + row) * stride + x * 4;
        out.extend_from_slice(&image[start..start + width * 4]);
    }
    out.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);
}

/// Lienzo de GDI en memoria donde Windows dibuja la ventana.
pub(crate) struct Copier {
    window: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    /// Lo que tenía seleccionado `dc` antes del lienzo.
    previous: HGDIOBJ,
    bits: *mut u8,
    size: (i32, i32),
    pixels: Vec<u8>,
}

impl Copier {
    pub(crate) fn new(window: HWND) -> Self {
        Self {
            window,
            dc: HDC::default(),
            bitmap: HBITMAP::default(),
            previous: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            size: (0, 0),
            pixels: Vec::new(),
        }
    }

    /// Suelta el lienzo actual.
    fn release(&mut self) {
        // SAFETY: los objetos son de este valor y no se usan después.
        unsafe {
            if !self.dc.is_invalid() {
                SelectObject(self.dc, self.previous);
                let _ = DeleteDC(self.dc);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
        }
        (self.dc, self.bitmap, self.bits, self.size) = (HDC::default(), HBITMAP::default(), std::ptr::null_mut(), (0, 0));
    }

    /// Lienzo de `size` píxeles, de 32 bits y con las filas de arriba abajo.
    fn resize(&mut self, size: (i32, i32)) -> bool {
        if self.size == size && !self.bits.is_null() {
            return true;
        }
        self.release();
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.0,
                biHeight: -size.1,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: `info` describe el lienzo; `bits` recibe su memoria, que
        // vive mientras viva `bitmap`.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return false;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return false;
            };
            self.previous = SelectObject(dc, bitmap.into());
            (self.dc, self.bitmap, self.bits, self.size) = (dc, bitmap, bits.cast(), size);
        }
        !self.bits.is_null()
    }

    /// La imagen actual del contenido de la ventana: ancho, alto y píxeles
    /// BGRA opacos. `None` si está minimizada, no tiene contenido o Windows
    /// no la dibuja.
    pub(crate) fn capture(&mut self, cursor: bool) -> Option<(u32, u32, &[u8])> {
        // SAFETY: los handles pueden no valer ya (las funciones fallan sin
        // más); el lienzo mide `size` y sólo se lee tras `GdiFlush`.
        unsafe {
            if IsIconic(self.window).as_bool() {
                return None;
            }
            let (mut frame, mut client, mut origin) = (RECT::default(), RECT::default(), POINT::default());
            GetWindowRect(self.window, &mut frame).ok()?;
            GetClientRect(self.window, &mut client).ok()?;
            ClientToScreen(self.window, &mut origin).ok().ok()?;
            let size = (frame.right - frame.left, frame.bottom - frame.top);
            let area = client_area(size, (origin.x - frame.left, origin.y - frame.top), (client.right, client.bottom))?;
            if !self.resize(size) {
                return None;
            }
            // Con lo que la ventana pinta con la tarjeta gráfica (navegadores, juegos en ventana).
            if !PrintWindow(self.window, self.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() {
                return None;
            }
            if cursor {
                self.draw_cursor(frame);
            }
            let _ = GdiFlush();
            let stride = size.0 as usize * 4;
            let image = std::slice::from_raw_parts(self.bits, stride * size.1 as usize);
            copy_opaque(image, stride, area, &mut self.pixels);
            Some((area.2 as u32, area.3 as u32, &self.pixels))
        }
    }

    /// Dibuja el puntero del ratón donde esté sobre la ventana.
    unsafe fn draw_cursor(&self, frame: RECT) {
        // SAFETY: estructuras locales con su tamaño; los mapas de bits que
        // devuelve `GetIconInfo` se sueltan aquí.
        unsafe {
            let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut info).is_err() || info.flags.0 & CURSOR_SHOWING.0 == 0 {
                return;
            }
            let icon = HICON(info.hCursor.0);
            let mut shape = ICONINFO::default();
            if GetIconInfo(icon, &mut shape).is_err() {
                return;
            }
            let _ = DeleteObject(shape.hbmMask.into());
            let _ = DeleteObject(shape.hbmColor.into());
            let x = info.ptScreenPos.x - frame.left - shape.xHotspot as i32;
            let y = info.ptScreenPos.y - frame.top - shape.yHotspot as i32;
            let _ = DrawIconEx(self.dc, x, y, icon, 0, 0, 0, None, DI_NORMAL);
        }
    }
}

impl Drop for Copier {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_contents_of_the_window() {
        // Una ventana normal: marco invisible de 8 px y barra de título de 31.
        assert_eq!(client_area((1296, 759), (8, 31), (1280, 720)), Some((8, 31, 1280, 720)));
        // Sin bordes (un cliente de juego): toda la ventana.
        assert_eq!(client_area((1600, 900), (0, 0), (1600, 900)), Some((0, 0, 1600, 900)));
        // Lo que no cabe en la imagen se recorta; sin contenido no hay nada.
        assert_eq!(client_area((100, 50), (8, 31), (200, 200)), Some((8, 31, 92, 19)));
        assert_eq!(client_area((100, 50), (8, 31), (0, 0)), None);
        assert_eq!(client_area((100, 20), (8, 31), (50, 50)), None);
    }

    #[test]
    fn copies_the_area_with_full_alpha() {
        // Imagen de 3×2 con relleno al final de cada fila (stride de 16 bytes).
        let mut image = vec![0u8; 32];
        for (i, pixel) in [(1usize, [1u8, 2, 3, 0]), (2, [4, 5, 6, 9]), (5, [7, 8, 9, 0]), (6, [10, 11, 12, 0])] {
            image[i * 4..i * 4 + 4].copy_from_slice(&pixel);
        }
        let mut out = vec![99; 3];
        copy_opaque(&image, 16, (1, 0, 2, 2), &mut out);
        assert_eq!(out, [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
    }
}

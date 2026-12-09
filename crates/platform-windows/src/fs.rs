//! Sistema de archivos.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::PCWSTR;

/// Bytes libres para el usuario en el volumen de `dir`.
pub fn free_space(dir: &Path) -> Option<u64> {
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    // Un nulo en medio acortaría la ruta a otra carpeta.
    if wide[..wide.len() - 1].contains(&0) {
        return None;
    }
    let mut free = 0u64;
    // SAFETY: `wide` termina en nulo y vive durante la llamada; `free` es un u64 local.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None).ok()? };
    Some(free)
}

#[cfg(test)]
mod tests {
    #[test]
    fn reports_free_space_of_an_existing_folder() {
        assert!(super::free_space(&std::env::temp_dir()).is_some_and(|bytes| bytes > 0));
        assert!(super::free_space(std::path::Path::new(r"Z:\no\existe\midulive")).is_none());
    }
}

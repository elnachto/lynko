use std::fs::File;
use std::io;

pub fn letra_de_unidad(texto: &str) -> Option<char> {
    let limpio = texto.trim_end_matches(['\\', '/']).trim_end_matches(':');
    let mut letras = limpio.chars();
    match (letras.next(), letras.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

#[cfg(windows)]
pub fn unidades() -> Vec<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(raiz: *const u16) -> u32;
    }
    const DISCO_FIJO: u32 = 3;
    let mapa = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| mapa & (1 << i) != 0)
        .filter(|(_, letra)| {
            let raiz = [*letra as u16, b':' as u16, b'\\' as u16, 0];
            unsafe { GetDriveTypeW(raiz.as_ptr()) == DISCO_FIJO }
        })
        .map(|(_, letra)| format!("{letra}:"))
        .collect()
}

#[cfg(not(windows))]
pub fn unidades() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
pub fn abrir(origen: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let ruta = match letra_de_unidad(origen) {
        Some(letra) => format!(r"\\.\{letra}:"),
        None => origen.to_string(),
    };
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x7)
        .open(ruta)
}

#[cfg(not(windows))]
pub fn abrir(origen: &str) -> io::Result<File> {
    File::open(origen)
}

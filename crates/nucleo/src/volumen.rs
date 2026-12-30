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

#[cfg(windows)]
pub(crate) fn controlar(
    volumen: &File,
    codigo: u32,
    entrada: &[u64],
    salida: &mut [u64],
) -> io::Result<usize> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            dispositivo: *mut c_void,
            codigo: u32,
            entrada: *const c_void,
            entrada_largo: u32,
            salida: *mut c_void,
            salida_largo: u32,
            leidos: *mut u32,
            superpuesto: *mut c_void,
        ) -> i32;
    }
    let mut leidos = 0u32;
    let bien = unsafe {
        DeviceIoControl(
            volumen.as_raw_handle() as *mut c_void,
            codigo,
            if entrada.is_empty() {
                std::ptr::null()
            } else {
                entrada.as_ptr() as *const c_void
            },
            std::mem::size_of_val(entrada) as u32,
            salida.as_mut_ptr() as *mut c_void,
            std::mem::size_of_val(salida) as u32,
            &mut leidos,
            std::ptr::null_mut(),
        )
    };
    if bien == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((leidos as usize).min(std::mem::size_of_val(salida)))
}

#[cfg(windows)]
pub(crate) fn espacio_libre(origen: &str) -> Option<u64> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            carpeta: *const u16,
            disponible: *mut u64,
            total: *mut u64,
            libre: *mut u64,
        ) -> i32;
    }
    let raiz = [
        letra_de_unidad(origen)? as u16,
        b':' as u16,
        b'\\' as u16,
        0,
    ];
    let (mut disponible, mut total, mut libre) = (0, 0, 0);
    let bien =
        unsafe { GetDiskFreeSpaceExW(raiz.as_ptr(), &mut disponible, &mut total, &mut libre) };
    (bien != 0).then_some(libre)
}

#[cfg(windows)]
pub(crate) fn registro_vivo(volumen: &File, numero: u64, largo: usize) -> Option<Vec<u8>> {
    const LEER_REGISTRO: u32 = 0x0009_0068;
    let mut salida = vec![0u64; largo / 8 + 2];
    let leidos = controlar(volumen, LEER_REGISTRO, &[numero], &mut salida).ok()?;
    if salida[0] & 0xFFFF_FFFF_FFFF != numero {
        return None;
    }
    let bytes: Vec<u8> = salida.iter().flat_map(|n| n.to_le_bytes()).collect();
    let anunciado = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    let fin = 12 + anunciado;
    if anunciado < 48 || fin > leidos.max(12 + largo) {
        return None;
    }
    bytes.get(12..fin).map(<[u8]>::to_vec)
}

#[cfg(windows)]
pub fn hora_local(segundos: i64) -> i64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn FileTimeToLocalFileTime(utc: *const [u32; 2], local: *mut [u32; 2]) -> i32;
    }
    let marca = ((segundos + 11_644_473_600) * 10_000_000) as u64;
    let utc = [marca as u32, (marca >> 32) as u32];
    let mut local = [0u32; 2];
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } == 0 {
        return segundos;
    }
    let marca = ((local[1] as u64) << 32) | local[0] as u64;
    (marca / 10_000_000) as i64 - 11_644_473_600
}

#[cfg(not(windows))]
pub fn hora_local(segundos: i64) -> i64 {
    segundos
}

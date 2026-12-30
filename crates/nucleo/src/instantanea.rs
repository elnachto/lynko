use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const MARCA: u64 = u64::from_le_bytes(*b"LYNKO001");
const SECCIONES: usize = 14;
const CABECERA: usize = 6 + SECCIONES * 2 + 1;

pub(crate) unsafe trait Plano: Copy + Send + Sync {
    const CERO: Self;
}

unsafe impl Plano for u8 {
    const CERO: u8 = 0;
}
unsafe impl Plano for u16 {
    const CERO: u16 = 0;
}
unsafe impl Plano for u32 {
    const CERO: u32 = 0;
}
unsafe impl Plano for u64 {
    const CERO: u64 = 0;
}
unsafe impl Plano for [u32; 2] {
    const CERO: [u32; 2] = [0; 2];
}
unsafe impl Plano for [u32; 4] {
    const CERO: [u32; 4] = [0; 4];
}

pub(crate) fn como_bytes<T: Plano>(datos: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(datos.as_ptr() as *const u8, size_of_val(datos)) }
}

fn como_bytes_mut<T: Plano>(datos: &mut [T]) -> &mut [u8] {
    let largo = size_of_val(datos);
    unsafe { std::slice::from_raw_parts_mut(datos.as_mut_ptr() as *mut u8, largo) }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Origen {
    pub diario: u64,
    pub posicion: i64,
    pub escaneo: i64,
}

struct Seccion {
    inicio: u64,
    bytes: u64,
    suma: u64,
}

pub(crate) struct Lectura {
    ruta: std::path::PathBuf,
    secciones: Vec<Seccion>,
    pub origen: Origen,
    pub extra: u64,
}

fn error(texto: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, texto.to_string())
}

fn sumar(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut lineas = [1u64, 2, 3, 4];
    let mut grupos = bytes.chunks_exact(32);
    for grupo in &mut grupos {
        for (linea, palabra) in lineas.iter_mut().zip(grupo.chunks_exact(8)) {
            let valor = u64::from_le_bytes(palabra.try_into().unwrap());
            *linea = (*linea ^ valor).wrapping_mul(K).rotate_left(29);
        }
    }
    let mut suma = bytes.len() as u64;
    for linea in lineas {
        suma = (suma ^ linea).wrapping_mul(K).rotate_left(31);
    }
    for &b in grupos.remainder() {
        suma = (suma ^ b as u64).wrapping_mul(K).rotate_left(31);
    }
    suma
}

pub(crate) fn escribir(
    ruta: &Path,
    origen: Origen,
    extra: u64,
    secciones: [&[u8]; SECCIONES],
) -> io::Result<()> {
    let mut cabecera = vec![
        MARCA,
        origen.diario,
        origen.posicion as u64,
        origen.escaneo as u64,
        extra,
        SECCIONES as u64,
    ];
    for seccion in secciones {
        cabecera.push(seccion.len() as u64);
        cabecera.push(sumar(seccion));
    }
    cabecera.push(sumar(como_bytes(&cabecera)));

    let provisional = ruta.with_extension("nuevo");
    let resultado = (|| {
        let mut archivo = File::create(&provisional)?;
        archivo.write_all(como_bytes(&cabecera))?;
        for seccion in secciones {
            archivo.write_all(seccion)?;
        }
        archivo.sync_all()?;
        drop(archivo);
        fs::rename(&provisional, ruta)
    })();
    if resultado.is_err() {
        let _ = fs::remove_file(&provisional);
    }
    resultado
}

pub(crate) fn abrir(ruta: &Path) -> io::Result<Lectura> {
    let mut archivo = File::open(ruta)?;
    let mut cabecera = vec![0u64; CABECERA];
    archivo.read_exact(como_bytes_mut(&mut cabecera))?;
    let (datos, suma) = cabecera.split_at(CABECERA - 1);
    if datos[0] != MARCA || datos[5] != SECCIONES as u64 || suma[0] != sumar(como_bytes(datos)) {
        return Err(error("índice guardado no válido"));
    }
    let mut inicio = (CABECERA * 8) as u64;
    let mut secciones = Vec::new();
    for par in datos[6..].chunks_exact(2) {
        secciones.push(Seccion {
            inicio,
            bytes: par[0],
            suma: par[1],
        });
        inicio = inicio
            .checked_add(par[0])
            .ok_or_else(|| error("índice guardado no válido"))?;
    }
    if archivo.metadata()?.len() != inicio {
        return Err(error("índice guardado incompleto"));
    }
    Ok(Lectura {
        ruta: ruta.to_path_buf(),
        secciones,
        origen: Origen {
            diario: datos[1],
            posicion: datos[2] as i64,
            escaneo: datos[3] as i64,
        },
        extra: datos[4],
    })
}

impl Lectura {
    pub fn seccion<T: Plano>(&self, i: usize, holgura: bool) -> io::Result<Vec<T>> {
        let seccion = &self.secciones[i];
        let bytes = seccion.bytes as usize;
        if !bytes.is_multiple_of(size_of::<T>()) {
            return Err(error("índice guardado no válido"));
        }
        let largo = bytes / size_of::<T>();
        let sobra = if holgura { largo / 64 + 1024 } else { 0 };
        let mut datos = Vec::with_capacity(largo + sobra);
        datos.resize(largo, T::CERO);
        let mut archivo = File::open(&self.ruta)?;
        archivo.seek(SeekFrom::Start(seccion.inicio))?;
        archivo.read_exact(como_bytes_mut(&mut datos))?;
        if sumar(como_bytes(&datos)) != seccion.suma {
            return Err(error("índice guardado dañado"));
        }
        Ok(datos)
    }
}

pub const RENOMBRE_ANTES: u32 = 0x1000;
pub const RENOMBRE_DESPUES: u32 = 0x2000;
pub const CREADO: u32 = 0x100;
pub const BORRADO: u32 = 0x200;

pub const MAXIMO: u64 = 256 * 1024 * 1024;

const CARPETA: u32 = 0x10;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ajuste {
    Activado,
    Ampliado,
}

#[derive(Clone, Debug)]
pub struct Evento {
    pub registro: u32,
    pub secuencia: u16,
    pub padre: u32,
    pub padre_secuencia: u16,
    pub fecha: i64,
    pub motivo: u32,
    pub carpeta: bool,
    pub nombre: String,
}

pub fn interpretar(bytes: &[u8], eventos: &mut Vec<Evento>) {
    let mut p = 0;
    while let Some(cabecera) = bytes.get(p..p + 60) {
        let u16_en = |i: usize| u16::from_le_bytes([cabecera[i], cabecera[i + 1]]);
        let u32_en = |i: usize| u32::from_le_bytes(cabecera[i..i + 4].try_into().unwrap());
        let u64_en = |i: usize| u64::from_le_bytes(cabecera[i..i + 8].try_into().unwrap());
        let largo = u32_en(0) as usize;
        if largo < 60 {
            return;
        }
        let Some(registro) = bytes.get(p..p + largo) else {
            return;
        };
        p += largo;
        if u16_en(4) != 2 {
            continue;
        }
        let inicio = u16_en(58) as usize;
        let Some(nombre) = registro.get(inicio..inicio + u16_en(56) as usize) else {
            continue;
        };
        let numero = |referencia: u64| u32::try_from(referencia & 0xFFFF_FFFF_FFFF).ok();
        let (Some(propio), Some(padre)) = (numero(u64_en(8)), numero(u64_en(16))) else {
            continue;
        };
        eventos.push(Evento {
            registro: propio,
            secuencia: (u64_en(8) >> 48) as u16,
            padre,
            padre_secuencia: (u64_en(16) >> 48) as u16,
            fecha: u64_en(32) as i64,
            motivo: u32_en(40),
            carpeta: u32_en(52) & CARPETA != 0,
            nombre: char::decode_utf16(
                nombre
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]])),
            )
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect(),
        });
    }
}

#[cfg(windows)]
pub use en_vivo::Diario;

#[cfg(windows)]
mod en_vivo {
    use super::{interpretar, Ajuste, Evento, MAXIMO};
    use crate::volumen::{abrir, controlar, espacio_libre};
    use std::fs::File;
    use std::io;

    const CONSULTAR: u32 = 0x0009_00F4;
    const LEER: u32 = 0x0009_00BB;
    const CREAR: u32 = 0x0009_00E7;
    const INACTIVO: i32 = 1179;
    const BLOQUE: u64 = 32 * 1024 * 1024;
    const LIBRE_MINIMO: u64 = 2 * 1024 * 1024 * 1024;

    pub struct Diario {
        volumen: File,
        pub id: u64,
        pub primero: i64,
        pub posicion: i64,
        pub ajuste: Option<Ajuste>,
        buffer: Vec<u64>,
    }

    fn consultar(volumen: &File) -> io::Result<[u64; 10]> {
        let mut datos = [0u64; 10];
        if controlar(volumen, CONSULTAR, &[], &mut datos)? < 56 {
            return Err(io::Error::other("respuesta inesperada del diario"));
        }
        Ok(datos)
    }

    impl Diario {
        pub fn abrir(origen: &str, ajustar: bool) -> io::Result<Self> {
            let volumen = abrir(origen)?;
            let mut estado = consultar(&volumen);
            let mut ajuste = None;
            let falta = match &estado {
                Ok(datos) if datos[5] < MAXIMO => Some(Ajuste::Ampliado),
                Err(e) if e.raw_os_error() == Some(INACTIVO) => Some(Ajuste::Activado),
                _ => None,
            };
            let cabe = || espacio_libre(origen).is_some_and(|libre| libre >= LIBRE_MINIMO);
            if ajustar && falta.is_some() && cabe() {
                let antes = estado.as_ref().map_or(0, |d| d[5]);
                let creado = controlar(&volumen, CREAR, &[MAXIMO, BLOQUE], &mut []);
                match (creado, consultar(&volumen)) {
                    (Ok(_), Ok(datos)) => {
                        if datos[5] > antes {
                            ajuste = falta;
                        }
                        estado = Ok(datos);
                    }
                    (Err(e), _) if estado.is_err() => estado = Err(e),
                    _ => {}
                }
            }
            let datos = estado?;
            Ok(Diario {
                volumen,
                id: datos[0],
                primero: datos[1] as i64,
                posicion: datos[2] as i64,
                ajuste,
                buffer: vec![0; 32 * 1024],
            })
        }

        pub fn leer(&mut self) -> io::Result<Vec<Evento>> {
            let pedido = [self.posicion as u64, 0xFFFF_FFFF, 0, 0, self.id];
            let leidos = controlar(&self.volumen, LEER, &pedido, &mut self.buffer)?;
            let mut eventos = Vec::new();
            if leidos >= 8 {
                self.posicion = self.buffer[0] as i64;
                let bytes: Vec<u8> = self.buffer[1..leidos.div_ceil(8)]
                    .iter()
                    .flat_map(|n| n.to_le_bytes())
                    .take(leidos - 8)
                    .collect();
                interpretar(&bytes, &mut eventos);
            }
            Ok(eventos)
        }
    }
}

#[cfg(not(windows))]
pub struct Diario {
    pub id: u64,
    pub primero: i64,
    pub posicion: i64,
    pub ajuste: Option<Ajuste>,
}

#[cfg(not(windows))]
impl Diario {
    pub fn abrir(_origen: &str, _ajustar: bool) -> std::io::Result<Self> {
        Err(std::io::Error::other("solo disponible en Windows"))
    }

    pub fn leer(&mut self) -> std::io::Result<Vec<Evento>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn registro(nombre: &str, motivo: u32) -> Vec<u8> {
        let letras: Vec<u8> = nombre.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let largo = (60 + letras.len()).next_multiple_of(8);
        let mut r = vec![0u8; largo];
        r[0..4].copy_from_slice(&(largo as u32).to_le_bytes());
        r[4] = 2;
        r[8..16].copy_from_slice(&((7u64 << 48) | 1234).to_le_bytes());
        r[16..24].copy_from_slice(&((3u64 << 48) | 99).to_le_bytes());
        r[32..40].copy_from_slice(&777u64.to_le_bytes());
        r[40..44].copy_from_slice(&motivo.to_le_bytes());
        r[52] = 0x10;
        r[56..58].copy_from_slice(&(letras.len() as u16).to_le_bytes());
        r[58] = 60;
        r[60..60 + letras.len()].copy_from_slice(&letras);
        r
    }

    #[test]
    fn interpreta_registros_seguidos_y_cortados() {
        let mut bytes = registro("año nuevo.txt", BORRADO);
        bytes.extend(registro("b", CREADO));
        bytes.extend(&registro("cortado", CREADO)[..30]);
        let mut eventos = Vec::new();
        interpretar(&bytes, &mut eventos);
        assert_eq!(eventos.len(), 2);
        let e = &eventos[0];
        assert_eq!((e.registro, e.secuencia), (1234, 7));
        assert_eq!((e.padre, e.padre_secuencia), (99, 3));
        assert_eq!((e.nombre.as_str(), e.fecha), ("año nuevo.txt", 777));
        assert!(e.carpeta && e.motivo == BORRADO);
        assert_eq!(eventos[1].nombre, "b");
    }
}

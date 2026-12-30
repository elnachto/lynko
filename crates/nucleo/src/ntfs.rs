use crate::texto::{codificar, decodificar, plegar};
use rayon::prelude::*;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::mpsc::sync_channel;

const BLOQUE: usize = 8 * 1024 * 1024;
const PORCION: usize = 512 * 1024;
const MASCARA_REFERENCIA: u64 = 0x0000_FFFF_FFFF_FFFF;

const ATR_INFORMACION: u32 = 0x10;
const ATR_LISTA: u32 = 0x20;
const ATR_NOMBRE: u32 = 0x30;
const ATR_DATOS: u32 = 0x80;
const ATR_FIN: u32 = 0xFFFF_FFFF;

pub struct Enlace {
    pub registro: u32,
    pub padre: u32,
    pub detalle: u32,
    pub pliegue: usize,
}

pub struct Datos {
    pub registro: u32,
    pub tamano: u64,
    pub asignado: u64,
}

pub struct Ficha {
    pub registro: u32,
    pub fecha: i64,
    pub carpeta: bool,
    pub secuencia: u16,
}

pub struct Actual {
    pub carpeta: bool,
    pub secuencia: u16,
    pub fecha: i64,
    pub tamano: u64,
    pub asignado: u64,
    pub nombres: Vec<(u32, String)>,
}

#[derive(Default)]
pub struct Lote {
    pub enlaces: Vec<Enlace>,
    pub datos: Vec<Datos>,
    pub fichas: Vec<Ficha>,
    pub detalles: Vec<u8>,
    pub pliegues: Vec<u8>,
    pub danados: usize,
}

impl Lote {
    pub fn agregar_enlace(&mut self, registro: u32, padre: u32, nombre: &str) {
        self.enlaces.push(Enlace {
            registro,
            padre,
            detalle: codificar(nombre, &mut self.detalles),
            pliegue: self.pliegues.len(),
        });
        plegar(nombre, &mut self.pliegues);
        self.pliegues.push(0);
    }

    fn nombre(&self, i: usize) -> String {
        let fin = self
            .enlaces
            .get(i + 1)
            .map_or(self.pliegues.len(), |e| e.pliegue);
        let enlace = &self.enlaces[i];
        decodificar(
            &self.pliegues[enlace.pliegue..fin - 1],
            &self.detalles,
            enlace.detalle,
        )
    }
}

struct Tramo {
    inicio: Option<u64>,
    clusters: u64,
}

pub struct Volumen<R> {
    lector: R,
    cluster: u64,
    registro: usize,
    tramos: Vec<Tramo>,
    largo_mft: u64,
}

fn error(texto: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, texto.to_string())
}

fn u16_en(b: &[u8], p: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(p..p + 2)?.try_into().ok()?))
}

fn u32_en(b: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?))
}

fn u64_en(b: &[u8], p: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(p..p + 8)?.try_into().ok()?))
}

fn corregir(registro: &mut [u8]) -> bool {
    if registro.get(..4) != Some(b"FILE") {
        return false;
    }
    let (Some(inicio), Some(cantidad)) = (u16_en(registro, 4), u16_en(registro, 6)) else {
        return false;
    };
    let (inicio, cantidad) = (inicio as usize, cantidad as usize);
    if cantidad < 2
        || inicio + cantidad * 2 > registro.len()
        || (cantidad - 1) * 512 > registro.len()
    {
        return false;
    }
    let marca = [registro[inicio], registro[inicio + 1]];
    if (1..cantidad).any(|i| registro[i * 512 - 2..i * 512] != marca) {
        return false;
    }
    for i in 1..cantidad {
        let fin = i * 512 - 2;
        registro[fin] = registro[inicio + i * 2];
        registro[fin + 1] = registro[inicio + i * 2 + 1];
    }
    true
}

struct Atributos<'a> {
    registro: &'a [u8],
    posicion: usize,
}

impl<'a> Atributos<'a> {
    fn de(registro: &'a [u8]) -> Self {
        let posicion = u16_en(registro, 0x14).unwrap_or(0) as usize;
        let usado = u32_en(registro, 0x18).unwrap_or(0) as usize;
        Atributos {
            registro: &registro[..usado.min(registro.len())],
            posicion,
        }
    }
}

impl<'a> Iterator for Atributos<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let tipo = u32_en(self.registro, self.posicion)?;
        if tipo == ATR_FIN {
            return None;
        }
        let largo = u32_en(self.registro, self.posicion + 4)? as usize;
        if largo < 0x18 {
            return None;
        }
        let atributo = self.registro.get(self.posicion..self.posicion + largo)?;
        self.posicion += largo;
        Some((tipo, atributo))
    }
}

fn residente(atributo: &[u8]) -> Option<&[u8]> {
    if atributo[8] != 0 {
        return None;
    }
    let largo = u32_en(atributo, 0x10)? as usize;
    let inicio = u16_en(atributo, 0x14)? as usize;
    atributo.get(inicio..inicio + largo)
}

fn leer_tramos(atributo: &[u8]) -> Option<Vec<Tramo>> {
    let mut p = u16_en(atributo, 0x20)? as usize;
    let mut tramos = Vec::new();
    let mut actual = 0i64;
    loop {
        let cabecera = *atributo.get(p)?;
        if cabecera == 0 {
            return Some(tramos);
        }
        p += 1;
        let bytes_largo = (cabecera & 0x0F) as usize;
        let bytes_salto = (cabecera >> 4) as usize;
        if bytes_largo == 0 || bytes_largo > 8 || bytes_salto > 8 {
            return None;
        }
        let mut clusters = 0u64;
        for (i, b) in atributo.get(p..p + bytes_largo)?.iter().enumerate() {
            clusters |= (*b as u64) << (8 * i);
        }
        p += bytes_largo;
        let inicio = if bytes_salto == 0 {
            None
        } else {
            let trozo = atributo.get(p..p + bytes_salto)?;
            let mut salto = if trozo[bytes_salto - 1] & 0x80 != 0 {
                -1i64
            } else {
                0
            };
            for b in trozo.iter().rev() {
                salto = (salto << 8) | *b as i64;
            }
            p += bytes_salto;
            actual = actual.checked_add(salto)?;
            Some(u64::try_from(actual).ok()?)
        };
        tramos.push(Tramo { inicio, clusters });
    }
}

impl<R: Read + Seek + Send> Volumen<R> {
    pub fn abrir(mut lector: R) -> io::Result<Self> {
        let mut arranque = vec![0u8; 4096];
        lector.seek(SeekFrom::Start(0))?;
        lector.read_exact(&mut arranque)?;
        if &arranque[3..11] != b"NTFS    " {
            return Err(error("la unidad no usa NTFS"));
        }
        let sector = u16_en(&arranque, 0x0B).unwrap_or(0) as u64;
        let por_cluster = match arranque[0x0D] {
            n @ 0..=128 => n as u64,
            n => 1u64 << (256 - n as u32).min(31),
        };
        let cluster = sector * por_cluster;
        let codigo = arranque[0x40] as i8;
        let registro = if codigo < 0 {
            1usize << (-(codigo as i32)).min(20)
        } else {
            codigo as usize * cluster as usize
        };
        if !(256..=4096).contains(&sector)
            || cluster == 0
            || !registro.is_power_of_two()
            || !(1024..=65536).contains(&registro)
        {
            return Err(error("geometría NTFS no válida"));
        }
        let mft = u64_en(&arranque, 0x30).unwrap_or(0);

        let mut volumen = Volumen {
            lector,
            cluster,
            registro,
            tramos: vec![Tramo {
                inicio: Some(mft),
                clusters: (registro as u64).div_ceil(cluster),
            }],
            largo_mft: 0,
        };
        volumen.ubicar_mft()?;
        Ok(volumen)
    }

    fn ubicar_mft(&mut self) -> io::Result<()> {
        let cero = self.leer_registro(0)?;
        let mut tramos = Vec::new();
        let mut lista = None;
        for (tipo, atributo) in Atributos::de(&cero) {
            if tipo == ATR_DATOS && atributo[9] == 0 && atributo[8] != 0 {
                tramos =
                    leer_tramos(atributo).ok_or_else(|| error("tramos de la MFT ilegibles"))?;
                self.largo_mft = u64_en(atributo, 0x38).unwrap_or(0);
            }
            if tipo == ATR_LISTA {
                lista = Some(atributo.to_vec());
            }
        }
        if tramos.is_empty() || self.largo_mft == 0 {
            return Err(error("no se encontró la MFT"));
        }
        self.tramos = tramos;

        if let Some(atributo) = lista {
            let contenido = self.contenido(&atributo)?;
            let mut p = 0;
            while let (Some(tipo), Some(largo), Some(referencia)) = (
                u32_en(&contenido, p),
                u16_en(&contenido, p + 4),
                u64_en(&contenido, p + 0x10),
            ) {
                if largo < 0x1A {
                    break;
                }
                let numero = referencia & MASCARA_REFERENCIA;
                if tipo == ATR_DATOS && contenido[p + 6] == 0 && numero != 0 {
                    let extra = self.leer_registro(numero)?;
                    for (tipo, atributo) in Atributos::de(&extra) {
                        if tipo == ATR_DATOS && atributo[9] == 0 && atributo[8] != 0 {
                            let mas = leer_tramos(atributo)
                                .ok_or_else(|| error("tramos de la MFT ilegibles"))?;
                            self.tramos.extend(mas);
                        }
                    }
                }
                p += largo as usize;
            }
        }

        let cubierto: u64 = self.tramos.iter().map(|t| t.clusters * self.cluster).sum();
        if cubierto < self.largo_mft {
            return Err(error("la MFT está incompleta"));
        }
        self.largo_mft -= self.largo_mft % self.registro as u64;
        Ok(())
    }

    fn contenido(&mut self, atributo: &[u8]) -> io::Result<Vec<u8>> {
        if let Some(datos) = residente(atributo) {
            return Ok(datos.to_vec());
        }
        let largo = u64_en(atributo, 0x30).ok_or_else(|| error("atributo ilegible"))?;
        let tramos = leer_tramos(atributo).ok_or_else(|| error("atributo ilegible"))?;
        let cubierto: u64 = tramos.iter().map(|t| t.clusters * self.cluster).sum();
        if largo > cubierto || cubierto > 64 * 1024 * 1024 {
            return Err(error("atributo ilegible"));
        }
        let mut salida = vec![0u8; cubierto as usize];
        leer_en(&mut self.lector, &tramos, self.cluster, 0, &mut salida)?;
        salida.truncate(largo as usize);
        Ok(salida)
    }

    fn leer_registro(&mut self, numero: u64) -> io::Result<Vec<u8>> {
        let mut buffer = vec![0u8; self.registro];
        leer_en(
            &mut self.lector,
            &self.tramos,
            self.cluster,
            numero * self.registro as u64,
            &mut buffer,
        )?;
        if !corregir(&mut buffer) {
            return Err(error("registro de la MFT dañado"));
        }
        Ok(buffer)
    }

    pub fn registros(&self) -> usize {
        (self.largo_mft / self.registro as u64) as usize
    }

    pub fn largo_mft(&self) -> u64 {
        self.largo_mft
    }

    pub fn recorrer(self) -> io::Result<Vec<Lote>> {
        let Volumen {
            mut lector,
            cluster,
            registro,
            tramos,
            largo_mft,
        } = self;
        let (envio, recepcion) = sync_channel::<(u64, Vec<u8>)>(3);
        let (reciclaje, libres) = sync_channel::<Vec<u8>>(8);

        std::thread::scope(|ambito| {
            let lectura = ambito.spawn(move || -> io::Result<()> {
                let mut posicion = 0u64;
                while posicion < largo_mft {
                    let largo = (largo_mft - posicion).min(BLOQUE as u64) as usize;
                    let mut buffer = libres.try_recv().unwrap_or_default();
                    buffer.resize(largo, 0);
                    leer_en(&mut lector, &tramos, cluster, posicion, &mut buffer)?;
                    if envio.send((posicion, buffer)).is_err() {
                        break;
                    }
                    posicion += largo as u64;
                }
                Ok(())
            });

            let mut lotes = Vec::new();
            for (posicion, mut buffer) in recepcion {
                let primero = posicion / registro as u64;
                let por_porcion = PORCION / registro;
                buffer
                    .par_chunks_mut(PORCION)
                    .enumerate()
                    .map(|(i, porcion)| {
                        interpretar(porcion, registro, primero + (i * por_porcion) as u64)
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .for_each(|lote| lotes.push(lote));
                let _ = reciclaje.try_send(buffer);
            }
            lectura
                .join()
                .map_err(|_| error("falló la lectura del disco"))??;
            Ok(lotes)
        })
    }
}

impl Volumen<File> {
    #[cfg(windows)]
    fn registro_vivo(&mut self, numero: u64) -> Option<Vec<u8>> {
        let mut bytes = crate::volumen::registro_vivo(&self.lector, numero, self.registro)?;
        corregir(&mut bytes);
        (bytes.get(..4) == Some(b"FILE")).then_some(bytes)
    }

    #[cfg(not(windows))]
    fn registro_vivo(&mut self, numero: u64) -> Option<Vec<u8>> {
        self.leer_registro(numero).ok()
    }

    pub fn consultar(&mut self, numero: u32) -> Option<Actual> {
        let base = self.registro_vivo(numero as u64)?;
        if base[0x16] & 1 == 0 || u64_en(&base, 0x20)? & MASCARA_REFERENCIA != 0 {
            return None;
        }
        let mut lote = Lote::default();
        interpretar_registro(&base, numero as u64, &mut lote)?;

        let lista = Atributos::de(&base)
            .find(|(tipo, _)| *tipo == ATR_LISTA)
            .map(|(_, atributo)| atributo.to_vec());
        if let Some(atributo) = lista {
            let contenido = self.contenido(&atributo).ok()?;
            let mut extensiones = BTreeSet::new();
            let mut p = 0;
            while let (Some(largo), Some(referencia)) =
                (u16_en(&contenido, p + 4), u64_en(&contenido, p + 0x10))
            {
                if largo < 0x1A {
                    break;
                }
                extensiones.insert(referencia & MASCARA_REFERENCIA);
                p += largo as usize;
            }
            extensiones.remove(&(numero as u64));
            for extension in extensiones {
                let bytes = self.registro_vivo(extension)?;
                if u64_en(&bytes, 0x20)? & MASCARA_REFERENCIA != numero as u64 {
                    return None;
                }
                interpretar_registro(&bytes, extension, &mut lote)?;
            }
        }

        let ficha = lote.fichas.first()?;
        Some(Actual {
            carpeta: ficha.carpeta,
            secuencia: ficha.secuencia,
            fecha: ficha.fecha,
            tamano: lote.datos.iter().map(|d| d.tamano).max().unwrap_or(0),
            asignado: lote.datos.iter().map(|d| d.asignado).sum(),
            nombres: (0..lote.enlaces.len())
                .map(|i| (lote.enlaces[i].padre, lote.nombre(i)))
                .collect(),
        })
    }
}

fn leer_en<R: Read + Seek>(
    lector: &mut R,
    tramos: &[Tramo],
    cluster: u64,
    mut posicion: u64,
    mut destino: &mut [u8],
) -> io::Result<()> {
    let mut base = 0u64;
    for tramo in tramos {
        if destino.is_empty() {
            return Ok(());
        }
        let largo = tramo.clusters * cluster;
        if posicion < base + largo {
            let dentro = posicion - base;
            let cuanto = (largo - dentro).min(destino.len() as u64) as usize;
            let (ahora, resto) = destino.split_at_mut(cuanto);
            match tramo.inicio {
                Some(inicio) => {
                    lector.seek(SeekFrom::Start(inicio * cluster + dentro))?;
                    lector.read_exact(ahora)?;
                }
                None => ahora.fill(0),
            }
            destino = resto;
            posicion += cuanto as u64;
        }
        base += largo;
    }
    if destino.is_empty() {
        Ok(())
    } else {
        Err(error("lectura fuera de rango"))
    }
}

fn interpretar(porcion: &mut [u8], registro: usize, primero: u64) -> Lote {
    let mut lote = Lote::default();
    for (i, bytes) in porcion.chunks_exact_mut(registro).enumerate() {
        if &bytes[..4] == b"BAAD" {
            lote.danados += 1;
            continue;
        }
        if &bytes[..4] != b"FILE" || bytes[0x16] & 1 == 0 {
            continue;
        }
        if !corregir(bytes) {
            lote.danados += 1;
            continue;
        }
        if interpretar_registro(bytes, primero + i as u64, &mut lote).is_none() {
            lote.danados += 1;
        }
    }
    lote
}

fn interpretar_registro(bytes: &[u8], numero: u64, lote: &mut Lote) -> Option<()> {
    let base = u64_en(bytes, 0x20)? & MASCARA_REFERENCIA;
    let propio = u32::try_from(if base == 0 { numero } else { base }).ok()?;
    let carpeta = bytes[0x16] & 2 != 0;
    let mut tamano = 0u64;
    let mut asignado = 0u64;

    for (tipo, atributo) in Atributos::de(bytes) {
        match tipo {
            ATR_INFORMACION => {
                let fecha = u64_en(residente(atributo)?, 8)?;
                lote.fichas.push(Ficha {
                    registro: propio,
                    fecha: (fecha / 10_000_000) as i64 - 11_644_473_600,
                    carpeta,
                    secuencia: u16_en(bytes, 0x10)?,
                });
            }
            ATR_NOMBRE => {
                let contenido = residente(atributo)?;
                if *contenido.get(0x41)? == 2 {
                    continue;
                }
                let letras = *contenido.get(0x40)? as usize;
                let crudo = contenido.get(0x42..0x42 + letras * 2)?;
                let padre = u32::try_from(u64_en(contenido, 0)? & MASCARA_REFERENCIA).ok()?;
                let nombre: String = char::decode_utf16(
                    crudo
                        .chunks_exact(2)
                        .map(|p| u16::from_le_bytes([p[0], p[1]])),
                )
                .map(|c| c.unwrap_or('\u{FFFD}'))
                .collect();
                lote.agregar_enlace(propio, padre, &nombre);
            }
            ATR_DATOS => {
                let principal = atributo[9] == 0;
                if atributo[8] == 0 {
                    if principal {
                        tamano = u32_en(atributo, 0x10)? as u64;
                    }
                } else if u64_en(atributo, 0x10)? == 0 {
                    if principal {
                        tamano = u64_en(atributo, 0x30)?;
                    }
                    let disperso = u16_en(atributo, 0x0C)? & 0x80FF != 0;
                    let campo = if disperso && u16_en(atributo, 0x20)? >= 0x48 {
                        0x40
                    } else {
                        0x28
                    };
                    asignado += u64_en(atributo, campo)?;
                }
            }
            _ => {}
        }
    }
    if tamano != 0 || asignado != 0 {
        lote.datos.push(Datos {
            registro: propio,
            tamano,
            asignado,
        });
    }
    Some(())
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn decodifica_tramos_con_salto_negativo_y_huecos() {
        let mut atributo = vec![0u8; 0x40];
        atributo[0x20] = 0x40;
        atributo.extend_from_slice(&[0x21, 0x18, 0x34, 0x56, 0x11, 0x05, 0xF0, 0x01, 0x07, 0x00]);
        let tramos = leer_tramos(&atributo).unwrap();
        let vistos: Vec<_> = tramos.iter().map(|t| (t.inicio, t.clusters)).collect();
        assert_eq!(
            vistos,
            vec![(Some(0x5634), 0x18), (Some(0x5624), 5), (None, 7)]
        );
    }

    #[test]
    fn rechaza_registros_rotos() {
        let mut registro = vec![0u8; 1024];
        registro[..4].copy_from_slice(b"FILE");
        registro[4] = 0x30;
        registro[6] = 3;
        registro[0x30] = 9;
        assert!(!corregir(&mut registro));
    }
}

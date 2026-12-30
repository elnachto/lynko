use crate::indice::es_ruido;
use crate::texto::plegado;
use memchr::memmem;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Borrado {
    pub fecha: i64,
    pub papelera: bool,
    pub carpeta: bool,
    pub tamano: Option<u64>,
    pub ruta: String,
}

impl Borrado {
    pub fn segundos(&self) -> i64 {
        self.fecha / 10_000_000 - 11_644_473_600
    }
}

struct Anotado {
    borrado: Borrado,
    pliegue: Vec<u8>,
    volvio: bool,
}

#[derive(Default)]
pub struct Historial {
    archivo: Option<PathBuf>,
    anotados: Vec<Anotado>,
    claves: HashSet<(i64, String)>,
    por_ruta: HashMap<String, Vec<usize>>,
    pendiente: String,
}

impl Historial {
    pub fn cargar(archivo: Option<PathBuf>) -> io::Result<Self> {
        let texto = match &archivo {
            Some(ruta) => match fs::read(ruta) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e),
            },
            None => String::new(),
        };
        let mut historial = Historial {
            archivo,
            ..Default::default()
        };
        for linea in texto.lines() {
            historial.interpretar(linea);
        }
        if !texto.is_empty() && !texto.ends_with('\n') {
            historial.pendiente.push('\n');
        }
        Ok(historial)
    }

    fn interpretar(&mut self, linea: &str) -> Option<()> {
        let (tipo, resto) = linea.split_once('\t')?;
        match tipo {
            "B" => {
                let mut campos = resto.splitn(5, '\t');
                let fecha = campos.next()?.parse().ok()?;
                let papelera = campos.next()? == "1";
                let carpeta = campos.next()? == "1";
                let tamano = campos.next()?.parse().ok();
                let ruta = campos.next()?.to_string();
                if es_ruido(&ruta) {
                    return None;
                }
                self.agregar(Borrado {
                    fecha,
                    papelera,
                    carpeta,
                    tamano,
                    ruta,
                });
            }
            "V" => {
                let (fecha, ruta) = resto.split_once('\t')?;
                self.marcar_vuelta(ruta, fecha.parse().ok()?);
            }
            _ => {}
        }
        Some(())
    }

    fn agregar(&mut self, borrado: Borrado) -> bool {
        let ruta = borrado.ruta.to_lowercase();
        if !self.claves.insert((borrado.fecha, ruta.clone())) {
            return false;
        }
        self.por_ruta
            .entry(ruta)
            .or_default()
            .push(self.anotados.len());
        self.anotados.push(Anotado {
            pliegue: plegado(&borrado.ruta),
            borrado,
            volvio: false,
        });
        true
    }

    pub fn anotar(&mut self, mut borrado: Borrado) -> bool {
        borrado.ruta = borrado.ruta.replace(['\t', '\n', '\r'], " ");
        let linea = format!(
            "B\t{}\t{}\t{}\t{}\t{}\n",
            borrado.fecha,
            borrado.papelera as u8,
            borrado.carpeta as u8,
            borrado.tamano.map_or("-".to_string(), |t| t.to_string()),
            borrado.ruta
        );
        let nuevo = self.agregar(borrado);
        if nuevo {
            self.pendiente.push_str(&linea);
        }
        nuevo
    }

    pub fn volvio(&mut self, ruta: &str, fecha: i64) {
        if self.marcar_vuelta(ruta, fecha) {
            let _ = writeln!(self.pendiente, "V\t{fecha}\t{ruta}");
        }
    }

    fn marcar_vuelta(&mut self, ruta: &str, fecha: i64) -> bool {
        let ruta = ruta.to_lowercase();
        let Some(propios) = self.por_ruta.get(&ruta) else {
            return false;
        };
        let mut cambio = false;
        let mut desde_papelera = Vec::new();
        for &i in propios {
            let anotado = &mut self.anotados[i];
            if !anotado.volvio && anotado.borrado.fecha <= fecha {
                anotado.volvio = true;
                cambio = true;
                if anotado.borrado.carpeta && anotado.borrado.papelera {
                    desde_papelera.push(anotado.borrado.fecha);
                }
            }
        }
        if !desde_papelera.is_empty() {
            let prefijo = format!("{ruta}\\");
            for anotado in &mut self.anotados {
                if desde_papelera.contains(&anotado.borrado.fecha)
                    && anotado.borrado.ruta.to_lowercase().starts_with(&prefijo)
                {
                    anotado.volvio = true;
                }
            }
        }
        cambio
    }

    pub(crate) fn nombres(&self) -> HashSet<String> {
        self.por_ruta
            .keys()
            .filter_map(|r| r.rsplit('\\').next())
            .map(str::to_string)
            .collect()
    }

    pub fn hay_pendientes(&self) -> bool {
        !self.pendiente.is_empty()
    }

    pub fn guardar(&mut self) -> io::Result<()> {
        if self.pendiente.is_empty() {
            return Ok(());
        }
        if let Some(ruta) = &self.archivo {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(ruta)?
                .write_all(self.pendiente.as_bytes())?;
        }
        self.pendiente.clear();
        Ok(())
    }

    pub fn cantidad(&self) -> usize {
        self.anotados.iter().filter(|a| !a.volvio).count()
    }

    pub fn buscar(&self, texto: &str, limite: usize) -> (usize, Vec<&Borrado>) {
        let (extensiones, terminos): (Vec<&str>, Vec<&str>) = texto
            .split_whitespace()
            .partition(|t| t.starts_with("ext:"));
        let finales: Vec<Vec<u8>> = extensiones
            .iter()
            .map(|e| plegado(&format!(".{}", e[4..].trim_start_matches('.'))))
            .filter(|e| e.len() > 1)
            .collect();
        let terminos: Vec<Vec<u8>> = terminos.into_iter().map(plegado).collect();
        let buscadores: Vec<_> = terminos.iter().map(memmem::Finder::new).collect();
        let mut hallados: Vec<&Borrado> = self
            .anotados
            .iter()
            .filter(|a| {
                !a.volvio
                    && buscadores.iter().all(|b| b.find(&a.pliegue).is_some())
                    && finales.iter().all(|f| a.pliegue.ends_with(f))
            })
            .map(|a| &a.borrado)
            .collect();
        let total = hallados.len();
        hallados.sort_by(|a, b| b.fecha.cmp(&a.fecha).then_with(|| a.ruta.cmp(&b.ruta)));
        hallados.truncate(limite);
        (total, hallados)
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn borrado(fecha: i64, ruta: &str) -> Borrado {
        Borrado {
            fecha,
            papelera: true,
            carpeta: !ruta.contains('.'),
            tamano: Some(10),
            ruta: ruta.to_string(),
        }
    }

    #[test]
    fn no_repite_y_olvida_lo_que_vuelve() {
        let mut h = Historial::default();
        assert!(h.anotar(borrado(5, "C:\\Fotos")));
        assert!(!h.anotar(borrado(5, "C:\\fotos")));
        h.anotar(borrado(5, "C:\\Fotos\\Perú.jpg"));
        assert_eq!(h.buscar("peru", 10).0, 1);
        assert_eq!(h.buscar("fotos ext:jpg", 10).0, 1);
        assert_eq!(h.buscar("fotos ext:png", 10).0, 0);
        h.volvio("C:\\FOTOS", 4);
        assert_eq!(h.cantidad(), 2);
        h.volvio("C:\\FOTOS", 9);
        assert_eq!(h.cantidad(), 0);
        assert!(h.anotar(borrado(12, "C:\\Fotos\\Perú.jpg")));
        assert_eq!(h.cantidad(), 1);
    }

    #[test]
    fn se_guarda_y_se_vuelve_a_leer() {
        let ruta = std::env::temp_dir().join(format!("lynko-{}.tsv", std::process::id()));
        let _ = fs::remove_file(&ruta);
        let mut h = Historial::cargar(Some(ruta.clone())).unwrap();
        h.anotar(borrado(1, "C:\\a.txt"));
        h.anotar(borrado(2, "C:\\b.txt"));
        h.volvio("C:\\a.txt", 3);
        h.guardar().unwrap();
        let mut otra = Historial::cargar(Some(ruta.clone())).unwrap();
        assert_eq!(otra.buscar("", 9).1, vec![&borrado(2, "C:\\b.txt")]);
        assert!(!otra.anotar(borrado(2, "C:\\b.txt")));
        fs::remove_file(&ruta).unwrap();
    }
}

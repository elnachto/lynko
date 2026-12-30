use crate::ntfs::Volumen;
use crate::texto::plegado;
use memchr::memmem;
use rayon::prelude::*;
use std::cmp::Reverse;
use std::io::{self, Read, Seek};
use std::sync::OnceLock;

const RAIZ: u32 = 5;
const CLUSTERS_DANADOS: usize = 8;
const NINGUNA: u32 = u32::MAX;
const RESERVADOS: u32 = 16;
const GRUPO: usize = 32 * 1024;
const PROFUNDIDAD: usize = 512;
const SECUNDARIAS: [&str; 11] = [
    "appdata",
    "node_modules",
    "$recycle.bin",
    "windowsapps",
    "__pycache__",
    ".git",
    ".cache",
    ".cargo",
    ".rustup",
    ".gradle",
    ".nuget",
];
const SECUNDARIAS_EN_RAIZ: [&str; 4] = ["windows", "windows.old", "programdata", "$extend"];

#[derive(Clone, Copy)]
struct Entrada {
    registro: u32,
    padre: u32,
    nombre: u32,
    pliegue: u32,
    nombre_largo: u16,
}

pub type Orden = (u8, u16, Reverse<i64>);

#[derive(Clone, Copy)]
pub struct Acierto {
    pub orden: Orden,
    pub entrada: u32,
}

pub struct Busqueda {
    pub total: usize,
    pub mejores: Vec<Acierto>,
}

pub struct Indice {
    unidad: String,
    entradas: Vec<Entrada>,
    nombres: Vec<u8>,
    pliegues: Vec<u8>,
    principal: Vec<u32>,
    tamano: Vec<u64>,
    asignado: Vec<u64>,
    fecha: Vec<i64>,
    carpeta: Vec<bool>,
    secundaria: Vec<bool>,
    acumulado: OnceLock<Vec<u64>>,
    pub danados: usize,
    pub bytes_mft: u64,
}

struct Consulta {
    guia: Vec<u8>,
    otros: Vec<Vec<u8>>,
    extension: Option<Vec<u8>>,
    completa: Vec<u8>,
}

impl Consulta {
    fn nueva(texto: &str) -> Option<Self> {
        let mut terminos = Vec::new();
        let mut extension = None;
        for parte in texto.split_whitespace() {
            match parte.strip_prefix("ext:") {
                Some(e) if !e.is_empty() => {
                    let mut punto = vec![b'.'];
                    punto.extend(plegado(e.trim_start_matches('.')));
                    extension = Some(punto);
                }
                Some(_) => {}
                None => terminos.push(plegado(parte)),
            }
        }
        terminos.retain(|t| !t.is_empty());
        let completa = terminos.join(&b' ');
        terminos.sort_by_key(|t| Reverse(t.len()));
        let guia = if terminos.is_empty() {
            extension.clone()?
        } else {
            terminos.remove(0)
        };
        Some(Consulta {
            guia,
            otros: terminos,
            extension,
            completa,
        })
    }
}

impl Indice {
    pub fn construir<R: Read + Seek + Send>(unidad: &str, lector: R) -> io::Result<Self> {
        let volumen = Volumen::abrir(lector)?;
        let registros = volumen.registros();
        let bytes_mft = volumen.largo_mft();
        let lotes = volumen.recorrer()?;

        let cantidad = lotes.iter().map(|l| l.enlaces.len()).sum();
        let largo_nombres: usize = lotes.iter().map(|l| l.nombres.len()).sum();
        let largo_pliegues: usize = lotes.iter().map(|l| l.pliegues.len()).sum();
        if largo_nombres.max(largo_pliegues) > u32::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "la unidad tiene demasiados nombres",
            ));
        }

        let mut indice = Indice {
            unidad: unidad.to_string(),
            entradas: Vec::with_capacity(cantidad),
            nombres: Vec::with_capacity(largo_nombres),
            pliegues: Vec::with_capacity(largo_pliegues),
            principal: vec![NINGUNA; registros],
            tamano: vec![0; registros],
            asignado: vec![0; registros],
            fecha: vec![0; registros],
            carpeta: vec![false; registros],
            secundaria: Vec::new(),
            acumulado: OnceLock::new(),
            danados: 0,
            bytes_mft,
        };

        for lote in lotes {
            let base_nombre = indice.nombres.len();
            let base_pliegue = indice.pliegues.len();
            for enlace in &lote.enlaces {
                let registro = enlace.registro as usize;
                if registro >= registros {
                    continue;
                }
                if indice.principal[registro] == NINGUNA {
                    indice.principal[registro] = indice.entradas.len() as u32;
                }
                indice.entradas.push(Entrada {
                    registro: enlace.registro,
                    padre: enlace.padre,
                    nombre: (base_nombre + enlace.nombre) as u32,
                    pliegue: (base_pliegue + enlace.pliegue) as u32,
                    nombre_largo: enlace.nombre_largo,
                });
            }
            for dato in &lote.datos {
                let registro = dato.registro as usize;
                if registro < registros {
                    indice.tamano[registro] = indice.tamano[registro].max(dato.tamano);
                    indice.asignado[registro] += dato.asignado;
                }
            }
            for ficha in &lote.fichas {
                let registro = ficha.registro as usize;
                if registro < registros {
                    indice.fecha[registro] = ficha.fecha;
                    indice.carpeta[registro] = ficha.carpeta;
                }
            }
            indice.nombres.extend_from_slice(&lote.nombres);
            indice.pliegues.extend_from_slice(&lote.pliegues);
            indice.danados += lote.danados;
        }
        if let Some(asignado) = indice.asignado.get_mut(CLUSTERS_DANADOS) {
            *asignado = 0;
        }
        indice.secundaria = indice.marcar_secundarias();
        Ok(indice)
    }

    fn marcar_secundarias(&self) -> Vec<bool> {
        let propias: Vec<bool> = self
            .principal
            .par_iter()
            .enumerate()
            .map(|(registro, &principal)| {
                if principal == NINGUNA || !self.carpeta[registro] {
                    return false;
                }
                let nombre = self.pliegue(principal as usize);
                let en_raiz = self.entradas[principal as usize].padre == RAIZ;
                SECUNDARIAS.iter().any(|s| s.as_bytes() == nombre)
                    || (en_raiz && SECUNDARIAS_EN_RAIZ.iter().any(|s| s.as_bytes() == nombre))
            })
            .collect();
        (0..propias.len())
            .into_par_iter()
            .map(|registro| {
                if !self.carpeta[registro] {
                    return false;
                }
                let mut actual = registro;
                for _ in 0..PROFUNDIDAD {
                    if actual == RAIZ as usize {
                        return false;
                    }
                    match self.principal.get(actual) {
                        Some(&p) if p != NINGUNA => {
                            if propias[actual] {
                                return true;
                            }
                            actual = self.entradas[p as usize].padre as usize;
                        }
                        _ => return false,
                    }
                }
                false
            })
            .collect()
    }

    pub fn cantidad(&self) -> usize {
        self.entradas.len()
    }

    pub fn memoria(&self) -> usize {
        self.entradas.capacity() * std::mem::size_of::<Entrada>()
            + self.nombres.capacity()
            + self.pliegues.capacity()
            + self.principal.len() * (4 + 8 + 8 + 8 + 1 + 1)
    }

    pub fn unidad(&self) -> &str {
        &self.unidad
    }

    pub fn nombre(&self, entrada: u32) -> &str {
        let e = &self.entradas[entrada as usize];
        let inicio = e.nombre as usize;
        std::str::from_utf8(&self.nombres[inicio..inicio + e.nombre_largo as usize]).unwrap_or("")
    }

    fn pliegue(&self, entrada: usize) -> &[u8] {
        let inicio = self.entradas[entrada].pliegue as usize;
        let fin = match self.entradas.get(entrada + 1) {
            Some(siguiente) => siguiente.pliegue as usize,
            None => self.pliegues.len(),
        };
        &self.pliegues[inicio..fin - 1]
    }

    pub fn es_carpeta(&self, entrada: u32) -> bool {
        self.carpeta[self.entradas[entrada as usize].registro as usize]
    }

    pub fn tamano(&self, entrada: u32) -> u64 {
        self.tamano[self.entradas[entrada as usize].registro as usize]
    }

    pub fn ocupado(&self, entrada: u32) -> u64 {
        let registro = self.entradas[entrada as usize].registro as usize;
        if self.carpeta[registro] {
            self.acumulado()[registro]
        } else {
            self.asignado[registro]
        }
    }

    pub fn fecha(&self, entrada: u32) -> i64 {
        self.fecha[self.entradas[entrada as usize].registro as usize]
    }

    pub fn ruta(&self, entrada: u32) -> String {
        let mut partes = vec![self.nombre(entrada)];
        let mut padre = self.entradas[entrada as usize].padre;
        for _ in 0..PROFUNDIDAD {
            if padre == RAIZ {
                break;
            }
            match self.principal.get(padre as usize) {
                Some(&p) if p != NINGUNA => {
                    partes.push(self.nombre(p));
                    padre = self.entradas[p as usize].padre;
                }
                _ => {
                    partes.push("?");
                    break;
                }
            }
        }
        if self.entradas[entrada as usize].registro == RAIZ {
            partes.clear();
        }
        partes.push(&self.unidad);
        partes.reverse();
        partes.join("\\")
    }

    pub fn buscar(&self, texto: &str, limite: usize) -> Busqueda {
        let vacia = Busqueda {
            total: 0,
            mejores: Vec::new(),
        };
        let Some(consulta) = Consulta::nueva(texto) else {
            return vacia;
        };
        let buscador = memmem::Finder::new(&consulta.guia);
        let grupos = self.entradas.len().div_ceil(GRUPO);

        let parciales: Vec<(usize, Vec<Acierto>)> = (0..grupos)
            .into_par_iter()
            .map(|g| {
                let desde = g * GRUPO;
                let hasta = (desde + GRUPO).min(self.entradas.len());
                let mut aciertos = self.buscar_en(desde, hasta, &buscador, &consulta);
                let total = aciertos.len();
                recortar(&mut aciertos, limite);
                (total, aciertos)
            })
            .collect();

        let total = parciales.iter().map(|p| p.0).sum();
        let mut mejores: Vec<Acierto> = parciales.into_iter().flat_map(|p| p.1).collect();
        recortar(&mut mejores, limite);
        mejores.sort_unstable_by_key(|a| (a.orden, a.entrada));
        Busqueda { total, mejores }
    }

    fn buscar_en(
        &self,
        desde: usize,
        hasta: usize,
        buscador: &memmem::Finder,
        consulta: &Consulta,
    ) -> Vec<Acierto> {
        let entradas = &self.entradas[desde..hasta];
        let limite = match self.entradas.get(hasta) {
            Some(e) => e.pliegue as usize,
            None => self.pliegues.len(),
        };
        let mut posicion = entradas[0].pliegue as usize;
        let mut cursor = 0;
        let mut aciertos = Vec::new();

        while let Some(salto) = buscador.find(&self.pliegues[posicion..limite]) {
            let hallado = (posicion + salto) as u32;
            cursor += entradas[cursor..].partition_point(|e| e.pliegue <= hallado) - 1;
            let indice = desde + cursor;
            let nombre = self.pliegue(indice);
            posicion = entradas[cursor].pliegue as usize + nombre.len() + 1;
            if let Some(orden) = self.evaluar(indice, nombre, consulta) {
                aciertos.push(Acierto {
                    orden,
                    entrada: indice as u32,
                });
            }
            cursor += 1;
            if cursor >= entradas.len() {
                break;
            }
        }
        aciertos
    }

    fn evaluar(&self, indice: usize, nombre: &[u8], consulta: &Consulta) -> Option<Orden> {
        let registro = self.entradas[indice].registro;
        if registro < RESERVADOS {
            return None;
        }
        if !consulta
            .otros
            .iter()
            .all(|t| memmem::find(nombre, t).is_some())
        {
            return None;
        }
        if let Some(extension) = &consulta.extension {
            if !nombre.ends_with(extension) || self.carpeta[registro as usize] {
                return None;
            }
        }
        let padre = self.entradas[indice].padre as usize;
        let castigo = if self.secundaria.get(padre) == Some(&true) {
            2
        } else {
            0
        };
        let clase = if consulta.completa.is_empty() {
            return Some((castigo, 0, Reverse(self.fecha[registro as usize])));
        } else if nombre == consulta.completa {
            0
        } else if nombre.starts_with(&consulta.completa) {
            1
        } else {
            2
        };
        Some((
            clase + castigo,
            nombre.len() as u16,
            Reverse(self.fecha[registro as usize]),
        ))
    }

    pub fn localizar(&self, ruta: &str) -> Option<u32> {
        let mut actual = *self.principal.get(RAIZ as usize)?;
        if actual == NINGUNA {
            return None;
        }
        let relativa = match ruta.get(..self.unidad.len()) {
            Some(inicio) if inicio.eq_ignore_ascii_case(&self.unidad) => &ruta[self.unidad.len()..],
            _ => ruta,
        };
        for parte in relativa.split(['\\', '/']).filter(|p| !p.is_empty()) {
            let padre = self.entradas[actual as usize].registro;
            let buscado = parte.to_lowercase();
            actual = self
                .entradas
                .par_iter()
                .enumerate()
                .find_first(|(i, e)| {
                    e.padre == padre && self.nombre(*i as u32).to_lowercase() == buscado
                })
                .map(|(i, _)| i as u32)?;
        }
        Some(actual)
    }

    pub fn contenido_por_tamano(&self, carpeta: u32, limite: usize) -> Vec<(u32, u64)> {
        let padre = self.entradas[carpeta as usize].registro;
        self.acumulado();
        let hijos = self
            .entradas
            .par_iter()
            .enumerate()
            .filter(|(i, e)| {
                e.padre == padre
                    && e.registro != RAIZ
                    && self.principal[e.registro as usize] == *i as u32
            })
            .map(|(i, _)| (i as u32, self.ocupado(i as u32)))
            .collect();
        mayores(hijos, limite)
    }

    pub fn archivos_grandes(&self, limite: usize) -> Vec<(u32, u64)> {
        let archivos = self
            .entradas
            .par_iter()
            .enumerate()
            .filter(|(i, e)| {
                e.registro >= RESERVADOS
                    && !self.carpeta[e.registro as usize]
                    && self.principal[e.registro as usize] == *i as u32
            })
            .map(|(i, e)| (i as u32, self.asignado[e.registro as usize]))
            .collect();
        mayores(archivos, limite)
    }

    fn acumulado(&self) -> &Vec<u64> {
        self.acumulado.get_or_init(|| {
            let mut suma = vec![0u64; self.principal.len()];
            for (registro, &principal) in self.principal.iter().enumerate() {
                let propio = self.asignado[registro];
                if principal == NINGUNA || propio == 0 {
                    continue;
                }
                let mut padre = self.entradas[principal as usize].padre as usize;
                for _ in 0..PROFUNDIDAD {
                    let Some(&siguiente) = self.principal.get(padre) else {
                        break;
                    };
                    suma[padre] += propio;
                    if padre == RAIZ as usize || siguiente == NINGUNA {
                        break;
                    }
                    padre = self.entradas[siguiente as usize].padre as usize;
                }
            }
            suma
        })
    }
}

fn recortar(aciertos: &mut Vec<Acierto>, limite: usize) {
    if limite == 0 {
        aciertos.clear();
    } else if aciertos.len() > limite {
        aciertos.select_nth_unstable_by_key(limite - 1, |a| (a.orden, a.entrada));
        aciertos.truncate(limite);
    }
}

fn mayores(mut lista: Vec<(u32, u64)>, limite: usize) -> Vec<(u32, u64)> {
    lista.par_sort_unstable_by_key(|&(entrada, tamano)| (Reverse(tamano), entrada));
    lista.truncate(limite);
    lista
}

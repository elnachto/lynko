use crate::instantanea::{self, como_bytes, Origen, Plano};
use crate::ntfs::{Actual, Lote, Volumen};
use crate::texto::{codificar, decodificar, plegado, plegar, NOMBRE_ENTERO, SIN_DETALLE};
use memchr::memmem;
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::io::{self, Read, Seek};
use std::path::Path;
use std::sync::OnceLock;

pub(crate) const RAIZ: u32 = 5;
const CLUSTERS_DANADOS: usize = 8;
const NINGUNA: u32 = u32::MAX;
const RESERVADOS: u32 = 16;
const GRUPO: usize = 32 * 1024;
const PROFUNDIDAD: usize = 512;
const SECUNDARIAS: [&str; 14] = [
    ".next",
    ".venv",
    ".vs",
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
#[repr(C)]
struct Entrada {
    registro: u32,
    padre: u32,
    detalle: u32,
    pliegue: u32,
}

unsafe impl Plano for Entrada {
    const CERO: Entrada = Entrada {
        registro: 0,
        padre: 0,
        detalle: 0,
        pliegue: 0,
    };
}

#[derive(Default)]
struct Cantidades {
    bajas: Vec<u32>,
    altas: HashMap<u32, u64>,
}

impl Cantidades {
    fn nuevas(largo: usize) -> Self {
        Cantidades {
            bajas: vec![0; largo],
            altas: HashMap::new(),
        }
    }

    fn en(&self, i: usize) -> u64 {
        match self.bajas[i] {
            u32::MAX => self.altas.get(&(i as u32)).copied().unwrap_or(0),
            valor => valor as u64,
        }
    }

    fn poner(&mut self, i: usize, valor: u64) {
        if self.bajas[i] == u32::MAX {
            self.altas.remove(&(i as u32));
        }
        self.bajas[i] = if valor < u32::MAX as u64 {
            valor as u32
        } else {
            self.altas.insert(i as u32, valor);
            u32::MAX
        };
    }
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
    detalles: Vec<u8>,
    pliegues: Vec<u8>,
    principal: Vec<u32>,
    extras: Vec<[u32; 2]>,
    extras_nuevas: HashMap<u32, Vec<u32>>,
    secuencia: Vec<u16>,
    tamano: Cantidades,
    asignado: Cantidades,
    fecha: Vec<u32>,
    carpeta: Vec<bool>,
    secundaria: Vec<bool>,
    acumulado: OnceLock<Vec<u64>>,
    muertas: usize,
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
        Self::desde_lotes(unidad, registros, bytes_mft, lotes)
    }

    pub fn desde_lotes(
        unidad: &str,
        registros: usize,
        bytes_mft: u64,
        lotes: Vec<Lote>,
    ) -> io::Result<Self> {
        let cantidad = lotes.iter().map(|l| l.enlaces.len()).sum();
        let largo_detalles: usize = lotes.iter().map(|l| l.detalles.len()).sum();
        let largo_pliegues: usize = lotes.iter().map(|l| l.pliegues.len()).sum();
        if largo_detalles >= NOMBRE_ENTERO as usize || largo_pliegues >= u32::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "la unidad tiene demasiados nombres",
            ));
        }

        let mut indice = Indice {
            unidad: unidad.to_string(),
            entradas: Vec::with_capacity(holgado(cantidad)),
            detalles: Vec::with_capacity(holgado(largo_detalles)),
            pliegues: Vec::with_capacity(holgado(largo_pliegues)),
            principal: vec![NINGUNA; registros],
            extras: Vec::new(),
            extras_nuevas: HashMap::new(),
            secuencia: vec![0; registros],
            tamano: Cantidades::nuevas(registros),
            asignado: Cantidades::nuevas(registros),
            fecha: vec![0; registros],
            carpeta: vec![false; registros],
            secundaria: Vec::new(),
            acumulado: OnceLock::new(),
            muertas: 0,
            danados: 0,
            bytes_mft,
        };

        for lote in lotes {
            let base_detalle = indice.detalles.len() as u32;
            let base_pliegue = indice.pliegues.len();
            for enlace in &lote.enlaces {
                let registro = enlace.registro as usize;
                if registro >= registros {
                    continue;
                }
                if indice.principal[registro] == NINGUNA {
                    indice.principal[registro] = indice.entradas.len() as u32;
                } else {
                    indice
                        .extras
                        .push([enlace.registro, indice.entradas.len() as u32]);
                }
                indice.entradas.push(Entrada {
                    registro: enlace.registro,
                    padre: enlace.padre,
                    detalle: match enlace.detalle {
                        SIN_DETALLE => SIN_DETALLE,
                        detalle => detalle + base_detalle,
                    },
                    pliegue: (base_pliegue + enlace.pliegue) as u32,
                });
            }
            for dato in &lote.datos {
                let registro = dato.registro as usize;
                if registro < registros {
                    let tamano = indice.tamano.en(registro).max(dato.tamano);
                    let asignado = indice.asignado.en(registro) + dato.asignado;
                    indice.tamano.poner(registro, tamano);
                    indice.asignado.poner(registro, asignado);
                }
            }
            for ficha in &lote.fichas {
                let registro = ficha.registro as usize;
                if registro < registros {
                    indice.fecha[registro] = fecha_corta(ficha.fecha);
                    indice.carpeta[registro] = ficha.carpeta;
                    indice.secuencia[registro] = ficha.secuencia;
                }
            }
            indice.detalles.extend_from_slice(&lote.detalles);
            indice.pliegues.extend_from_slice(&lote.pliegues);
            indice.danados += lote.danados;
        }
        if registros > CLUSTERS_DANADOS {
            indice.asignado.poner(CLUSTERS_DANADOS, 0);
        }
        indice.extras.sort_unstable();
        indice.secundaria = indice.marcar_secundarias();
        Ok(indice)
    }

    pub fn guardar(&self, ruta: &Path, origen: Origen, pendientes: &[u32]) -> io::Result<()> {
        let mut extras = self.extras.clone();
        for (&registro, entradas) in &self.extras_nuevas {
            extras.extend(entradas.iter().map(|&e| [registro, e]));
        }
        extras.retain(|&[registro, e]| self.entradas[e as usize].registro == registro);
        extras.sort_unstable();
        let altas = |c: &Cantidades| -> Vec<u64> {
            c.altas
                .iter()
                .flat_map(|(&i, &valor)| [i as u64, valor])
                .collect()
        };
        let marcas: Vec<u8> = self
            .carpeta
            .iter()
            .zip(&self.secundaria)
            .map(|(&c, &s)| c as u8 | (s as u8) << 1)
            .collect();
        instantanea::escribir(
            ruta,
            origen,
            self.muertas as u64,
            [
                self.unidad.as_bytes(),
                como_bytes(&self.entradas),
                &self.detalles,
                &self.pliegues,
                como_bytes(&self.principal),
                como_bytes(&extras),
                como_bytes(&self.secuencia),
                como_bytes(&self.tamano.bajas),
                como_bytes(&altas(&self.tamano)),
                como_bytes(&self.asignado.bajas),
                como_bytes(&altas(&self.asignado)),
                como_bytes(&self.fecha),
                &marcas,
                como_bytes(pendientes),
            ],
        )
    }

    pub fn leer(ruta: &Path) -> io::Result<(Self, Vec<u32>)> {
        let lectura = &instantanea::abrir(ruta)?;
        let (mut entradas, mut detalles, mut pliegues) = (Ok(vec![]), Ok(vec![]), Ok(vec![]));
        let (mut principal, mut secuencia, mut fecha) = (Ok(vec![]), Ok(vec![]), Ok(vec![]));
        let (mut tamano, mut asignado, mut marcas) = (Ok(vec![]), Ok(vec![]), Ok(vec![]));
        rayon::scope(|s| {
            s.spawn(|_| entradas = lectura.seccion::<Entrada>(1, true));
            s.spawn(|_| detalles = lectura.seccion::<u8>(2, true));
            s.spawn(|_| pliegues = lectura.seccion::<u8>(3, true));
            s.spawn(|_| principal = lectura.seccion::<u32>(4, true));
            s.spawn(|_| secuencia = lectura.seccion::<u16>(6, true));
            s.spawn(|_| tamano = lectura.seccion::<u32>(7, true));
            s.spawn(|_| asignado = lectura.seccion::<u32>(9, true));
            s.spawn(|_| fecha = lectura.seccion::<u32>(11, true));
            s.spawn(|_| marcas = lectura.seccion::<u8>(12, false));
        });
        let altas = |i: usize| -> io::Result<HashMap<u32, u64>> {
            let pares = lectura.seccion::<u64>(i, false)?;
            Ok(pares.chunks_exact(2).map(|p| (p[0] as u32, p[1])).collect())
        };
        let marcas = marcas?;
        let marca = |bit: u8| -> Vec<bool> {
            let mut lista = Vec::with_capacity(holgado(marcas.len()));
            lista.extend(marcas.iter().map(|m| m & bit != 0));
            lista
        };
        let indice = Indice {
            unidad: String::from_utf8_lossy(&lectura.seccion::<u8>(0, false)?).into_owned(),
            entradas: entradas?,
            detalles: detalles?,
            pliegues: pliegues?,
            principal: principal?,
            extras: lectura.seccion::<[u32; 2]>(5, false)?,
            extras_nuevas: HashMap::new(),
            secuencia: secuencia?,
            tamano: Cantidades {
                bajas: tamano?,
                altas: altas(8)?,
            },
            asignado: Cantidades {
                bajas: asignado?,
                altas: altas(10)?,
            },
            fecha: fecha?,
            carpeta: marca(1),
            secundaria: marca(2),
            acumulado: OnceLock::new(),
            muertas: lectura.extra as usize,
            danados: 0,
            bytes_mft: 0,
        };
        let registros = indice.principal.len();
        let parejo = [
            indice.secuencia.len(),
            indice.tamano.bajas.len(),
            indice.asignado.bajas.len(),
            indice.fecha.len(),
            marcas.len(),
        ]
        .iter()
        .all(|&largo| largo == registros);
        if !parejo {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "índice guardado no válido",
            ));
        }
        Ok((indice, lectura.seccion::<u32>(13, false)?))
    }

    pub(crate) fn desgastado(&self) -> bool {
        self.muertas > self.entradas.len() / 10
    }

    fn es_secundaria(&self, entrada: u32) -> bool {
        let nombre = self.pliegue(entrada as usize);
        let en_raiz = self.entradas[entrada as usize].padre == RAIZ;
        SECUNDARIAS.iter().any(|s| s.as_bytes() == nombre)
            || (en_raiz && SECUNDARIAS_EN_RAIZ.iter().any(|s| s.as_bytes() == nombre))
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
                self.es_secundaria(principal)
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
        self.entradas.len() - self.muertas
    }

    pub fn memoria(&self) -> usize {
        self.entradas.capacity() * std::mem::size_of::<Entrada>()
            + self.detalles.capacity()
            + self.pliegues.capacity()
            + self.principal.capacity() * (4 + 2 + 4 + 4 + 4 + 1 + 1)
            + self.extras.capacity() * 8
    }

    pub fn unidad(&self) -> &str {
        &self.unidad
    }

    pub fn nombre(&self, entrada: u32) -> String {
        decodificar(
            self.pliegue(entrada as usize),
            &self.detalles,
            self.entradas[entrada as usize].detalle,
        )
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
        self.tamano
            .en(self.entradas[entrada as usize].registro as usize)
    }

    pub fn ocupado(&self, entrada: u32) -> u64 {
        let registro = self.entradas[entrada as usize].registro as usize;
        if self.carpeta[registro] {
            self.acumulado()[registro]
        } else {
            self.asignado.en(registro)
        }
    }

    pub fn fecha(&self, entrada: u32) -> i64 {
        self.fecha[self.entradas[entrada as usize].registro as usize] as i64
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
                    partes.push("?".to_string());
                    break;
                }
            }
        }
        if self.entradas[entrada as usize].registro == RAIZ {
            partes.clear();
        }
        partes.push(self.unidad.clone());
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
        if registro < RESERVADOS || registro == NINGUNA {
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
            return Some((castigo, 0, Reverse(self.fecha[registro as usize] as i64)));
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
            Reverse(self.fecha[registro as usize] as i64),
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
            let pliegue = plegado(parte);
            actual = self
                .entradas
                .par_iter()
                .enumerate()
                .find_first(|(i, e)| {
                    e.padre == padre
                        && e.registro != NINGUNA
                        && self.pliegue(*i) == pliegue
                        && self.nombre(*i as u32).to_lowercase() == buscado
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
                    && e.registro != NINGUNA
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
                    && e.registro != NINGUNA
                    && !self.carpeta[e.registro as usize]
                    && self.principal[e.registro as usize] == *i as u32
            })
            .map(|(i, e)| (i as u32, self.asignado.en(e.registro as usize)))
            .collect();
        mayores(archivos, limite)
    }

    pub(crate) fn viva(&self, registro: u32, secuencia: u16) -> bool {
        self.existe(registro) && self.secuencia[registro as usize] == secuencia
    }

    pub(crate) fn existe(&self, registro: u32) -> bool {
        matches!(self.principal.get(registro as usize), Some(&p) if p != NINGUNA)
    }

    pub(crate) fn secuencia(&self, registro: u32) -> u16 {
        self.secuencia[registro as usize]
    }

    pub(crate) fn ruta_de(&self, registro: u32) -> Option<String> {
        self.existe(registro)
            .then(|| self.ruta(self.principal[registro as usize]))
    }

    pub(crate) fn es_carpeta_registro(&self, registro: u32) -> bool {
        self.carpeta[registro as usize]
    }

    pub(crate) fn peso(&self, registro: u32) -> u64 {
        if self.carpeta[registro as usize] {
            self.acumulado()[registro as usize]
        } else {
            self.tamano.en(registro as usize)
        }
    }

    pub(crate) fn enlaces(&self, registro: u32) -> Vec<u32> {
        let desde = self.extras.partition_point(|e| e[0] < registro);
        let mut enlaces: Vec<u32> = self.extras[desde..]
            .iter()
            .take_while(|e| e[0] == registro)
            .map(|e| e[1])
            .collect();
        if let Some(nuevas) = self.extras_nuevas.get(&registro) {
            enlaces.extend(nuevas);
        }
        if let Some(&principal) = self.principal.get(registro as usize) {
            if principal != NINGUNA {
                enlaces.push(principal);
            }
        }
        enlaces.retain(|&e| self.entradas[e as usize].registro == registro);
        enlaces.sort_unstable();
        enlaces.dedup();
        enlaces
    }

    pub(crate) fn enlace_con(&self, registro: u32, padre: u32, nombre: &str) -> Option<u32> {
        self.enlaces(registro)
            .into_iter()
            .find(|&e| self.entradas[e as usize].padre == padre && self.nombre(e) == nombre)
    }

    pub(crate) fn descendientes(&self, raices: &HashMap<u32, usize>) -> Vec<(usize, u32, String)> {
        self.entradas
            .par_iter()
            .enumerate()
            .filter(|(_, e)| e.registro != NINGUNA && e.registro != RAIZ)
            .filter_map(|(i, e)| {
                let mut padre = e.padre;
                let mut camino = Vec::new();
                for _ in 0..PROFUNDIDAD {
                    if let Some(&grupo) = raices.get(&padre) {
                        let mut partes: Vec<String> =
                            camino.iter().rev().map(|&c| self.nombre(c)).collect();
                        partes.push(self.nombre(i as u32));
                        return Some((grupo, e.registro, partes.join("\\")));
                    }
                    if padre == RAIZ {
                        return None;
                    }
                    let principal = *self.principal.get(padre as usize)?;
                    if principal == NINGUNA {
                        return None;
                    }
                    camino.push(principal);
                    padre = self.entradas[principal as usize].padre;
                }
                None
            })
            .collect()
    }

    pub(crate) fn presentes(&self, buscados: &HashMap<(u32, String), usize>) -> Vec<usize> {
        let padres: std::collections::HashSet<u32> = buscados.keys().map(|k| k.0).collect();
        self.entradas
            .par_iter()
            .enumerate()
            .filter(|(_, e)| e.registro != NINGUNA && padres.contains(&e.padre))
            .filter_map(|(i, e)| {
                buscados
                    .get(&(e.padre, self.nombre(i as u32).to_lowercase()))
                    .copied()
            })
            .collect()
    }

    fn crecer(&mut self, registro: u32) {
        let largo = registro as usize + 1;
        let faltan = largo.saturating_sub(self.principal.len());
        if faltan > 0 {
            reservar(&mut self.principal, faltan);
            reservar(&mut self.secuencia, faltan);
            reservar(&mut self.tamano.bajas, faltan);
            reservar(&mut self.asignado.bajas, faltan);
            reservar(&mut self.fecha, faltan);
            reservar(&mut self.carpeta, faltan);
            reservar(&mut self.secundaria, faltan);
            self.principal.resize(largo, NINGUNA);
            self.secuencia.resize(largo, 0);
            self.tamano.bajas.resize(largo, 0);
            self.asignado.bajas.resize(largo, 0);
            self.fecha.resize(largo, 0);
            self.carpeta.resize(largo, false);
            self.secundaria.resize(largo, false);
        }
    }

    pub(crate) fn agregar_enlace(
        &mut self,
        registro: u32,
        padre: u32,
        nombre: &str,
    ) -> Option<u32> {
        let margen = nombre.len() * 4 + 8;
        if self.detalles.len() + margen >= NOMBRE_ENTERO as usize
            || self.pliegues.len() + margen >= u32::MAX as usize
        {
            return None;
        }
        self.crecer(registro);
        reservar(&mut self.entradas, 1);
        reservar(&mut self.detalles, margen);
        reservar(&mut self.pliegues, margen);
        let entrada = self.entradas.len() as u32;
        self.entradas.push(Entrada {
            registro,
            padre,
            detalle: codificar(nombre, &mut self.detalles),
            pliegue: self.pliegues.len() as u32,
        });
        plegar(nombre, &mut self.pliegues);
        self.pliegues.push(0);
        if self.principal[registro as usize] == NINGUNA {
            self.principal[registro as usize] = entrada;
        } else {
            self.extras_nuevas
                .entry(registro)
                .or_default()
                .push(entrada);
        }
        Some(entrada)
    }

    pub(crate) fn quitar_enlace(&mut self, registro: u32, entrada: u32) {
        self.entradas[entrada as usize].registro = NINGUNA;
        self.muertas += 1;
        if self.principal[registro as usize] == entrada {
            let otra = self.enlaces(registro).first().copied();
            self.principal[registro as usize] = otra.unwrap_or(NINGUNA);
        }
    }

    pub(crate) fn quitar_registro(&mut self, registro: u32) {
        for entrada in self.enlaces(registro) {
            self.entradas[entrada as usize].registro = NINGUNA;
            self.muertas += 1;
        }
        self.extras_nuevas.remove(&registro);
        let i = registro as usize;
        self.principal[i] = NINGUNA;
        self.tamano.poner(i, 0);
        self.asignado.poner(i, 0);
        self.fecha[i] = 0;
        self.carpeta[i] = false;
        self.secundaria[i] = false;
        self.acumulado.take();
    }

    pub(crate) fn poner_al_dia(&mut self, registro: u32, actual: &Actual) -> Vec<u32> {
        self.crecer(registro);
        let i = registro as usize;
        self.secuencia[i] = actual.secuencia;
        self.carpeta[i] = actual.carpeta;
        self.fecha[i] = fecha_corta(actual.fecha);
        self.tamano.poner(i, actual.tamano);
        self.asignado.poner(i, actual.asignado);
        let antes = self.enlaces(registro);
        let mut nuevas = Vec::new();
        for (padre, nombre) in &actual.nombres {
            if self.enlace_con(registro, *padre, nombre).is_none() {
                nuevas.extend(self.agregar_enlace(registro, *padre, nombre));
            }
        }
        for entrada in antes {
            let padre = self.entradas[entrada as usize].padre;
            let sigue = actual
                .nombres
                .iter()
                .any(|(p, n)| *p == padre && *n == self.nombre(entrada));
            if !sigue {
                self.quitar_enlace(registro, entrada);
            }
        }
        self.acumulado.take();
        nuevas
    }

    pub(crate) fn revisar_secundaria(&mut self, registro: u32) -> bool {
        let i = registro as usize;
        if !self.existe(registro) || !self.carpeta[i] {
            return false;
        }
        let principal = self.principal[i];
        let padre = self.entradas[principal as usize].padre as usize;
        let nueva = self.secundaria.get(padre) == Some(&true) || self.es_secundaria(principal);
        let cambio = self.secundaria[i] != nueva;
        self.secundaria[i] = nueva;
        cambio
    }

    pub(crate) fn rehacer_secundarias(&mut self) {
        self.secundaria = self.marcar_secundarias();
    }

    fn acumulado(&self) -> &Vec<u64> {
        self.acumulado.get_or_init(|| {
            let mut suma = vec![0u64; self.principal.len()];
            for (registro, &principal) in self.principal.iter().enumerate() {
                let propio = self.asignado.en(registro);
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

fn holgado(largo: usize) -> usize {
    largo + largo / 64 + 1024
}

fn reservar<T>(lista: &mut Vec<T>, faltan: usize) {
    if lista.capacity() - lista.len() < faltan {
        lista.reserve_exact(faltan + lista.len() / 32 + 1024);
    }
}

fn fecha_corta(segundos: i64) -> u32 {
    segundos.clamp(0, u32::MAX as i64) as u32
}

pub(crate) fn es_temporal(nombre: &str) -> bool {
    nombre.starts_with('~')
        || [
            ".tmp",
            ".temp",
            ".crdownload",
            ".part",
            ".lock",
            "-wal",
            "-shm",
            "-journal",
        ]
        .iter()
        .any(|e| nombre.ends_with(e))
}

pub(crate) fn es_ruido(ruta: &str) -> bool {
    let partes: Vec<String> = ruta.split('\\').skip(1).map(str::to_lowercase).collect();
    let Some((nombre, carpetas)) = partes.split_last() else {
        return true;
    };
    let interna = carpetas
        .iter()
        .any(|c| c == "target" || SECUNDARIAS.contains(&c.as_str()));
    let del_sistema = partes
        .first()
        .is_some_and(|p| SECUNDARIAS_EN_RAIZ.contains(&p.as_str()));
    let de_programas = carpetas
        .first()
        .is_some_and(|c| c.starts_with("program files"));
    let de_configuracion =
        partes[0] == "users" && carpetas.get(2).is_some_and(|c| c.starts_with('.'));
    es_temporal(nombre) || interna || del_sistema || de_programas || de_configuracion
}

#[cfg(test)]
mod pruebas {
    use super::es_ruido;

    #[test]
    fn separa_lo_del_usuario_de_lo_que_hacen_los_programas() {
        for ruta in [
            "C:\\Program Files (x86)\\Steam\\.writable",
            "C:\\Users\\yo\\.codex\\estado.json",
            "C:\\Users\\yo\\Desktop\\app\\datos.sqlite-journal",
            "C:\\Users\\yo\\AppData\\Local\\algo.txt",
            "C:\\Windows\\algo.dll",
        ] {
            assert!(es_ruido(ruta), "{ruta}");
        }
        for ruta in [
            "C:\\Users\\yo\\Desktop\\tesis.docx",
            "C:\\Users\\yo\\Desktop\\web\\.github\\ci.yml",
            "C:\\Users\\yo\\.gitconfig",
            "D:\\Fotos",
        ] {
            assert!(!es_ruido(ruta), "{ruta}");
        }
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

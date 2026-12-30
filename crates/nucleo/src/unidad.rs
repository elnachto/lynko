use crate::diario::{Ajuste, Diario, Evento, BORRADO, CREADO, RENOMBRE_ANTES, RENOMBRE_DESPUES};
use crate::historial::{Borrado, Historial};
use crate::indice::{es_ruido, es_temporal, Indice, RAIZ};
use crate::instantanea::{self, Origen};
use crate::ntfs::{Actual, Volumen};
use crate::volumen;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PAUSA: Duration = Duration::from_millis(300);
const ENTRE_GUARDADOS: Duration = Duration::from_secs(60);
const MARGEN: i64 = 5 * 60 * 10_000_000;
const PRIMER_GUARDADO: Duration = Duration::from_secs(5);
const DE_NOMBRE: u32 = BORRADO | RENOMBRE_ANTES | RENOMBRE_DESPUES | CREADO;
const VIGENCIA: i64 = 7 * 24 * 3600 * 10_000_000;
const ATRASO_LEVE: i64 = 4 * 1024 * 1024;
pub(crate) const ATRASO_MAXIMO: i64 = 64 * 1024 * 1024;
const TOPE_POR_CARPETA: usize = 20_000;

struct Renombre {
    ruta: String,
    entrada: u32,
    secuencia: u16,
}

pub struct Unidad {
    pub indice: Indice,
    pub historial: Historial,
    pub aviso: Option<String>,
    renombres: HashMap<u32, Renombre>,
}

#[derive(Clone, Default)]
pub struct Opciones {
    pub datos: Option<PathBuf>,
    pub ajustar: bool,
    pub reindexar: bool,
}

pub struct Apertura {
    pub unidad: Arc<RwLock<Unidad>>,
    pub vigia: Option<Vigia>,
    pub sin_diario: Option<io::Error>,
    pub desde: Option<i64>,
    pub recuperados: usize,
    pub ajuste: Option<Ajuste>,
    pub guardado: bool,
}

pub struct Vigia {
    parar: Arc<AtomicBool>,
    hilo: Option<JoinHandle<()>>,
}

impl Drop for Vigia {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::Relaxed);
        if let Some(hilo) = self.hilo.take() {
            let _ = hilo.join();
        }
    }
}

pub(crate) struct Archivos {
    borrados: PathBuf,
    estado: PathBuf,
    pub(crate) indice: PathBuf,
}

impl Archivos {
    pub(crate) fn de(origen: &str, datos: Option<&Path>) -> Option<Archivos> {
        let letra = volumen::letra_de_unidad(origen)?;
        let datos = datos?;
        Some(Archivos {
            borrados: datos.join(format!("{letra}.borrados")),
            estado: datos.join(format!("{letra}.estado")),
            indice: datos.join(format!("{letra}.indice")),
        })
    }
}

struct Guardado {
    indice: Indice,
    origen: Origen,
    pendientes: Vec<u32>,
}

fn leer_guardado(ruta: &Path, nombre: &str, diario: &Diario) -> Option<Guardado> {
    let origen = instantanea::abrir(ruta).ok()?.origen;
    let vigente = origen.diario == diario.id
        && origen.posicion >= diario.primero
        && origen.posicion <= diario.posicion
        && diario.posicion - origen.posicion <= ATRASO_MAXIMO
        && (0..VIGENCIA).contains(&(ahora() - origen.escaneo));
    if !vigente {
        return None;
    }
    let (indice, pendientes) = Indice::leer(ruta).ok()?;
    (indice.unidad() == nombre && !indice.desgastado()).then_some(Guardado {
        indice,
        origen,
        pendientes,
    })
}

impl Unidad {
    pub fn nueva(indice: Indice, historial: Historial) -> Self {
        Unidad {
            indice,
            historial,
            aviso: None,
            renombres: HashMap::new(),
        }
    }

    pub fn abrir(origen: &str, opciones: &Opciones) -> io::Result<Apertura> {
        let nombre = match volumen::letra_de_unidad(origen) {
            Some(letra) => format!("{letra}:"),
            None => origen.to_string(),
        };
        let lector = volumen::abrir(origen)?;
        let mut diario = Diario::abrir(origen, opciones.ajustar);
        let archivos = Archivos::de(origen, opciones.datos.as_deref());
        let previo = match (&diario, &archivos) {
            (Ok(diario), Some(archivos)) if !opciones.reindexar => {
                leer_guardado(&archivos.indice, &nombre, diario)
            }
            _ => None,
        };
        let guardado = previo.is_some();
        let escaneo = previo.as_ref().map_or_else(ahora, |p| p.origen.escaneo);
        let posicion_guardada = previo.as_ref().map(|p| p.origen.posicion);
        let (indice, mut pendientes) = match previo {
            Some(previo) => (previo.indice, previo.pendientes),
            None => (Indice::construir(&nombre, lector)?, Vec::new()),
        };

        let historial = Historial::cargar(archivos.as_ref().map(|a| a.borrados.clone()))?;
        let mut unidad = Unidad::nueva(indice, historial);
        let mut recuperados = 0;
        let mut desde = None;
        let mut recientes = Vec::new();
        let mut consulta = None;

        if let Ok(diario) = &mut diario {
            let mut volumen = Volumen::abrir(volumen::abrir(origen)?)?;
            let fin = diario.posicion;
            diario.posicion = posicion_guardada
                .or_else(|| {
                    leer_estado(&archivos.as_ref()?.estado, diario.id)
                        .filter(|&p| p >= diario.primero && p <= fin)
                })
                .unwrap_or(diario.primero);
            let corte = ahora() - MARGEN;
            let conocidos = unidad.historial.nombres();
            let mut eventos = Vec::new();
            let mut cambiados: BTreeSet<u32> = pendientes.drain(..).collect();
            while diario.posicion < fin {
                let antes = diario.posicion;
                for e in diario.leer()? {
                    desde.get_or_insert(e.fecha / 10_000_000 - 11_644_473_600);
                    if guardado {
                        if e.motivo & BORRADO == 0 && e.registro != RAIZ {
                            cambiados.insert(e.registro);
                        }
                        if e.motivo & DE_NOMBRE != 0 {
                            eventos.push(e);
                        }
                        continue;
                    }
                    if e.fecha >= corte {
                        recientes.push(e.clone());
                    }
                    if util(&e, &conocidos) {
                        eventos.push(e);
                    }
                }
                if diario.posicion <= antes {
                    break;
                }
            }
            let habia = unidad.historial.cantidad();
            if guardado {
                let actuales = cambiados
                    .into_iter()
                    .filter_map(|r| Some((r, volumen.consultar(r)?)))
                    .collect();
                pendientes = unidad.aplicar(&eventos, actuales).into_iter().collect();
            }
            unidad.recuperar(&eventos);
            recuperados = unidad.historial.cantidad().saturating_sub(habia);
            unidad.historial.guardar()?;
            consulta = Some(volumen);
        }

        let ajuste = diario.as_ref().ok().and_then(|d| d.ajuste);
        let unidad = Arc::new(RwLock::new(unidad));
        let (vigia, sin_diario) = match (diario, consulta) {
            (Ok(diario), Some(consulta)) => {
                let vigia = Vigia::iniciar(Ronda {
                    unidad: Arc::clone(&unidad),
                    diario,
                    consulta,
                    archivos,
                    escaneo,
                    posicion_guardada,
                    eventos: recientes,
                    pendientes: pendientes.into_iter().collect(),
                });
                (Some(vigia), None)
            }
            (Err(e), _) => (None, Some(e)),
            _ => (None, None),
        };
        Ok(Apertura {
            unidad,
            vigia,
            sin_diario,
            desde,
            recuperados,
            ajuste,
            guardado,
        })
    }

    pub fn recuperar(&mut self, eventos: &[Evento]) -> usize {
        let mut carpetas: HashMap<(u32, u16), (u32, u16, &str)> = HashMap::new();
        for e in eventos.iter().filter(|e| e.carpeta) {
            if e.motivo & RENOMBRE_ANTES == 0 {
                carpetas.insert(
                    (e.registro, e.secuencia),
                    (e.padre, e.padre_secuencia, &e.nombre),
                );
            }
        }
        let mut conocidas: HashMap<(u32, u16), Option<String>> = HashMap::new();
        let mut ruta = |indice: &Indice, e: &Evento| -> Option<String> {
            let clave = (e.padre, e.padre_secuencia);
            let base = conocidas
                .entry(clave)
                .or_insert_with(|| resolver(indice, &carpetas, clave))
                .as_ref()?;
            Some(format!("{base}\\{}", e.nombre))
        };

        let mut candidatos: Vec<(Borrado, &Evento)> = Vec::new();
        let mut antes: HashMap<(u32, u16), &Evento> = HashMap::new();
        let mut creados: Vec<(String, i64)> = Vec::new();
        let mut vistos = HashSet::new();
        for e in eventos {
            let clave = (e.registro, e.secuencia);
            if e.motivo & BORRADO != 0 {
                if !vistos.insert(clave) {
                    continue;
                }
                if let Some(ruta) = ruta(&self.indice, e).filter(|r| !es_ruido(r)) {
                    candidatos.push((
                        Borrado {
                            fecha: e.fecha,
                            papelera: false,
                            carpeta: e.carpeta,
                            tamano: None,
                            ruta,
                        },
                        e,
                    ));
                }
            } else if e.motivo & RENOMBRE_ANTES != 0 {
                antes.insert(clave, e);
            } else if e.motivo & (RENOMBRE_DESPUES | CREADO) != 0 {
                let previo = antes.remove(&clave);
                let Some(nueva) = ruta(&self.indice, e) else {
                    continue;
                };
                if !es_descarte(&nueva) {
                    creados.push((nueva, e.fecha));
                    continue;
                }
                let Some((vieja, previo)) = previo.and_then(|p| Some((ruta(&self.indice, p)?, p)))
                else {
                    continue;
                };
                if !es_ruido(&vieja) {
                    let viva = self.indice.viva(e.registro, e.secuencia);
                    candidatos.push((
                        Borrado {
                            fecha: e.fecha,
                            papelera: es_papelera(&nueva),
                            carpeta: e.carpeta,
                            tamano: viva.then(|| self.indice.peso(e.registro)),
                            ruta: vieja,
                        },
                        previo,
                    ));
                }
            }
        }

        let buscados: HashMap<(u32, String), usize> = candidatos
            .iter()
            .enumerate()
            .filter(|(_, (_, e))| self.indice.viva(e.padre, e.padre_secuencia))
            .map(|(i, (_, e))| ((e.padre, e.nombre.to_lowercase()), i))
            .collect();
        let presentes: HashSet<(u32, String)> = self
            .indice
            .presentes(&buscados)
            .into_iter()
            .map(|i| {
                let e = candidatos[i].1;
                (e.padre, e.nombre.to_lowercase())
            })
            .collect();
        candidatos.retain(|(_, e)| !presentes.contains(&(e.padre, e.nombre.to_lowercase())));

        let raices: HashMap<u32, usize> = candidatos
            .iter()
            .enumerate()
            .filter(|(_, (b, e))| {
                b.papelera && b.carpeta && self.indice.viva(e.registro, e.secuencia)
            })
            .map(|(i, (_, e))| (e.registro, i))
            .collect();
        let mut dentro = Vec::new();
        if !raices.is_empty() {
            for (grupo, registro, relativa) in self.indice.descendientes(&raices) {
                dentro.push(self.heredar(&candidatos[grupo].0, registro, &relativa));
            }
        }

        for (ruta, fecha) in creados {
            self.historial.volvio(&ruta, fecha);
        }
        candidatos
            .into_iter()
            .map(|(b, _)| b)
            .chain(dentro)
            .filter(|b| !es_ruido(&b.ruta))
            .filter(|b| self.historial.anotar(b.clone()))
            .count()
    }

    fn heredar(&self, padre: &Borrado, registro: u32, relativa: &str) -> Borrado {
        let carpeta = self.indice.es_carpeta_registro(registro);
        Borrado {
            fecha: padre.fecha,
            papelera: padre.papelera,
            carpeta,
            tamano: (!carpeta).then(|| self.indice.peso(registro)),
            ruta: format!("{}\\{relativa}", padre.ruta),
        }
    }

    pub fn aplicar(&mut self, eventos: &[Evento], actuales: HashMap<u32, Actual>) -> BTreeSet<u32> {
        let mut quitados: HashMap<u32, u16> = HashMap::new();
        let mut rehacer = false;
        let ultima = eventos.last().map_or_else(ahora, |e| e.fecha);

        for e in eventos {
            if e.registro == RAIZ {
                continue;
            }
            let viva = self.indice.viva(e.registro, e.secuencia);
            if e.motivo & BORRADO != 0 {
                quitados.insert(e.registro, e.secuencia);
                self.renombres.remove(&e.registro);
                if viva {
                    if let Some(ruta) = self.indice.ruta_de(e.registro).filter(|r| !es_ruido(r)) {
                        self.historial.anotar(Borrado {
                            fecha: e.fecha,
                            papelera: false,
                            carpeta: e.carpeta,
                            tamano: (!e.carpeta).then(|| self.indice.peso(e.registro)),
                            ruta,
                        });
                    }
                    self.indice.quitar_registro(e.registro);
                }
            } else if e.motivo & RENOMBRE_ANTES != 0 {
                if !viva {
                    continue;
                }
                if let Some(entrada) = self.indice.enlace_con(e.registro, e.padre, &e.nombre) {
                    self.renombres.insert(
                        e.registro,
                        Renombre {
                            ruta: self.indice.ruta(entrada),
                            entrada,
                            secuencia: e.secuencia,
                        },
                    );
                }
            } else if e.motivo & RENOMBRE_DESPUES != 0 {
                let Some(previo) = self.renombres.remove(&e.registro) else {
                    continue;
                };
                if viva && previo.secuencia == e.secuencia {
                    self.renombrar(e, previo);
                    rehacer |= e.carpeta && self.indice.revisar_secundaria(e.registro);
                }
            }
        }

        let mut despues = BTreeSet::new();
        let mut carpetas_nuevas = Vec::new();
        for (registro, actual) in actuales {
            if quitados.get(&registro) == Some(&actual.secuencia) {
                continue;
            }
            let existia = self.indice.existe(registro);
            if existia && self.indice.secuencia(registro) != actual.secuencia {
                despues.insert(registro);
                continue;
            }
            let nuevas = self.indice.poner_al_dia(registro, &actual);
            if actual.carpeta && !nuevas.is_empty() {
                carpetas_nuevas.push((registro, existia));
            }
            for entrada in nuevas {
                let ruta = self.indice.ruta(entrada);
                self.historial.volvio(&ruta, ultima);
            }
        }
        loop {
            let mut cambio = false;
            for &(registro, existia) in &carpetas_nuevas {
                if self.indice.revisar_secundaria(registro) {
                    cambio = true;
                    rehacer |= existia;
                }
            }
            if !cambio {
                break;
            }
        }
        if rehacer {
            self.indice.rehacer_secundarias();
        }
        despues
    }

    fn renombrar(&mut self, e: &Evento, previo: Renombre) {
        let nueva = match self.indice.enlace_con(e.registro, e.padre, &e.nombre) {
            Some(entrada) => entrada,
            None => match self.indice.agregar_enlace(e.registro, e.padre, &e.nombre) {
                Some(entrada) => entrada,
                None => return,
            },
        };
        if nueva != previo.entrada {
            self.indice.quitar_enlace(e.registro, previo.entrada);
        }
        let ruta = self.indice.ruta(nueva);
        if !es_descarte(&ruta) {
            self.historial.volvio(&ruta, e.fecha);
            return;
        }
        if es_ruido(&previo.ruta) {
            return;
        }
        let borrado = Borrado {
            fecha: e.fecha,
            papelera: es_papelera(&ruta),
            carpeta: e.carpeta,
            tamano: Some(self.indice.peso(e.registro)),
            ruta: previo.ruta,
        };
        if e.carpeta {
            let raices = HashMap::from([(e.registro, 0)]);
            for (_, registro, relativa) in self
                .indice
                .descendientes(&raices)
                .into_iter()
                .take(TOPE_POR_CARPETA)
            {
                let hijo = self.heredar(&borrado, registro, &relativa);
                if !es_ruido(&hijo.ruta) {
                    self.historial.anotar(hijo);
                }
            }
        }
        self.historial.anotar(borrado);
    }
}

fn util(e: &Evento, conocidos: &HashSet<String>) -> bool {
    if e.carpeta {
        return e.motivo & (BORRADO | RENOMBRE_ANTES | RENOMBRE_DESPUES | CREADO) != 0;
    }
    if e.motivo & (RENOMBRE_ANTES | RENOMBRE_DESPUES) != 0 {
        return true;
    }
    let nombre = e.nombre.to_lowercase();
    if e.motivo & BORRADO != 0 {
        return !es_temporal(&nombre);
    }
    e.motivo & CREADO != 0 && conocidos.contains(&nombre)
}

fn resolver(
    indice: &Indice,
    carpetas: &HashMap<(u32, u16), (u32, u16, &str)>,
    mut clave: (u32, u16),
) -> Option<String> {
    let mut partes: Vec<&str> = Vec::new();
    for _ in 0..512 {
        if clave.0 == RAIZ || indice.viva(clave.0, clave.1) {
            let mut ruta = indice.ruta_de(clave.0)?;
            for parte in partes.iter().rev() {
                ruta.push('\\');
                ruta.push_str(parte);
            }
            return Some(ruta);
        }
        let (padre, secuencia, nombre) = carpetas.get(&clave)?;
        partes.push(nombre);
        clave = (*padre, *secuencia);
    }
    None
}

fn primera_carpeta(ruta: &str) -> String {
    ruta.split('\\').nth(1).unwrap_or("").to_lowercase()
}

fn es_papelera(ruta: &str) -> bool {
    primera_carpeta(ruta) == "$recycle.bin"
}

fn es_descarte(ruta: &str) -> bool {
    es_papelera(ruta) || primera_carpeta(ruta) == "$extend"
}

fn ahora() -> i64 {
    let segundos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    (segundos + 11_644_473_600) * 10_000_000
}

fn leer_estado(archivo: &Path, id: u64) -> Option<i64> {
    let texto = fs::read_to_string(archivo).ok()?;
    let (guardado, posicion) = texto.trim().split_once(' ')?;
    (guardado.parse::<u64>().ok()? == id)
        .then(|| posicion.parse().ok())
        .flatten()
}

struct Ronda {
    unidad: Arc<RwLock<Unidad>>,
    diario: Diario,
    consulta: Volumen<File>,
    archivos: Option<Archivos>,
    escaneo: i64,
    posicion_guardada: Option<i64>,
    eventos: Vec<Evento>,
    pendientes: BTreeSet<u32>,
}

impl Ronda {
    fn aplicar(&mut self) {
        if self.eventos.is_empty() && self.pendientes.is_empty() {
            return;
        }
        let mut cambiados = std::mem::take(&mut self.pendientes);
        cambiados.extend(
            self.eventos
                .iter()
                .filter(|e| e.motivo & BORRADO == 0 && e.registro != RAIZ)
                .map(|e| e.registro),
        );
        let actuales = cambiados
            .into_iter()
            .filter_map(|r| Some((r, self.consulta.consultar(r)?)))
            .collect();
        if let Ok(mut unidad) = self.unidad.write() {
            self.pendientes = unidad.aplicar(&self.eventos, actuales);
            if unidad.historial.hay_pendientes() {
                if let Err(e) = unidad.historial.guardar() {
                    unidad.aviso = Some(format!("no se pudo guardar el historial: {e}"));
                }
            }
        }
        self.eventos.clear();
    }

    fn atraso(&self) -> i64 {
        self.posicion_guardada
            .map_or(i64::MAX, |p| self.diario.posicion - p)
    }

    fn guardar_indice(&mut self) {
        let Some(archivos) = &self.archivos else {
            return;
        };
        let origen = Origen {
            diario: self.diario.id,
            posicion: self.diario.posicion,
            escaneo: self.escaneo,
        };
        let pendientes: Vec<u32> = self.pendientes.iter().copied().collect();
        let resultado = match self.unidad.read() {
            Ok(unidad) => unidad.indice.guardar(&archivos.indice, origen, &pendientes),
            Err(_) => return,
        };
        match resultado {
            Ok(()) => self.posicion_guardada = Some(origen.posicion),
            Err(e) => {
                if let Ok(mut unidad) = self.unidad.write() {
                    unidad.aviso = Some(format!("no se pudo guardar el índice: {e}"));
                }
            }
        }
    }

    fn guardar_estado(&self) {
        if let Some(archivos) = &self.archivos {
            let texto = format!("{} {}", self.diario.id, self.diario.posicion);
            let _ = fs::write(&archivos.estado, texto);
        }
    }

    fn vigilar(mut self, parar: &AtomicBool) {
        let mut revision = Instant::now();
        let mut estado = self.diario.posicion;
        let mut espera = PRIMER_GUARDADO;
        loop {
            self.aplicar();
            if parar.load(Ordering::Relaxed) {
                if self.atraso() > ATRASO_LEVE {
                    self.guardar_indice();
                }
                self.guardar_estado();
                return;
            }
            if revision.elapsed() >= espera {
                if self.atraso() > ATRASO_MAXIMO / 2 {
                    self.guardar_indice();
                }
                if self.diario.posicion != estado {
                    self.guardar_estado();
                    estado = self.diario.posicion;
                }
                espera = ENTRE_GUARDADOS;
                revision = Instant::now();
            }
            match self.diario.leer() {
                Ok(eventos) => self.eventos = eventos,
                Err(e) => {
                    if let Ok(mut unidad) = self.unidad.write() {
                        unidad.aviso = Some(format!("dejó de actualizarse, reinicia Lynko: {e}"));
                    }
                    return;
                }
            }
            if self.eventos.is_empty() {
                std::thread::sleep(PAUSA);
            }
        }
    }
}

impl Vigia {
    fn iniciar(ronda: Ronda) -> Vigia {
        let parar = Arc::new(AtomicBool::new(false));
        let senal = Arc::clone(&parar);
        Vigia {
            parar,
            hilo: Some(std::thread::spawn(move || ronda.vigilar(&senal))),
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::ntfs::{Datos, Ficha, Lote};

    const PAPELERA: u32 = 40;
    const DOCUMENTOS: u32 = 50;

    fn unidad() -> Unidad {
        let mut lote = Lote::default();
        for (registro, padre, nombre, carpeta) in [
            (5, 5, ".", true),
            (39, 5, "$Recycle.Bin", true),
            (PAPELERA, 39, "S-1-5-21", true),
            (45, 5, "Windows", true),
            (DOCUMENTOS, 5, "Documentos", true),
            (51, DOCUMENTOS, "informe.docx", false),
            (52, DOCUMENTOS, "Fotos", true),
            (53, 52, "perro.jpg", false),
            (54, 45, "sistema.dll", false),
        ] {
            lote.agregar_enlace(registro, padre, nombre);
            lote.fichas.push(Ficha {
                registro,
                fecha: 0,
                carpeta,
                secuencia: 1,
            });
            if !carpeta {
                lote.datos.push(Datos {
                    registro,
                    tamano: 100,
                    asignado: 4096,
                });
            }
        }
        let indice = Indice::desde_lotes("C:", 60, 0, vec![lote]).unwrap();
        Unidad::nueva(indice, Historial::default())
    }

    fn evento(motivo: u32, registro: u32, padre: u32, nombre: &str, fecha: i64) -> Evento {
        Evento {
            registro,
            secuencia: 1,
            padre,
            padre_secuencia: 1,
            fecha,
            motivo,
            carpeta: !nombre.contains('.') && registro != 53,
            nombre: nombre.to_string(),
        }
    }

    fn mover(registro: u32, de: (u32, &str), a: (u32, &str), fecha: i64) -> [Evento; 2] {
        [
            evento(RENOMBRE_ANTES, registro, de.0, de.1, fecha),
            evento(RENOMBRE_DESPUES, registro, a.0, a.1, fecha),
        ]
    }

    fn rutas(u: &Unidad) -> Vec<String> {
        let mut rutas: Vec<String> = u
            .historial
            .buscar("", 100)
            .1
            .iter()
            .map(|b| b.ruta.clone())
            .collect();
        rutas.sort();
        rutas
    }

    fn actual(secuencia: u16, padre: u32, nombre: &str) -> Actual {
        Actual {
            carpeta: false,
            secuencia,
            fecha: 9,
            tamano: 7,
            asignado: 0,
            nombres: vec![(padre, nombre.to_string())],
        }
    }

    #[test]
    fn recuerda_un_borrado_y_lo_quita_del_indice() {
        let mut u = unidad();
        let e = [evento(BORRADO, 51, DOCUMENTOS, "informe.docx", 10)];
        u.aplicar(&e, HashMap::new());
        assert_eq!(u.indice.buscar("informe", 9).total, 0);
        let hallado = u.historial.buscar("informe", 9).1[0].clone();
        assert_eq!(hallado.ruta, "C:\\Documentos\\informe.docx");
        assert_eq!((hallado.tamano, hallado.papelera), (Some(100), false));
    }

    #[test]
    fn carpeta_a_la_papelera_y_de_vuelta() {
        let mut u = unidad();
        u.aplicar(
            &mover(52, (DOCUMENTOS, "Fotos"), (PAPELERA, "$RABC"), 10),
            HashMap::new(),
        );
        assert_eq!(
            rutas(&u),
            ["C:\\Documentos\\Fotos", "C:\\Documentos\\Fotos\\perro.jpg"]
        );
        assert!(u.historial.buscar("perro", 1).1[0].papelera);
        u.aplicar(
            &mover(52, (PAPELERA, "$RABC"), (DOCUMENTOS, "Fotos"), 20),
            HashMap::new(),
        );
        assert!(rutas(&u).is_empty());
        let perro = u.indice.buscar("perro", 1).mejores[0].entrada;
        assert_eq!(u.indice.ruta(perro), "C:\\Documentos\\Fotos\\perro.jpg");
    }

    #[test]
    fn guardar_desde_un_editor_no_cuenta_como_borrado() {
        let mut u = unidad();
        let mut eventos = mover(
            51,
            (DOCUMENTOS, "informe.docx"),
            (DOCUMENTOS, "~WRL01.tmp"),
            10,
        )
        .to_vec();
        eventos.push(evento(BORRADO, 51, DOCUMENTOS, "~WRL01.tmp", 11));
        u.aplicar(
            &eventos,
            HashMap::from([(58, actual(3, DOCUMENTOS, "informe.docx"))]),
        );
        assert!(rutas(&u).is_empty());
        assert_eq!(u.indice.buscar("informe", 9).total, 1);
        assert_eq!(u.indice.buscar("wrl01", 9).total, 0);
    }

    #[test]
    fn registro_reutilizado_espera_a_su_borrado() {
        let mut u = unidad();
        let nuevo = || HashMap::from([(51, actual(2, DOCUMENTOS, "otro.txt"))]);
        let faltan = u.aplicar(&[], nuevo());
        assert!(faltan.contains(&51));
        let e = [evento(BORRADO, 51, DOCUMENTOS, "informe.docx", 10)];
        assert!(u.aplicar(&e, nuevo()).is_empty());
        assert_eq!(rutas(&u), ["C:\\Documentos\\informe.docx"]);
        assert_eq!(u.indice.buscar("otro", 9).total, 1);
        u.aplicar(&e, HashMap::new());
        assert_eq!(u.indice.buscar("otro", 9).total, 1);
    }

    #[test]
    fn ignora_lo_del_sistema() {
        let mut u = unidad();
        u.aplicar(
            &[evento(BORRADO, 54, 45, "sistema.dll", 10)],
            HashMap::new(),
        );
        assert!(rutas(&u).is_empty());
        assert_eq!(u.indice.buscar("sistema", 9).total, 0);
    }

    #[test]
    fn recupera_borrados_anteriores_del_diario() {
        let mut u = unidad();
        let mut eventos = vec![
            evento(BORRADO, 71, 70, "tesis.pdf", 1),
            evento(BORRADO, 70, DOCUMENTOS, "Viejos", 2),
            evento(BORRADO, 72, DOCUMENTOS, "informe.docx", 3),
            evento(BORRADO, 73, 999, "perdido.txt", 4),
        ];
        eventos.extend(mover(
            74,
            (DOCUMENTOS, "nota.txt"),
            (PAPELERA, "$R1.txt"),
            5,
        ));
        assert_eq!(u.recuperar(&eventos), 3);
        assert_eq!(
            rutas(&u),
            [
                "C:\\Documentos\\Viejos",
                "C:\\Documentos\\Viejos\\tesis.pdf",
                "C:\\Documentos\\nota.txt"
            ]
        );
        assert_eq!(u.recuperar(&eventos), 0);
    }

    #[test]
    fn el_indice_guardado_sigue_funcionando() {
        let ruta = std::env::temp_dir().join(format!("lynko-{}.indice", std::process::id()));
        let origen = Origen {
            diario: 7,
            posicion: 99,
            escaneo: 5,
        };
        let mut u = unidad();
        let mut grande = actual(1, DOCUMENTOS, "Película Ñ.mkv");
        grande.tamano = 9_000_000_000;
        grande.asignado = 9_000_001_536;
        grande.nombres.push((52, "otro nombre.mkv".to_string()));
        u.aplicar(&[], HashMap::from([(58, grande)]));
        u.indice.guardar(&ruta, origen, &[3, 4]).unwrap();
        assert_eq!(instantanea::abrir(&ruta).unwrap().origen, origen);

        let (indice, pendientes) = Indice::leer(&ruta).unwrap();
        assert_eq!(pendientes, [3, 4]);
        let mut v = Unidad::nueva(indice, Historial::default());
        assert_eq!(v.indice.cantidad(), u.indice.cantidad());
        let hallado = v.indice.buscar("pelicula", 1).mejores[0].entrada;
        assert_eq!(v.indice.ruta(hallado), "C:\\Documentos\\Película Ñ.mkv");
        assert_eq!(v.indice.tamano(hallado), 9_000_000_000);
        assert_eq!(v.indice.ocupado(hallado), 9_000_001_536);
        let e = [evento(BORRADO, 58, DOCUMENTOS, "Película Ñ.mkv", 10)];
        v.aplicar(&e, HashMap::new());
        assert_eq!(v.indice.buscar("mkv", 9).total, 0);

        let mut bytes = fs::read(&ruta).unwrap();
        let medio = bytes.len() / 2;
        bytes[medio] ^= 1;
        fs::write(&ruta, &bytes).unwrap();
        assert!(Indice::leer(&ruta).is_err());
        fs::write(&ruta, &bytes[..medio]).unwrap();
        assert!(Indice::leer(&ruta).is_err());
        fs::remove_file(&ruta).unwrap();
    }
}

use crate::diario::Diario;
use crate::instantanea;
use crate::unidad::{Apertura, Archivos, Opciones, Unidad, Vigia, ATRASO_MAXIMO};
use std::io;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

struct Abierto {
    unidad: Arc<RwLock<Unidad>>,
    vigia: Option<Vigia>,
}

struct Interior {
    abierto: Option<Abierto>,
    usado: Instant,
    revisado: Instant,
}

pub struct Disco {
    origen: String,
    opciones: Opciones,
    interior: Mutex<Interior>,
}

impl Disco {
    pub fn abrir(origen: &str, opciones: &Opciones) -> io::Result<(Disco, Apertura)> {
        let mut apertura = Unidad::abrir(origen, opciones)?;
        let disco = Disco {
            origen: origen.to_string(),
            opciones: Opciones {
                reindexar: false,
                ajustar: false,
                ..opciones.clone()
            },
            interior: Mutex::new(Interior {
                abierto: Some(Abierto {
                    unidad: Arc::clone(&apertura.unidad),
                    vigia: apertura.vigia.take(),
                }),
                usado: Instant::now(),
                revisado: Instant::now(),
            }),
        };
        Ok((disco, apertura))
    }

    fn despertar(&self, interior: &mut Interior) -> io::Result<Arc<RwLock<Unidad>>> {
        if let Some(abierto) = &interior.abierto {
            return Ok(Arc::clone(&abierto.unidad));
        }
        let apertura = Unidad::abrir(&self.origen, &self.opciones)?;
        interior.abierto = Some(Abierto {
            unidad: Arc::clone(&apertura.unidad),
            vigia: apertura.vigia,
        });
        Ok(apertura.unidad)
    }

    pub fn usar(&self) -> io::Result<Arc<RwLock<Unidad>>> {
        let mut interior = self
            .interior
            .lock()
            .map_err(|_| io::Error::other("el disco quedó bloqueado"))?;
        interior.usado = Instant::now();
        self.despertar(&mut interior)
    }

    pub fn reposar(&self, tras: Duration) {
        let Ok(mut interior) = self.interior.lock() else {
            return;
        };
        let puede = interior
            .abierto
            .as_ref()
            .is_some_and(|a| a.vigia.is_some() && Arc::strong_count(&a.unidad) <= 2);
        if puede && self.opciones.datos.is_some() && interior.usado.elapsed() >= tras {
            interior.abierto = None;
            interior.revisado = Instant::now();
        }
    }

    pub fn mantener(&self, cada: Duration) {
        let Ok(mut interior) = self.interior.lock() else {
            return;
        };
        if interior.abierto.is_some() || interior.revisado.elapsed() < cada {
            return;
        }
        interior.revisado = Instant::now();
        let Some(archivos) = Archivos::de(&self.origen, self.opciones.datos.as_deref()) else {
            return;
        };
        let atrasado = match (
            instantanea::abrir(&archivos.indice),
            Diario::abrir(&self.origen, false),
        ) {
            (Ok(lectura), Ok(diario)) => {
                diario.posicion - lectura.origen.posicion > ATRASO_MAXIMO / 2
            }
            _ => false,
        };
        if atrasado && self.despertar(&mut interior).is_ok() {
            interior.abierto = None;
        }
    }

    pub fn en_reposo(&self) -> bool {
        self.interior.lock().is_ok_and(|i| i.abierto.is_none())
    }
}

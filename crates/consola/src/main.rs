use lynko_nucleo::{volumen, Ajuste, Apertura, Disco, Historial, Indice, Opciones};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LIMITE: usize = 20;
const SIN_AJUSTES: &str = "--sin-ajustes";
const REINDEXAR: &str = "--reindexar";
const REPOSO: Duration = Duration::from_secs(60);

fn main() -> ExitCode {
    let mut origenes: Vec<String> = std::env::args().skip(1).collect();
    let opciones = Opciones {
        datos: carpeta_de_datos(),
        ajustar: !origenes.iter().any(|a| a == SIN_AJUSTES),
        reindexar: origenes.iter().any(|a| a == REINDEXAR),
    };
    origenes.retain(|a| a != SIN_AJUSTES && a != REINDEXAR);
    if origenes.is_empty() {
        origenes = volumen::unidades();
    }

    let reloj = Instant::now();
    let cargas: Vec<_> = std::thread::scope(|ambito| {
        let hilos: Vec<_> = origenes
            .iter()
            .map(|origen| ambito.spawn(|| cargar(origen, &opciones)))
            .collect();
        hilos.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let mut discos = Vec::new();
    for (origen, carga) in origenes.iter().zip(cargas) {
        match carga {
            Ok((disco, apertura)) => {
                presentar(&apertura);
                discos.push(disco);
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                eprintln!("{origen} necesita permisos: abre la terminal como administrador.");
            }
            Err(e) => eprintln!("{origen} no se pudo indexar: {e}"),
        }
    }
    if discos.is_empty() {
        return ExitCode::FAILURE;
    }

    println!("Listo en {:.2} s\n", reloj.elapsed().as_secs_f64());
    ayuda();
    let discos = Arc::new(discos);
    let cuidados = Arc::clone(&discos);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(5));
        for disco in cuidados.iter() {
            disco.reposar(REPOSO);
            disco.mantener(REPOSO);
        }
    });
    let mut linea = String::new();
    loop {
        print!("\n> ");
        let _ = io::stdout().flush();
        linea.clear();
        match io::stdin().lock().read_line(&mut linea) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let texto = linea.trim();
        let (orden, resto) = texto.split_once(' ').unwrap_or((texto, ""));
        let resto = resto.trim();
        if orden == ":salir" {
            break;
        }
        if orden.is_empty() {
            continue;
        }
        let unidades: Vec<_> = std::thread::scope(|ambito| {
            let hilos: Vec<_> = discos
                .iter()
                .map(|disco| ambito.spawn(|| disco.usar()))
                .collect();
            hilos.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for error in unidades.iter().filter_map(|u| u.as_ref().err()) {
            println!("Aviso: un disco no se pudo leer: {error}");
        }
        let unidades: Vec<_> = unidades.into_iter().flatten().collect();
        for unidad in &unidades {
            if let Some(aviso) = unidad.write().ok().and_then(|mut u| u.aviso.take()) {
                println!("Aviso: {aviso}");
            }
        }
        let abiertas: Vec<_> = unidades.iter().filter_map(|u| u.read().ok()).collect();
        let indices: Vec<&Indice> = abiertas.iter().map(|u| &u.indice).collect();
        let historiales: Vec<&Historial> = abiertas.iter().map(|u| &u.historial).collect();
        match orden {
            ":ayuda" => ayuda(),
            ":grandes" => grandes(&indices),
            ":espacio" => espacio(&indices, resto.trim_matches('"')),
            ":borrados" => borrados(&historiales, resto),
            _ if orden.starts_with(':') => println!("No conozco {orden}. Prueba :ayuda"),
            _ => buscar(&indices, &historiales, texto),
        }
    }
    for disco in discos.iter() {
        disco.reposar(Duration::ZERO);
    }
    ExitCode::SUCCESS
}

fn carpeta_de_datos() -> Option<PathBuf> {
    let ruta = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Lynko");
    match std::fs::create_dir_all(&ruta) {
        Ok(()) => Some(ruta),
        Err(e) => {
            eprintln!("El historial no se guardará: {e}");
            None
        }
    }
}

fn cargar(origen: &str, opciones: &Opciones) -> io::Result<(Disco, Apertura)> {
    let reloj = Instant::now();
    let (disco, apertura) = Disco::abrir(origen, opciones)?;
    if let Ok(unidad) = apertura.unidad.read() {
        let indice = &unidad.indice;
        println!(
            "{} {} elementos en {:.2} s ({}, memoria {})",
            indice.unidad(),
            indice.cantidad(),
            reloj.elapsed().as_secs_f64(),
            if apertura.guardado {
                "índice guardado".to_string()
            } else {
                format!("MFT {}", medida(indice.bytes_mft))
            },
            medida(indice.memoria() as u64),
        );
    }
    Ok((disco, apertura))
}

fn presentar(apertura: &Apertura) {
    let Ok(unidad) = apertura.unidad.read() else {
        return;
    };
    let nombre = unidad.indice.unidad();
    if unidad.indice.danados > 0 {
        println!(
            "{nombre} {} registros ilegibles se omitieron",
            unidad.indice.danados
        );
    }
    if let Some(e) = &apertura.sin_diario {
        println!("{nombre} sin cambios en vivo ni memoria de borrados: {e}");
        if matches!(e.raw_os_error(), Some(1178 | 1179)) {
            println!("Para activarlos: fsutil usn createjournal m=268435456 a=33554432 {nombre}");
        }
        return;
    }
    match apertura.ajuste {
        Some(Ajuste::Activado) => {
            println!("{nombre} se activó el diario de cambios de Windows (hasta 256 MB de disco)")
        }
        Some(Ajuste::Ampliado) => {
            println!("{nombre} se amplió el diario de cambios de Windows a 256 MB de disco")
        }
        None => {}
    }
    print!(
        "{nombre} en vivo, {} borrados en memoria",
        unidad.historial.cantidad()
    );
    match apertura.desde {
        Some(desde) if apertura.recuperados > 0 => println!(
            " ({} recuperados del diario de Windows desde {})",
            apertura.recuperados,
            momento(desde)
        ),
        _ => println!(),
    }
}

fn ayuda() {
    println!("Escribe parte de un nombre para buscar. Ejemplo: informe redes ext:pdf");
    println!(":borrados [texto]  lo último que se borró, o lo borrado que coincide");
    println!(":espacio [ruta]    qué ocupa más dentro de una carpeta");
    println!(":grandes           los archivos que más ocupan");
    println!(":salir             cerrar");
}

fn buscar(indices: &[&Indice], historiales: &[&Historial], texto: &str) {
    let reloj = Instant::now();
    let mut total = 0;
    let mut juntos = Vec::new();
    for indice in indices {
        let resultado = indice.buscar(texto, LIMITE);
        total += resultado.total;
        juntos.extend(resultado.mejores.into_iter().map(|a| (a, *indice)));
    }
    juntos.sort_by_key(|(a, _)| a.orden);
    juntos.truncate(LIMITE);
    let tiempo = reloj.elapsed();

    for (acierto, indice) in &juntos {
        let detalle = if indice.es_carpeta(acierto.entrada) {
            "carpeta".to_string()
        } else {
            medida(indice.tamano(acierto.entrada))
        };
        println!(
            "{:>10}  {}  {}",
            detalle,
            dia(volumen::hora_local(indice.fecha(acierto.entrada))),
            indice.ruta(acierto.entrada)
        );
    }
    println!(
        "{} en {:.2} ms, buscando en {}",
        contar(total, "resultado"),
        tiempo.as_secs_f64() * 1000.0,
        indices
            .iter()
            .map(|i| i.unidad())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let perdidos: usize = historiales.iter().map(|h| h.buscar(texto, 0).0).sum();
    if perdidos > 0 {
        println!(
            "Además hay {} con ese texto. Para ver: :borrados {texto}",
            contar(perdidos, "borrado")
        );
    }
}

fn borrados(historiales: &[&Historial], texto: &str) {
    let mut total = 0;
    let mut juntos = Vec::new();
    for historial in historiales {
        let (cuantos, hallados) = historial.buscar(texto, LIMITE);
        total += cuantos;
        juntos.extend(hallados);
    }
    juntos.sort_by_key(|b| std::cmp::Reverse(b.fecha));
    juntos.truncate(LIMITE);
    for borrado in juntos {
        let detalle = match borrado.tamano {
            Some(tamano) => medida(tamano),
            None if borrado.carpeta => "carpeta".to_string(),
            None => "?".to_string(),
        };
        println!(
            "{}  {:>10}  {:<10}  {}{}",
            momento(borrado.segundos()),
            detalle,
            if borrado.papelera {
                "papelera"
            } else {
                "definitivo"
            },
            borrado.ruta,
            if borrado.carpeta { "\\" } else { "" }
        );
    }
    println!("{}", contar(total, "borrado"));
}

fn grandes(indices: &[&Indice]) {
    let mut juntos: Vec<_> = indices
        .iter()
        .flat_map(|i| i.archivos_grandes(LIMITE).into_iter().map(move |g| (g, i)))
        .collect();
    juntos.sort_by_key(|((_, tamano), _)| std::cmp::Reverse(*tamano));
    for ((entrada, tamano), indice) in juntos.into_iter().take(LIMITE) {
        println!("{:>10}  {}", medida(tamano), indice.ruta(entrada));
    }
}

fn espacio(indices: &[&Indice], ruta: &str) {
    let elegidos: Vec<&&Indice> = match ruta.split_once(':') {
        Some((letra, _)) => indices
            .iter()
            .filter(|i| i.unidad().eq_ignore_ascii_case(&format!("{letra}:")))
            .collect(),
        None => indices.iter().collect(),
    };
    let mut hallado = false;
    for indice in elegidos {
        let Some(carpeta) = indice.localizar(ruta).filter(|&c| indice.es_carpeta(c)) else {
            continue;
        };
        hallado = true;
        println!(
            "{:>10}  {}",
            medida(indice.ocupado(carpeta)),
            indice.ruta(carpeta)
        );
        for (entrada, tamano) in indice.contenido_por_tamano(carpeta, LIMITE) {
            let marca = if indice.es_carpeta(entrada) { "\\" } else { "" };
            println!(
                "{:>10}    {}{marca}",
                medida(tamano),
                indice.nombre(entrada)
            );
        }
    }
    if !hallado {
        println!("No encontré esa carpeta");
    }
}

fn contar(cantidad: usize, nombre: &str) -> String {
    format!(
        "{cantidad} {nombre}{}",
        if cantidad == 1 { "" } else { "s" }
    )
}

fn medida(bytes: u64) -> String {
    let mut valor = bytes as f64;
    for unidad in ["B", "KB", "MB", "GB"] {
        if valor < 1024.0 {
            return if unidad == "B" {
                format!("{bytes} B")
            } else {
                format!("{valor:.1} {unidad}")
            };
        }
        valor /= 1024.0;
    }
    format!("{valor:.1} TB")
}

fn momento(segundos: i64) -> String {
    let local = volumen::hora_local(segundos);
    let minutos = local.rem_euclid(86_400) / 60;
    format!("{} {:02}:{:02}", dia(local), minutos / 60, minutos % 60)
}

fn dia(segundos: i64) -> String {
    let z = segundos.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let a = yoe + era * 400 + i64::from(m <= 2);
    format!("{a:04}-{m:02}-{d:02}")
}

use lynko_nucleo::{volumen, Indice};
use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::time::Instant;

const LIMITE: usize = 20;

fn main() -> ExitCode {
    let mut origenes: Vec<String> = std::env::args().skip(1).collect();
    if origenes.is_empty() {
        origenes = volumen::unidades();
    }

    let reloj = Instant::now();
    let cargas: Vec<_> = std::thread::scope(|ambito| {
        let hilos: Vec<_> = origenes
            .iter()
            .map(|origen| ambito.spawn(move || cargar(origen)))
            .collect();
        hilos.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let mut indices = Vec::new();
    for (origen, carga) in origenes.iter().zip(cargas) {
        match carga {
            Ok(indice) => indices.push(indice),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                eprintln!("{origen} necesita permisos: abre la terminal como administrador.");
            }
            Err(e) => eprintln!("{origen} no se pudo indexar: {e}"),
        }
    }
    if indices.is_empty() {
        return ExitCode::FAILURE;
    }

    println!("Listo en {:.2} s\n", reloj.elapsed().as_secs_f64());
    ayuda();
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
        match orden {
            "" => {}
            ":salir" => break,
            ":ayuda" => ayuda(),
            ":grandes" => grandes(&indices),
            ":espacio" => espacio(&indices, resto.trim().trim_matches('"')),
            _ if orden.starts_with(':') => println!("No conozco {orden}. Prueba :ayuda"),
            _ => buscar(&indices, texto),
        }
    }
    ExitCode::SUCCESS
}

fn cargar(origen: &str) -> io::Result<Indice> {
    let unidad = match volumen::letra_de_unidad(origen) {
        Some(letra) => format!("{letra}:"),
        None => origen.to_string(),
    };
    let reloj = Instant::now();
    let indice = Indice::construir(&unidad, volumen::abrir(origen)?)?;
    println!(
        "{unidad} {} elementos en {:.2} s (MFT {}, memoria {})",
        indice.cantidad(),
        reloj.elapsed().as_secs_f64(),
        medida(indice.bytes_mft),
        medida(indice.memoria() as u64),
    );
    if indice.danados > 0 {
        println!(
            "{unidad} {} registros ilegibles se omitieron",
            indice.danados
        );
    }
    Ok(indice)
}

fn ayuda() {
    println!("Escribe parte de un nombre para buscar. Ejemplo: informe redes ext:pdf");
    println!(":espacio [ruta]   qué ocupa más dentro de una carpeta");
    println!(":grandes          los archivos que más ocupan");
    println!(":salir            cerrar");
}

fn buscar(indices: &[Indice], texto: &str) {
    let reloj = Instant::now();
    let mut total = 0;
    let mut juntos = Vec::new();
    for indice in indices {
        let resultado = indice.buscar(texto, LIMITE);
        total += resultado.total;
        juntos.extend(resultado.mejores.into_iter().map(|a| (a, indice)));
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
            dia(indice.fecha(acierto.entrada)),
            indice.ruta(acierto.entrada)
        );
    }
    println!(
        "{total} resultados en {:.2} ms, buscando en {}",
        tiempo.as_secs_f64() * 1000.0,
        indices
            .iter()
            .map(Indice::unidad)
            .collect::<Vec<_>>()
            .join(" ")
    );
}

fn grandes(indices: &[Indice]) {
    let mut juntos: Vec<_> = indices
        .iter()
        .flat_map(|i| i.archivos_grandes(LIMITE).into_iter().map(move |g| (g, i)))
        .collect();
    juntos.sort_by_key(|((_, tamano), _)| std::cmp::Reverse(*tamano));
    for ((entrada, tamano), indice) in juntos.into_iter().take(LIMITE) {
        println!("{:>10}  {}", medida(tamano), indice.ruta(entrada));
    }
}

fn espacio(indices: &[Indice], ruta: &str) {
    let elegidos: Vec<&Indice> = match ruta.split_once(':') {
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

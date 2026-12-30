pub fn plegar(texto: &str, destino: &mut Vec<u8>) {
    let mut buffer = [0u8; 4];
    for c in texto.chars() {
        if c.is_ascii() {
            destino.push(c.to_ascii_lowercase() as u8);
            continue;
        }
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        for m in c.to_lowercase() {
            if ('\u{300}'..='\u{36f}').contains(&m) {
                continue;
            }
            let base = sin_acento(m);
            destino.extend_from_slice(base.encode_utf8(&mut buffer).as_bytes());
        }
    }
}

pub fn plegado(texto: &str) -> Vec<u8> {
    let mut salida = Vec::with_capacity(texto.len());
    plegar(texto, &mut salida);
    salida
}

fn sin_acento(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        otro => otro,
    }
}

pub const SIN_DETALLE: u32 = u32::MAX;
pub const NOMBRE_ENTERO: u32 = 1 << 31;

pub fn codificar(nombre: &str, detalles: &mut Vec<u8>) -> u32 {
    let inicio = detalles.len() as u32;
    if !nombre.is_ascii() {
        detalles.extend_from_slice(&(nombre.len() as u16).to_le_bytes());
        detalles.extend_from_slice(nombre.as_bytes());
        return inicio | NOMBRE_ENTERO;
    }
    if !nombre.bytes().any(|b| b.is_ascii_uppercase()) {
        return SIN_DETALLE;
    }
    for grupo in nombre.as_bytes().chunks(8) {
        let mut mayusculas = 0u8;
        for (i, b) in grupo.iter().enumerate() {
            mayusculas |= (b.is_ascii_uppercase() as u8) << i;
        }
        detalles.push(mayusculas);
    }
    inicio
}

pub fn decodificar(pliegue: &[u8], detalles: &[u8], codigo: u32) -> String {
    if codigo == SIN_DETALLE {
        return String::from_utf8_lossy(pliegue).into_owned();
    }
    let inicio = (codigo & !NOMBRE_ENTERO) as usize;
    if codigo & NOMBRE_ENTERO != 0 {
        let largo = u16::from_le_bytes([detalles[inicio], detalles[inicio + 1]]) as usize;
        return String::from_utf8_lossy(&detalles[inicio + 2..inicio + 2 + largo]).into_owned();
    }
    let mut bytes = pliegue.to_vec();
    for (i, b) in bytes.iter_mut().enumerate() {
        if detalles[inicio + i / 8] >> (i % 8) & 1 != 0 {
            *b = b.to_ascii_uppercase();
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn el_nombre_original_se_reconstruye() {
        let mut detalles = Vec::new();
        let nombres = [
            "todo-minusculas.txt",
            "README.md",
            "Año Nuevo.PDF",
            "ABCDEFGHI",
            "日本.txt",
        ];
        let codigos: Vec<u32> = nombres
            .iter()
            .map(|n| codificar(n, &mut detalles))
            .collect();
        for (nombre, codigo) in nombres.iter().zip(codigos) {
            assert_eq!(decodificar(&plegado(nombre), &detalles, codigo), *nombre);
        }
    }

    #[test]
    fn ignora_mayusculas_y_acentos() {
        assert_eq!(plegado("Informe ÑANDÚ Álgebra"), b"informe nandu algebra");
        assert_eq!(plegado("a\u{301}rbol"), b"arbol");
    }
}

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

#[cfg(test)]
mod pruebas {
    use super::plegado;

    #[test]
    fn ignora_mayusculas_y_acentos() {
        assert_eq!(plegado("Informe ÑANDÚ Álgebra"), b"informe nandu algebra");
        assert_eq!(plegado("a\u{301}rbol"), b"arbol");
    }
}

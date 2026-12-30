pub fn fold(text: &str, target: &mut Vec<u8>) {
    let mut buffer = [0u8; 4];
    for c in text.chars() {
        if c.is_ascii() {
            target.push(c.to_ascii_lowercase() as u8);
            continue;
        }
        if ('\u{300}'..='\u{36f}').contains(&c) {
            continue;
        }
        for m in c.to_lowercase() {
            if ('\u{300}'..='\u{36f}').contains(&m) {
                continue;
            }
            let base = strip_accent(m);
            target.extend_from_slice(base.encode_utf8(&mut buffer).as_bytes());
        }
    }
}

pub fn folded(text: &str) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len());
    fold(text, &mut output);
    output
}

fn strip_accent(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        other => other,
    }
}

pub const NO_DETAIL: u32 = u32::MAX;
pub const FULL_NAME: u32 = 1 << 31;

pub fn encode(name: &str, details: &mut Vec<u8>) -> u32 {
    let start = details.len() as u32;
    if !name.is_ascii() {
        details.extend_from_slice(&(name.len() as u16).to_le_bytes());
        details.extend_from_slice(name.as_bytes());
        return start | FULL_NAME;
    }
    if !name.bytes().any(|b| b.is_ascii_uppercase()) {
        return NO_DETAIL;
    }
    for group in name.as_bytes().chunks(8) {
        let mut upper_bits = 0u8;
        for (i, b) in group.iter().enumerate() {
            upper_bits |= (b.is_ascii_uppercase() as u8) << i;
        }
        details.push(upper_bits);
    }
    start
}

pub fn decode(folded_name: &[u8], details: &[u8], code: u32) -> String {
    if code == NO_DETAIL {
        return String::from_utf8_lossy(folded_name).into_owned();
    }
    let start = (code & !FULL_NAME) as usize;
    if code & FULL_NAME != 0 {
        let length = u16::from_le_bytes([details[start], details[start + 1]]) as usize;
        return String::from_utf8_lossy(&details[start + 2..start + 2 + length]).into_owned();
    }
    let mut bytes = folded_name.to_vec();
    for (i, b) in bytes.iter_mut().enumerate() {
        if details[start + i / 8] >> (i % 8) & 1 != 0 {
            *b = b.to_ascii_uppercase();
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_name_is_rebuilt() {
        let mut details = Vec::new();
        let names = [
            "all-lowercase.txt",
            "README.md",
            "Año Nuevo.PDF",
            "ABCDEFGHI",
            "日本.txt",
        ];
        let codes: Vec<u32> = names.iter().map(|n| encode(n, &mut details)).collect();
        for (name, code) in names.iter().zip(codes) {
            assert_eq!(decode(&folded(name), &details, code), *name);
        }
    }

    #[test]
    fn ignores_case_and_accents() {
        assert_eq!(folded("Informe ÑANDÚ Álgebra"), b"informe nandu algebra");
        assert_eq!(folded("a\u{301}rbol"), b"arbol");
    }
}

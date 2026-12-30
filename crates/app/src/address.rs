use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq)]
pub struct Target {
    pub folder: String,
    pub file: Option<String>,
}

pub fn clean(text: &str) -> String {
    let text = text.trim().trim_matches(['"', '\'']).trim();
    let text = match text.strip_prefix("file:///") {
        Some(rest) => decode(rest),
        None => text.to_string(),
    };
    let text = expand(&text, |name| std::env::var(name).ok());
    let bytes = text.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("{}\\", text.to_uppercase());
    }
    if let Some(rest) = text.strip_prefix('~') {
        if rest.is_empty() || rest.starts_with(['/', '\\']) {
            if let Some(home) = dirs::home_dir() {
                return format!("{}{rest}", home.to_string_lossy());
            }
        }
    }
    text
}

fn decode(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((first, tail)) = rest.split_first() {
        let code = (*first == b'%')
            .then(|| tail.get(..2))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match code {
            Some(code) => {
                bytes.push(code);
                rest = &tail[2..];
            }
            None => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if cfg!(windows) {
        text.replace('/', "\\")
    } else {
        format!("/{text}")
    }
}

fn expand(text: &str, find: impl Fn(&str) -> Option<String>) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else { break };
        result.push_str(&rest[..start]);
        match find(&after[..end]).filter(|_| end > 0) {
            Some(value) => result.push_str(&value),
            None => result.push_str(&rest[start..start + end + 2]),
        }
        rest = &after[end + 1..];
    }
    result.push_str(rest);
    result
}

pub fn resolve(text: &str) -> Option<Target> {
    let path = PathBuf::from(clean(text));
    if !path.is_absolute() {
        return None;
    }
    let data = std::fs::metadata(&path).ok()?;
    let real = tidy(&path);
    if data.is_dir() {
        return Some(Target {
            folder: real,
            file: None,
        });
    }
    Some(Target {
        folder: crate::folder::parent(&real)?,
        file: Some(real),
    })
}

fn tidy(path: &Path) -> String {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = real.to_string_lossy().into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
        Some(rest) if rest.starts_with(r"UNC\") => format!(r"\\{}", &rest[4..]),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_what_people_paste() {
        assert_eq!(clean(r#"  "D:\Fotos y videos"  "#), r"D:\Fotos y videos");
        assert_eq!(clean("c:"), r"C:\");
        let find = |name: &str| (name == "TEMP").then(|| "X".to_string());
        assert_eq!(expand(r"%TEMP%\a%b%c%", find), r"X\a%b%c%");
        assert_eq!(expand("100%", find), "100%");
        assert!(decode("home/a%20b").ends_with("a b"));
    }

    #[test]
    fn finds_folders_and_files() {
        let folder = std::env::temp_dir().join("lynko address test");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let found = resolve(&format!("\"{}\"", folder.display())).unwrap();
        assert!(found.file.is_none() && found.folder.ends_with("lynko address test"));
        let found = resolve(&file.to_string_lossy()).unwrap();
        assert!(found.folder.ends_with("lynko address test"));
        assert!(found.file.unwrap().ends_with("a.txt"));
        assert!(resolve("not a path").is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }
}

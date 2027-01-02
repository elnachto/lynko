use serde::Deserialize;
use slint::Image;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

pub const MAX_SIZE: u64 = 2 * 1024 * 1024;

const BUILT_IN: [(&str, &str, &str); 6] = [
    ("classic", "Clásico", include_str!("../../../themes/classic.lynkotheme")),
    ("relief", "Relieve", include_str!("../../../themes/relief.lynkotheme")),
    ("flat", "Plano", include_str!("../../../themes/flat.lynkotheme")),
    ("line", "Línea", include_str!("../../../themes/line.lynkotheme")),
    ("sticker", "Sticker", include_str!("../../../themes/sticker.lynkotheme")),
    ("pixel", "Píxel", include_str!("../../../themes/pixel.lynkotheme")),
];
const COMPLETE: usize = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Tone {
    pub light: f32,
    pub chroma: f32,
    pub hue: f32,
}

pub const PRESETS: [(&str, &str, &str, Tone); 7] = [
    ("forest", "Forest", "Bosque", tone(0.73, 0.15, 160.0)),
    ("sky", "Sky", "Cielo", tone(0.72, 0.13, 245.0)),
    ("lavender", "Lavender", "Lavanda", tone(0.71, 0.14, 295.0)),
    ("cherry", "Cherry", "Cereza", tone(0.70, 0.16, 12.0)),
    ("mango", "Mango", "Mango", tone(0.76, 0.15, 55.0)),
    ("sun", "Sun", "Sol", tone(0.85, 0.15, 88.0)),
    ("graphite", "Graphite", "Grafito", tone(0.70, 0.02, 250.0)),
];

const fn tone(light: f32, chroma: f32, hue: f32) -> Tone {
    Tone { light, chroma, hue }
}

pub fn named_tone(name: &str) -> Tone {
    if let Some(hue) = name.strip_prefix("hue:").and_then(|hue| hue.parse().ok()) {
        return tone(0.74, 0.14, hue);
    }
    PRESETS
        .iter()
        .find(|(id, ..)| *id == name)
        .map_or(PRESETS[0].3, |(.., tone)| *tone)
}

pub fn color(light: f32, chroma: f32, hue: f32) -> [u8; 3] {
    let (a, b) = (chroma * hue.to_radians().cos(), chroma * hue.to_radians().sin());
    let l = (light + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m = (light - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s = (light - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s,
        -0.004_196_086 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ]
    .map(|value| {
        let value = value.clamp(0.0, 1.0);
        let value = if value <= 0.003_130_8 {
            value * 12.92
        } else {
            1.055 * value.powf(1.0 / 2.4) - 0.055
        };
        (value * 255.0).round() as u8
    })
}

impl Tone {
    pub fn shade(self, light: f32, share: f32) -> [u8; 3] {
        color(light, self.chroma * share, self.hue)
    }

    fn role(self, role: &str, dark: bool) -> [u8; 3] {
        match role {
            "front" => self.shade(self.light, 1.0),
            "side" => self.shade(self.light - 0.12, 0.92),
            "back" => self.shade(self.light - 0.22, 0.72),
            "highlight" => self.shade(self.light + 0.13, 0.5),
            "glyph" => self.shade(0.36, 0.55),
            "outline" if dark => self.shade(0.8, 0.7),
            "outline" => self.shade(0.44, 0.7),
            "edge" => self.shade(0.25, 0.35),
            "metal" => self.shade(0.55, 0.22),
            "metal-dark" => self.shade(0.43, 0.22),
            _ => self.shade(0.62, 0.35),
        }
    }
}

#[derive(Deserialize)]
struct Document {
    format: u32,
    name: String,
    color: String,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    neutral: bool,
    #[serde(default)]
    tint: HashMap<String, String>,
    icons: HashMap<String, String>,
}

pub struct Theme {
    pub id: String,
    pub name: String,
    pub tone: String,
    pub folder: Option<Tone>,
    pub neutral: bool,
    tint: HashMap<String, String>,
    icons: HashMap<String, String>,
}

impl Theme {
    fn read(id: &str, text: &str) -> Result<Self, String> {
        let document: Document = serde_json::from_str(text).map_err(|error| error.to_string())?;
        if document.format != 1 {
            return Err(format!("unknown theme format {}", document.format));
        }
        let safe = |drawing: &String| {
            let text = drawing.to_lowercase();
            let banned = ["<script", "<image", "<foreignobject", "<!entity", "<style", "href", "url(http", "url(//", "url(data"];
            text.trim_start().starts_with("<svg") && !banned.iter().any(|word| text.contains(word))
        };
        let icons = document.icons.into_iter().filter(|(_, drawing)| safe(drawing)).collect();
        Ok(Self {
            id: id.to_string(),
            name: document.name.chars().take(24).collect(),
            tone: nearest(&document.color),
            folder: document.folder.map(|color| named_tone(&nearest(&color))),
            neutral: document.neutral,
            tint: document.tint,
            icons,
        })
    }

    fn drawing(&self, icon: &str, tone: Tone, dark: bool) -> Option<String> {
        let mut drawing = self.icons.get(icon)?.clone();
        for (role, original) in &self.tint {
            let [r, g, b] = tone.role(role, dark);
            if original.len() == 7 && original.starts_with('#') {
                drawing = drawing.replace(original.as_str(), &format!("#{r:02x}{g:02x}{b:02x}"));
            }
        }
        Some(drawing)
    }
}

fn nearest(hex: &str) -> String {
    let part = |i: usize| {
        hex.get(i..i + 2)
            .and_then(|text| i32::from_str_radix(text, 16).ok())
            .unwrap_or(0)
    };
    let wanted = [part(1), part(3), part(5)];
    PRESETS
        .iter()
        .min_by_key(|(.., tone)| {
            let color = tone.shade(tone.light, 1.0);
            (0..3).map(|i| (color[i] as i32 - wanted[i]).pow(2)).sum::<i32>()
        })
        .map_or("forest", |(id, ..)| id)
        .to_string()
}

pub struct Themes {
    pub list: Vec<Theme>,
    folder: Option<PathBuf>,
    cache: RefCell<HashMap<(usize, String, [u32; 3], bool, u32), Image>>,
}

fn size_svg(drawing: &str, pixels: u32) -> String {
    let side = pixels.clamp(12, 512);
    if let Some(pos) = drawing.find("<svg") {
        let after = pos + 4;
        let mut out = String::with_capacity(drawing.len() + 32);
        out.push_str(&drawing[..after]);
        out.push_str(&format!(" width=\"{side}\" height=\"{side}\""));
        out.push_str(&drawing[after..]);
        out
    } else {
        drawing.to_string()
    }
}

impl Themes {
    pub fn load(folder: Option<PathBuf>, spanish: bool) -> Self {
        let mut list: Vec<Theme> = BUILT_IN
            .iter()
            .filter_map(|(id, name, text)| {
                let mut theme = Theme::read(id, text).ok()?;
                if spanish {
                    theme.name = name.to_string();
                }
                Some(theme)
            })
            .collect();
        for file in folder.iter().flat_map(|folder| std::fs::read_dir(folder).into_iter().flatten().flatten()) {
            let path = file.path();
            let small = file.metadata().is_ok_and(|data| data.len() <= MAX_SIZE);
            if small && path.extension().is_some_and(|extension| extension == "lynkotheme") {
                let id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                if let Some(theme) = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| Theme::read(&format!("own:{id}"), &text).ok())
                {
                    list.push(theme);
                }
            }
        }
        Self {
            list,
            folder,
            cache: RefCell::default(),
        }
    }

    pub fn add(&mut self, path: &str) -> Result<usize, String> {
        let data = std::fs::metadata(path).map_err(|error| error.to_string())?;
        if data.len() > MAX_SIZE {
            return Err("the theme is larger than 2 MB".to_string());
        }
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let stem = std::path::Path::new(path).file_stem().unwrap_or_default().to_string_lossy();
        if let Some(i) = BUILT_IN.iter().position(|(.., built_in)| *built_in == text) {
            return Ok(i);
        }
        let id = format!("own:{stem}");
        let theme = Theme::read(&id, &text)?;
        if let Some(folder) = &self.folder {
            let _ = std::fs::create_dir_all(folder);
            let _ = std::fs::write(folder.join(format!("{stem}.lynkotheme")), &text);
        }
        self.cache.borrow_mut().clear();
        if let Some(i) = self.list.iter().position(|theme| theme.id == id) {
            self.list[i] = theme;
            return Ok(i);
        }
        self.list.push(theme);
        Ok(self.list.len() - 1)
    }

    pub fn position(&self, id: &str) -> usize {
        self.list.iter().position(|theme| theme.id == id).unwrap_or(0)
    }

    pub fn icon(&self, theme: usize, icon: &str, tone: Tone, dark: bool, pixels: u32) -> Image {
        let pixels = pixels.clamp(12, 512);
        let key = (
            theme,
            icon.to_string(),
            [tone.light, tone.chroma, tone.hue].map(f32::to_bits),
            dark,
            pixels,
        );
        if let Some(image) = self.cache.borrow().get(&key) {
            return image.clone();
        }
        let image = [theme, COMPLETE]
            .into_iter()
            .filter_map(|i| self.list.get(i)?.drawing(icon, tone, dark))
            .find_map(|drawing| Image::load_from_svg_data(size_svg(&drawing, pixels).as_bytes()).ok())
            .unwrap_or_default();
        let mut cache = self.cache.borrow_mut();
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(key, image.clone());
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_themes_load_and_follow_the_color() {
        let themes = Themes::load(None, false);
        assert_eq!(themes.list.len(), 6);
        assert!(themes.list[0].neutral && themes.list[0].folder == Some(named_tone("sun")));
        assert_eq!(themes.list[themes.position("nowhere")].name, "Classic");
        let complete = &themes.list[COMPLETE];
        assert_eq!(complete.name, "Relief");
        assert!(themes.list.iter().all(|theme| theme.icons.keys().all(|icon| complete.icons.contains_key(icon))));
        for (theme, tone) in themes.list.iter().zip(["sky", "forest", "sky", "graphite", "mango", "lavender"]) {
            assert_eq!(theme.tone, tone);
            let forest = theme.drawing("folder", named_tone("forest"), false).unwrap();
            let cherry = theme.drawing("folder", named_tone("cherry"), false).unwrap();
            assert_ne!(forest, cherry);
            let games_light = theme.drawing("games", named_tone(tone), false).unwrap();
            let games_dark = theme.drawing("games", named_tone(tone), true).unwrap();
            assert!(games_light.contains("viewBox=\"0 0 48 48\""));
            assert!(games_dark.contains("viewBox=\"0 0 48 48\""));
        }
        let sized = size_svg("<svg viewBox=\"0 0 48 48\"/>", 192);
        assert!(sized.contains("width=\"192\" height=\"192\""));
    }

    #[test]
    fn dangerous_drawings_are_ignored() {
        let text = r##"{"format":1,"name":"x","color":"#34C486","icons":{
            "folder":"<svg><script>1</script></svg>",
            "usb":"<svg><use href='http://x'/></svg>",
            "drive":"<svg><path d='M0 0'/></svg>"}}"##;
        let theme = Theme::read("x", text).unwrap();
        assert_eq!(theme.icons.keys().collect::<Vec<_>>(), ["drive"]);
        assert!(Theme::read("x", r#"{"format":9,"name":"x","color":"","icons":{}}"#).is_err());
    }
}

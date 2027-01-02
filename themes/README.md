# Lynko themes

A theme is a single `.lynkotheme` file: icons plus an accent color. It is plain JSON, so it can be opened, edited and shared like any text file.

| Theme | File | Color |
| --- | --- | --- |
| Relief (default) | `relief.lynkotheme` | Forest |
| Classic | `classic.lynkotheme` | Sky, with a neutral window and yellow folders |
| Flat | `flat.lynkotheme` | Sky |
| Line | `line.lynkotheme` | Graphite |
| Sticker | `sticker.lynkotheme` | Mango |
| Pixel | `pixel.lynkotheme` | Lavender |

## Format

```json
{
  "format": 1,
  "name": "My theme",
  "author": "Your name",
  "color": "#34C486",
  "tint": { "front": "#34C486", "back": "#167850" },
  "icons": { "folder": "<svg ...>" }
}
```

- `color`: accent color applied to the window when the theme is chosen. The user can change it afterwards.
- `folder`: optional. Color of the folders when it should not follow `color`. Folders given their own color still change.
- `neutral`: optional. When `true` the window stays white and gray, and `color` is only used for the selection, buttons and bars.
- `tint`: which colors inside the icons follow the accent color. Lynko replaces them when the user picks another color, or gives a folder its own. Any other color in an icon stays as drawn.
- `icons`: SVG drawings on a 48 by 48 grid. Every icon is optional. A missing one is taken from Relief.

## Tint roles

| Role | Used for |
| --- | --- |
| `front` | Main surface |
| `back` | Darker surface behind it |
| `side` | Slightly darker surface, for the back of a folder |
| `highlight` | Lighter surface |
| `glyph` | Dark detail on top of the main surface |
| `outline` | Contour, switches to a light tone in dark mode |
| `edge` | Very dark contour |
| `metal`, `metal-dark` | Drives |
| `ghost` | Deleted items |

## Icon names

- Folder: `folder`
- Places of Windows: `computer`, `desktop`, `downloads`, `documents`, `pictures`, `music`, `videos`
- Storage: `drive`, `drive-system` (where Windows is installed), `usb`
- Files: `document`, `spreadsheet`, `presentation`, `pdf`, `text`, `archive`, `code`, `audio`, `video`, `image`, `application`, `theme`
- Other places and groups: `home`, `recent`, `deleted`, `space`, `games`, `saves`, `apps`, `duplicates`, `ghost-folder`, `ghost-file`

File icons are only used when "File icons" is set to Lynko. By default each file shows the icon of the program that opens it.

## Safety rules

Themes only contain drawings. Lynko must reject a theme that is larger than 2 MB, and must ignore scripts, embedded pages, external links and remote images inside any SVG.

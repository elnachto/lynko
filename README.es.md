<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/es/banner-dark.png">
    <img alt="lynko: el explorador rápido para Windows que recuerda lo que borraste" src="docs/es/banner-light.png">
  </picture>
</p>

<p align="center">
  <img alt="Estado: desarrollo temprano" src="https://img.shields.io/badge/estado-desarrollo%20temprano-2CC58C">
  <img alt="Windows, NTFS" src="https://img.shields.io/badge/Windows-NTFS-0E7A57">
  <img alt="Hecho en Rust" src="https://img.shields.io/badge/hecho%20en-Rust-0B2E26">
  <img alt="Todo se queda en tu PC" src="https://img.shields.io/badge/tus%20datos-se%20quedan%20en%20tu%20PC-2CC58C">
</p>

<p align="center">
  <a href="README.md">English</a> · <b>Español</b>
</p>

Un explorador de archivos rápido para Windows que recuerda lo que borraste.

Lynko lee directamente la tabla de archivos de NTFS en vez de recorrer carpeta por carpeta, así que conoce todos los archivos de todos los discos y encuentra cualquiera en milisegundos. Sigue el diario de cambios de Windows para mantenerse al día, y guarda un historial de qué se borró, cuándo y dónde estaba.

> [!NOTE]
> Lynko está en desarrollo temprano. Hoy es un motor rápido con una interfaz de terminal. Lo próximo es la ventana.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/es/numbers-dark.png">
    <img alt="Medido en una PC real con 4,68 millones de archivos y carpetas en dos discos NTFS. Tiempo de apertura: 3,36 s la primera vez y 0,33 s las siguientes. Memoria: 283 MB mientras buscas y 12 MB en reposo. Una búsqueda típica tarda unos 3 ms." src="docs/es/numbers-light.png">
  </picture>
</p>

## Qué hace

| | |
|---|---|
| ⚡ **Búsqueda instantánea** | Todos los archivos de todos los discos NTFS, sin importar mayúsculas ni acentos. Tus archivos salen antes que los del sistema |
| 🔄 **En vivo** | Lo que creas, mueves, renombras o borras aparece en menos de un segundo |
| 🕘 **Memoria de borrados** | Nombre, ruta, fecha y, si se conoce, tamaño de lo que se borró, incluso con Lynko cerrado |
| 📊 **Espacio en disco** | Qué ocupa más en cualquier carpeta y los archivos más grandes de la PC |
| 🪶 **Ligero en reposo** | Tras un minuto sin uso, guarda el índice y libera la memoria |

## Cómo empezar

Necesitas Windows con discos NTFS y [Rust](https://rustup.rs). Todavía no hay instalador.

Abre una terminal **como administrador**, porque Windows lo exige para leer la tabla de archivos:

```
git clone https://github.com/elnachto/lynko.git
cd lynko
cargo run --release
```

La primera vez lee toda la tabla de archivos y guarda un índice. Después abre en una fracción de segundo.

## Comandos

| Escribe | Para ver |
|---|---|
| `informe redes` | Nombres que contienen ambas palabras |
| `informe ext:pdf` | Lo mismo, solo archivos PDF |
| `:deleted` | Lo último que se borró |
| `:deleted tesis` | Lo borrado cuyo nombre o carpeta coincide |
| `:space C:\Users` | Qué ocupa más dentro de una carpeta |
| `:largest` | Los archivos que más ocupan |
| `:quit` | Cerrar Lynko |

| Opción | Efecto |
|---|---|
| `C: D:` | Indexa solo estos discos. Sin esto, todos los discos fijos NTFS |
| `--reindex` | Vuelve a leer toda la tabla de archivos |
| `--no-adjust` | Deja el diario de cambios de Windows como está |

Las opciones van después de `--`, por ejemplo `cargo run --release -- C: --reindex`.

## Cómo funciona

1. **Lee la MFT.** NTFS tiene una tabla con todos los archivos del disco. Lynko la lee en bloques grandes y la interpreta con todos los núcleos.
2. **Busca en memoria.** Los nombres se guardan sin mayúsculas ni acentos en un bloque compacto que se recorre en paralelo.
3. **Sigue el diario de cambios.** NTFS anota cada cambio. Lynko los aplica al índice y toma nota de los borrados.
4. **Guarda el índice.** Al abrir de nuevo, o tras estar en reposo, carga la copia guardada y aplica solo lo que cambió. Si la copia está dañada, es muy vieja o quedó muy atrasada, vuelve a leer el disco.

## Memoria de borrados

Lynko recuerda nombres, no contenidos: **no puede recuperar archivos**. Distingue lo que fue a la papelera de lo que se borró del todo, y olvida una entrada si el archivo vuelve.

Para que la lista sea útil, omite lo que borran los programas por su cuenta: temporales, Windows, Program Files, AppData, `node_modules`, `target` y las carpetas de configuración que empiezan con punto en tu carpeta de usuario.

Hasta dónde puede mirar atrás después de estar cerrado depende del tamaño del diario de cambios de Windows.

## Qué cambia en tu PC

- **Tus archivos:** el motor de búsqueda nunca los toca. La ventana solo copia, mueve, renombra o borra lo que tú le pides, con las operaciones del propio Windows. Lo borrado va a la Papelera, salvo que elijas eliminarlo para siempre.
- **El diario de cambios:** Lynko lo activa en cada disco que indexa, o lo amplía a 256 MB si es más pequeño. Es espacio en disco, no memoria, y se queda así al cerrar Lynko. No lo hace si quedan menos de 2 GB libres. Usa `--no-adjust` para evitarlo y `fsutil usn queryjournal C:` para ver cómo está.
- **Permiso:** la ventana funciona sin permisos de administrador. Solo cuando le pides medir tus discos o seguir los borrados abre un lector aparte con tu permiso, que lee el índice pero nunca cambia tus archivos, y se cierra con la ventana.
- **Sus propios datos:** el índice y el historial de borrados viven en `%LOCALAPPDATA%\Lynko`. Contienen los nombres de los archivos de tus discos, y Lynko nunca los envía a ningún lado.

## Limitaciones

- Solo NTFS. No indexa discos exFAT o FAT32, unidades de red ni memorias USB.
- Necesita permisos de administrador.
- Busca por nombre, no dentro de los archivos.
- Por ahora se probó en una sola PC con Windows 11.

## Plan

- [x] Índice, búsqueda instantánea y espacio en disco
- [x] Cambios en vivo y memoria de borrados
- [x] Índice guardado y poca memoria en reposo
- [ ] La ventana: navegar, previsualizar y hacer todo desde el teclado
- [ ] Búsqueda por significado con un modelo local
- [ ] Acciones en lenguaje natural, siempre con vista previa y deshacer

## Desarrollo

```
cargo test
```

- `crates/core`: lectura de NTFS, índice, búsqueda, diario e historial
- `crates/cli`: la interfaz de terminal

El lector de NTFS funciona en cualquier sistema, así que casi todo el código se puede probar sin Windows ni permisos de administrador.

Si te gusta hacia dónde va Lynko, una ⭐ ayuda a que otros lo encuentren.

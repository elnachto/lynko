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
> Lynko está en desarrollo temprano. Hoy incluye una ventana nativa para Windows (hecha con Rust y Slint) y una herramienta de terminal, ambas compiladas desde el código fuente, y un instalador.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/es/numbers-dark.png">
    <img alt="Medido en una PC real con 4,68 millones de archivos y carpetas en dos discos NTFS. Tiempo de apertura: 3,36 s la primera vez y 0,33 s las siguientes. Memoria: 283 MB mientras buscas y 12 MB en reposo. Una búsqueda típica tarda unos 3 ms." src="docs/es/numbers-light.png">
  </picture>
</p>

## Qué hace

| | |
|---|---|
| **Ventana nativa** | Pestañas, barra de direcciones editable, selección múltiple, atajos de teclado (`F1`), carpetas fijadas y seis temas incluidos con modo claro y oscuro |
| **Operaciones con archivos** | Copiar, mover, cambiar nombre (también haciendo clic sobre el nombre, con el icono actualizándose al escribir la extensión), nueva carpeta, enviar a la Papelera, deshacer y protección para carpetas del sistema |
| **Arrastrar y soltar** | Mueve o copia elementos dentro de Lynko (entre carpetas, pestañas, barra de ruta, barra lateral y tarjetas de discos) y con otros programas de Windows |
| **Vistas, orden y grupos** | Vistas de iconos y Detalles, iconos en los menús Ordenar y Ver, grupos para cada orden (nombre, fecha, tipo y tamaño), movimiento al ordenar y opciones en Ver para tamaño de carpetas, archivos ocultos y extensiones de archivo |
| **Accesos directos (`.lnk`)** | Se muestran con su flecha de acceso directo, muestran el destino en el panel de detalles, abren carpetas de destino dentro de Lynko y ofrecen "Abrir ubicación del destino" en el menú contextual |
| **Búsqueda en todo el equipo** | Filtra la carpeta actual o busca todos los archivos de todos los discos NTFS, sin importar mayúsculas ni acentos. Tus archivos salen antes que los del sistema |
| **Búsqueda dentro de documentos** | Encuentra palabras dentro de PDF, Word, Excel, PowerPoint, OpenDocument, texto y código, en una carpeta o en todo el equipo, y muestra la frase |
| **En vivo** | Lo que creas, mueves, renombras o borras aparece automáticamente |
| **Memoria de borrados** | Nombre, ruta, fecha y, si se conoce, tamaño de lo que se borró, incluso con Lynko cerrado, con opción de restaurar lo que sigue en la Papelera |
| **Espacio en disco** | Mapa de bloques con lo que más ocupa en cada disco o carpeta, además de listas para la Papelera, instaladores en Descargas, carpetas `node_modules` y `target`, archivos repetidos y los archivos más grandes |
| **Ligero en reposo** | Ventana renderizada por software sin actividad en reposo; tras un minuto sin uso, el lector guarda el índice y libera la memoria |

## Cómo empezar

Necesitas Windows con discos NTFS y [Rust](https://rustup.rs).

Compila desde el código fuente y abre la ventana (no hace falta ser administrador para abrirla):

```
git clone https://github.com/elnachto/lynko.git
cd lynko
cargo build --release
target\release\lynko-app.exe
```

Cuando abres la búsqueda en todo el equipo, Espacio o el seguimiento en vivo de borrados en la ventana, Lynko pide permiso de administrador para iniciar su lector NTFS aparte.

Para instalarlo, así pregunta una sola vez y aparece en el menú Inicio:

```
copy target\release\lynko-app.exe target\Lynko-Setup.exe
target\Lynko-Setup.exe
```

El instalador también puede hacer que Lynko abra tus carpetas y `Win+E`. Viene apagado y se puede apagar en Personalizar. Para quitar Lynko, usa Aplicaciones instaladas de Windows.

Si prefieres la herramienta de terminal, abre una terminal **como administrador** (porque Windows lo exige para leer la tabla de archivos) y ejecuta:

```
target\release\lynko.exe
```

La primera vez que corre el lector, lee toda la tabla de archivos y guarda un índice. Después abre en una fracción de segundo.

## Comandos de terminal

En `lynko.exe` puedes buscar directamente o usar estos comandos:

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

Las opciones se pasan directo a `target\release\lynko.exe` (por ejemplo `target\release\lynko.exe C: --reindex`), o después de `--` con Cargo: `cargo run --release --bin lynko -- C: --reindex`.

## Cómo funciona

1. **Lee la MFT.** NTFS tiene una tabla con todos los archivos del disco. Lynko la lee en bloques grandes y la interpreta con todos los núcleos.
2. **Busca en memoria.** Los nombres se guardan sin mayúsculas ni acentos en un bloque compacto que se recorre en paralelo.
3. **Sigue el diario de cambios.** NTFS anota cada cambio. Lynko los aplica al índice y toma nota de los borrados.
4. **Guarda el índice.** Al abrir de nuevo, o tras estar en reposo, carga la copia guardada y aplica solo lo que cambió. Si la copia está dañada, es muy vieja o quedó muy atrasada, vuelve a leer el disco.

## Memoria de borrados

Lynko recuerda nombres, no contenidos: **no puede recuperar archivos borrados del todo**. Distingue lo que fue a la Papelera (que puedes restaurar desde la vista Borrados) de lo que se borró para siempre, y olvida una entrada si el archivo vuelve.

Para que la lista sea útil, omite lo que borran los programas por su cuenta: temporales, Windows, Program Files, AppData, `node_modules`, `target` y las carpetas de configuración que empiezan con punto en tu carpeta de usuario.

Hasta dónde puede mirar atrás después de estar cerrado depende del tamaño del diario de cambios de Windows.

## Qué cambia en tu PC

- **Tus archivos:** el motor de búsqueda nunca los toca. La ventana solo copia, mueve, renombra o borra lo que tú le pides, con las operaciones del propio Windows. Lo borrado va a la Papelera, salvo que elijas eliminarlo para siempre.
- **El diario de cambios:** Lynko lo activa en cada disco que indexa, o lo amplía a 256 MB si es más pequeño. Es espacio en disco, no memoria, y se queda así al cerrar Lynko. No lo hace si quedan menos de 2 GB libres. Usa `--no-adjust` en la herramienta de terminal para evitarlo y `fsutil usn queryjournal C:` para ver cómo está.
- **Permiso:** la ventana funciona sin permisos de administrador. Solo cuando le pides buscar en todos tus discos, medir tus discos o seguir los borrados abre un lector aparte con tu permiso, que lee el índice pero nunca cambia tus archivos, y se cierra con la ventana. Si instalas Lynko, ese lector pasa a ser un servicio de Windows que arranca con la PC. Solo le responde a quien lo instaló, y solo con nombres, tamaños y fechas, que incluyen los de otras cuentas de la PC.
- **Sus propios datos:** el índice y el historial de borrados viven en `%LOCALAPPDATA%\Lynko`, y la configuración, temas propios y registros viven en `%APPDATA%\Lynko`. El servicio instalado guarda su índice y su historial en su propia carpeta de Windows. Para que la próxima búsqueda dentro de documentos sea rápida, el texto de los PDF y archivos de Office se guarda en `%LOCALAPPDATA%\Lynko\text`. Todo se queda en tu PC y Lynko nunca lo envía a ningún lado.

## Limitaciones

- El índice (búsqueda en todo el equipo, medición de Espacio e historial de borrados) es solo para NTFS. Puedes navegar discos exFAT, FAT32 y memorias USB en la ventana, pero no se indexan.
- Leer la tabla de archivos NTFS necesita permisos de administrador (se piden solo al usar la búsqueda en todo el equipo, Espacio, seguimiento de borrados en vivo o la herramienta de terminal).
- No busca dentro de PDF escaneados sin texto, documentos con contraseña ni archivos que solo están en la nube.
- El instalador no está firmado, así que Windows muestra un editor desconocido.
- Por ahora se probó en una sola PC con Windows 11.

## Plan

- [x] Índice NTFS, búsqueda instantánea, cambios en vivo y memoria de borrados
- [x] Índice guardado y poca memoria en reposo
- [x] Ventana nativa con pestañas, temas, operaciones con deshacer, arrastrar y soltar, vistas Borrados y Espacio, búsqueda en todo el equipo, grupos, menús Ordenar y Ver con iconos, movimiento al ordenar, accesos directos (`.lnk`) y opciones de vista
- [x] Instalador y servicio lector en segundo plano (permiso pedido una sola vez)
- [x] Archivos repetidos en Espacio y búsqueda dentro de documentos
- [ ] Más opciones de Windows en el menú contextual, expulsar USB, archivos recientes y diseños de ajuste de ventana
- [ ] Búsqueda local con IA por descripción (en la PC o pidiendo permiso antes de enviar algo)
- [ ] Acciones en lenguaje natural, siempre con vista previa y deshacer (en la PC o pidiendo permiso antes de enviar algo)

## Desarrollo

```
cargo test
```

- `crates/core`: lectura de NTFS, índice, búsqueda, diario e historial
- `crates/cli`: la interfaz de terminal (`lynko`)
- `crates/app`: la ventana de Windows hecha con Rust y Slint (`lynko-app`)
- `themes/`: temas `.lynkotheme` incluidos (ver [themes/README.md](themes/README.md))

El lector de NTFS funciona en cualquier sistema, así que gran parte de la lógica se puede probar sin Windows ni permisos de administrador.

Si te gusta hacia dónde va Lynko, una estrella ayuda a que otros lo encuentren.

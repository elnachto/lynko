<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/es/banner-dark.png">
    <img alt="lynko: el explorador rápido para Windows que recuerda lo que borraste" src="docs/es/banner-light.png">
  </picture>
</p>

<p align="center">
  <img alt="Estado: desarrollo temprano" src="https://img.shields.io/badge/estado-desarrollo%20temprano-56ACF0">
  <img alt="Windows, NTFS" src="https://img.shields.io/badge/Windows-NTFS-2F6895">
  <img alt="Hecho en Rust" src="https://img.shields.io/badge/hecho%20en-Rust-14283C">
  <img alt="Todo se queda en tu PC" src="https://img.shields.io/badge/tus%20datos-se%20quedan%20en%20tu%20PC-56ACF0">
</p>

<p align="center">
  <a href="README.md">English</a> · <b>Español</b>
</p>

Un explorador de archivos rápido para Windows que recuerda lo que borraste.

Lynko lee directamente la tabla de archivos de NTFS en vez de recorrer carpeta por carpeta, así que conoce todos los archivos de todos los discos y encuentra cualquiera en milisegundos. Sigue el diario de cambios de Windows para mantenerse al día, y guarda un historial de qué se borró, cuándo y dónde estaba.

> [!NOTE]
> Lynko está en desarrollo temprano y todavía no hay una descarga lista. Se compila desde el código fuente, y de ahí sale también el instalador.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/es/contents-dark.png">
    <img alt="Búsqueda dentro de documentos: cinco archivos que mencionan el salar de Uyuni, cada uno con la frase donde aparece" src="docs/es/contents-light.png">
  </picture>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/es/numbers-dark.png">
    <img alt="Medido en una PC real con 4,68 millones de archivos y carpetas en dos discos NTFS. Tiempo de apertura: 3,36 s la primera vez y 0,33 s las siguientes. Memoria: 283 MB mientras buscas y 12 MB en reposo. Una búsqueda típica tarda unos 3 ms." src="docs/es/numbers-light.png">
  </picture>
</p>

<p align="center"><sub>Medido con la herramienta de terminal. Las capturas usan archivos de ejemplo.</sub></p>

## Qué hace

### Encuentra lo que sea

- **Todos los archivos de la PC.** Busca en todos los discos NTFS, sin importar mayúsculas ni acentos. Tus archivos salen antes que los del sistema.
- **Dentro de los documentos.** Encuentra palabras dentro de PDF, Word, Excel, PowerPoint, OpenDocument, texto y código, en una carpeta o en todo el equipo, y muestra la frase.
- **Lo que borraste.** Nombre, ruta, fecha y, si se conoce, tamaño, incluso de lo que se borró con Lynko cerrado. Lo que sigue en la Papelera se puede restaurar.

### Libera espacio

- **Mira qué ocupa.** Un mapa de bloques de cada disco y carpeta.
- **Archivos repetidos.** Comparados byte por byte, desde 1 MB. Lynko marca las copias, siempre deja una y manda el resto a la Papelera.
- **Lo más fácil de limpiar.** La Papelera, los instaladores en Descargas, las carpetas `node_modules` y `target`, y los archivos más grandes.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/es/copies-dark.png">
    <img alt="Archivos repetidos, agrupados, con todas las copias marcadas menos una" width="49%" src="docs/es/copies-light.png">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/es/space-dark.png">
    <img alt="Espacio: cuánto ocupa cada disco y qué se puede liberar" width="49%" src="docs/es/space-light.png">
  </picture>
</p>

### Para el día a día

- **Pestañas y ventanas.** Cambia las pestañas de orden, arrastra una hacia afuera para abrirla en su propia ventana, o suéltala sobre otra ventana de Lynko para volver a unirlas.
- **Copia, mueve, renombra y borra,** con deshacer, arrastrar y soltar con otros programas, y protección para las carpetas del sistema.
- **Copias bajo tu control.** Pausa, sigue, cancela, ponlas en cola y verifica cada byte al terminar. Un archivo con problemas no frena a los demás, y si el disco se llena o se desconecta, la copia espera en vez de fallar.
- **Archivos en uso.** Si un programa tiene abierto un archivo, Lynko te dice cuál es y te ofrece cerrarlo.
- **Recientes y memorias USB.** Lo último que abriste en un solo lugar, y un botón para expulsar cada memoria.
- **Renombra muchos elementos a la vez,** viendo cada nombre nuevo antes de aplicarlo.
- **Vista rápida** con la barra espaciadora: imágenes, texto y código, carpetas, archivos comprimidos y las vistas previas que Windows tiene para otros tipos.
- **Comprime y extrae** ZIP, 7Z y TAR, con pausa y con contraseña al extraer.
- **Grupos en todos los órdenes,** tamaño de carpetas, carpetas fijadas, un menú contextual completo y atajos de teclado (`F1`).
- **A tu gusto.** Seis temas, claro y oscuro, cualquier color, en español y en inglés.

### Juegos

- **Todos en un solo lugar,** desde Steam, Epic Games, GOG Galaxy, Riot Games, CurseForge, Modrinth, Prism Launcher y Minecraft.
- **Partidas guardadas.** Lynko las busca, las respalda y las restaura. Los mods también se pueden respaldar.

### Ligero

La ventana no hace nada mientras tú no haces nada. Tras un minuto sin uso, el lector guarda su índice y libera la memoria.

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
- **`Win+E` y las carpetas:** solo si lo activas. Lynko le pide a Windows que suelte `Win+E`, y un proceso pequeño que arranca con tu sesión escucha esa única combinación y ninguna otra tecla. Al apagarlo, todo vuelve a como estaba.
- **Sus propios datos:** el índice y el historial de borrados viven en `%LOCALAPPDATA%\Lynko`, y la configuración, temas propios y registros viven en `%APPDATA%\Lynko`. El servicio instalado guarda su índice y su historial en su propia carpeta de Windows. Para que la próxima búsqueda dentro de documentos sea rápida, el texto de los PDF y archivos de Office se guarda en `%LOCALAPPDATA%\Lynko\text`. Todo se queda en tu PC y Lynko nunca lo envía a ningún lado.

## Limitaciones

- El índice (búsqueda en todo el equipo, medición de Espacio e historial de borrados) es solo para NTFS. Puedes navegar discos exFAT, FAT32 y memorias USB en la ventana, pero no se indexan.
- Leer la tabla de archivos NTFS necesita permisos de administrador (se piden solo al usar la búsqueda en todo el equipo, Espacio, seguimiento de borrados en vivo o la herramienta de terminal).
- No busca dentro de PDF escaneados sin texto, documentos con contraseña ni archivos que solo están en la nube.
- El instalador no está firmado, así que Windows muestra un editor desconocido.
- Todavía no hay vista con dos carpetas lado a lado.
- Al mover entre discos, o al copiar a carpetas que piden permiso de administrador, todavía sale la ventana de copia de Windows.
- No extrae archivos RAR.
- Por ahora se probó en una sola PC con Windows 11.

## Plan

- [x] Índice NTFS, búsqueda instantánea, cambios en vivo y memoria de borrados
- [x] Ventana nativa con pestañas, ventanas separadas, temas, deshacer, y arrastrar y soltar
- [x] Espacio, archivos repetidos y búsqueda dentro de documentos
- [x] Juegos, partidas guardadas y mods
- [x] Instalador y servicio lector en segundo plano
- [x] Decir qué programa está usando un archivo y ofrecer cerrarlo
- [x] Copias que se puedan pausar, seguir, poner en cola y verificar
- [x] Archivos recientes, expulsar USB y volver a unir pestañas
- [ ] Dos carpetas lado a lado y diseños de ventana
- [ ] Ordenar archivos en lenguaje natural, siempre con vista previa y deshacer
- [ ] Encontrar archivos describiéndolos, con IA en la PC o pidiendo permiso antes de enviar algo
- [ ] Un instalador firmado para descargar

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

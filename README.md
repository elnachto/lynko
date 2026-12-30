# Lynko

Explorador de archivos para Windows, rápido y con memoria.

*The file explorer that sees everything.*

Lee la tabla maestra de NTFS (MFT) directamente, en vez de recorrer carpeta por carpeta, y mantiene en memoria un índice de todo el disco. No modifica ni borra tus archivos.

Mientras está abierto sigue el diario de cambios de NTFS (USN Journal), así que lo que creas, mueves o borras aparece al momento. Al arrancar también revisa lo que pasó mientras estaba cerrado, hasta donde alcance ese diario.

## Uso

Desde una terminal abierta como administrador:

```
cargo run --release
```

Indexa todos los discos fijos con NTFS. Para elegir unidades: `cargo run --release -- C: D:`

Los resultados de Windows, AppData, node_modules y similares aparecen después de los demás.

| Entrada | Resultado |
| --- | --- |
| `informe redes` | nombres que contienen ambas palabras, sin importar mayúsculas ni acentos |
| `informe ext:pdf` | lo mismo, solo archivos PDF |
| `:borrados` | lo último que se borró |
| `:borrados tesis` | lo borrado cuyo nombre o carpeta coincide |
| `:espacio C:\Users` | qué ocupa más dentro de una carpeta |
| `:grandes` | los archivos que más ocupan |
| `:salir` | cerrar |

## Memoria de borrados

Guarda nombre, ruta, fecha y tamaño cuando se conoce, nunca el contenido: no sirve para recuperar archivos. Vive en `%LOCALAPPDATA%\Lynko` y no sale de la PC. Omite lo que borran los programas por su cuenta: temporales, Windows, Program Files, AppData, node_modules, target y las carpetas de configuración que empiezan con punto en tu carpeta de usuario.

## Qué cambia en Windows

Al abrirse, Lynko activa el diario de cambios de cada disco que indexa, o lo amplía hasta 256 MB si es más pequeño. Es espacio en disco, no memoria. El ajuste permanece aunque cierres Lynko, y no se aplica si quedan menos de 2 GB libres.

- Para que no lo toque: `cargo run --release -- --sin-ajustes`
- Para ver el estado: `fsutil usn queryjournal C:`

## Índice guardado

La primera vez lee la tabla completa del disco. Después guarda el índice en `%LOCALAPPDATA%\Lynko` y al abrir solo aplica lo que cambió, según el diario de Windows. Tras un minuto sin usarlo suelta el índice de la memoria, y lo recupera con la siguiente búsqueda.

El índice guardado contiene los nombres de los archivos del disco, no su contenido. Se rehace solo cada 7 días o si está dañado o muy atrasado. Para rehacerlo a mano: `cargo run --release -- --reindexar`

## Estructura

- `crates/nucleo`: lectura de NTFS, índice y búsqueda
- `crates/consola`: programa de prueba en terminal

## Plan

1. Índice, búsqueda y espacio ocupado (listo)
2. Cambios en vivo y memoria de borrados (listo)
   - Índice guardado para abrir al instante (listo)
3. Interfaz
4. Búsqueda por significado con un modelo local
5. Acciones en lenguaje natural, con vista previa y deshacer

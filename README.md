# Lynko

Explorador de archivos para Windows, rápido y con memoria.

*The file explorer that sees everything.*

Lee la tabla maestra de NTFS (MFT) directamente, en vez de recorrer carpeta por carpeta, y mantiene en memoria un índice de todo el disco. Solo lee: no modifica ni borra nada.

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
| `:espacio C:\Users` | qué ocupa más dentro de una carpeta |
| `:grandes` | los archivos que más ocupan |
| `:salir` | cerrar |

## Estructura

- `crates/nucleo`: lectura de NTFS, índice y búsqueda
- `crates/consola`: programa de prueba en terminal

## Plan

1. Índice, búsqueda y espacio ocupado
2. Cambios en vivo y memoria de borrados con el USN Journal
3. Interfaz
4. Búsqueda por significado con un modelo local
5. Acciones en lenguaje natural, con vista previa y deshacer

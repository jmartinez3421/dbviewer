# DBViewer

Cliente de bases de datos nativo en Rust, primero para macOS. Está en construcción: ya guarda conexiones a PostgreSQL y MySQL, explora sus tablas y ejecuta consultas y scripts en varias pestañas, con un editor que entiende el SQL, formato, historial, transacciones manuales y exportación a CSV y JSON.

- [Arquitectura y hoja de ruta](https://claude.ai/artifact/53fena4RgqmncKmCb2DBQU)
- [Tecnología y plan de la fase 0](https://claude.ai/artifact/3QLXDEb3KmMJHKsHriYtYA)

## Requisitos

- [rustup](https://rustup.rs). La versión de Rust se instala sola a partir de `rust-toolchain.toml`.
- En macOS, las herramientas de línea de comandos de Xcode: `xcode-select --install`.

## Comandos

| Comando | Qué hace |
| --- | --- |
| `cargo run --release -p dbv-ui` | Abre la aplicación |
| `cargo run --release -p dbv-ui -- postgres://usuario@servidor/base` | Abre una consulta sin guardar la conexión, también con `mysql://` |
| `cargo run --release -p dbv-ui -- mock` | Abre una consulta con un motor simulado, que entiende órdenes como `rows 1000000` |
| `cargo test --workspace` | Ejecuta las pruebas |
| `cargo xtask check-deps` | Comprueba que ningún módulo rompe la arquitectura |
| `cargo run --release -p dbv-ui --example measure` | Mide la aplicación completa; tarda alrededor de un minuto |
| `cargo run --release -p spike-grid` | Abre la prueba de la tabla con un millón de filas |
| `cargo run --release -p spike-grid -- --bench` | Mide esa tabla; tarda alrededor de un minuto |

Al abrir una consulta con su dirección, la contraseña se lee de la variable `DBV_PASSWORD`. Para un servidor local sin certificado, añade `?tls=disable` a la dirección.

## Editor SQL

- El editor distingue por colores tablas, columnas, alias y funciones, señala los errores y los nombres que no existen, y pone las comillas que necesitan los nombres con mayúsculas en lo que se escribe. Deshacer las quita. Los nombres se comprueban contra los objetos que ya ha leído la conexión.
- `ctrl-espacio` pide sugerencias, también la unión completa detrás de `join`. `cmd-.` ofrece arreglos en el cursor, como cambiar un `*` por sus columnas.
- El tema se elige en el botón «Tema» de una conexión y vale para toda la aplicación.

## Datos guardados

- Las conexiones están en `~/Library/Application Support/DBViewer/dbviewer.sqlite`, con una copia al lado. No contienen contraseñas.
- Las contraseñas están en el llavero de macOS, con el nombre «DBViewer». Mientras la aplicación no esté firmada, el sistema puede volver a pedir permiso después de compilarla.
- El historial de consultas está en el mismo archivo que las conexiones, sin cifrar. Las sentencias que definen contraseñas, como `create role … password`, no se apuntan, pero sí cualquier otro dato que escribas en el SQL. Se puede desactivar al editar la conexión.
- El texto de las pestañas se guarda ahí mientras escribes, con la misma excepción para las contraseñas. Una pestaña cerrada se puede recuperar durante 7 días.
- Fuera de macOS las contraseñas no se guardan: hay que desmarcar la casilla y se piden al abrir.

## Estructura

- `crates/dbv-core`: contratos y reglas de negocio. No depende de ningún otro módulo.
- `crates/dbv-sql`, `dbv-transport`, `dbv-storage`, `dbv-driver-*`: implementaciones.
- `crates/dbv-app`: coordinador. `crates/dbv-ui`: interfaz y punto de arranque; es el único módulo que conoce GPUI.
- `spikes`: pruebas desechables de la fase 0. Sus resultados están en [docs/fase-0.md](docs/fase-0.md).

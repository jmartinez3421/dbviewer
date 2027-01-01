# DBViewer

Cliente de bases de datos nativo en Rust, primero para macOS. Está en la fase 0: todavía no es una aplicación utilizable.

- [Arquitectura y hoja de ruta](https://claude.ai/artifact/53fena4RgqmncKmCb2DBQU)
- [Tecnología y plan de la fase 0](https://claude.ai/artifact/3QLXDEb3KmMJHKsHriYtYA)

## Requisitos

- [rustup](https://rustup.rs). La versión de Rust se instala sola a partir de `rust-toolchain.toml`.
- En macOS, las herramientas de línea de comandos de Xcode: `xcode-select --install`.

## Comandos

| Comando | Qué hace |
| --- | --- |
| `cargo run -p dbv-ui` | Abre la aplicación con un motor simulado, que entiende órdenes como `rows 1000000` |
| `cargo run -p dbv-ui -- postgres://usuario@servidor/base` | La abre contra un servidor real, también con `mysql://` |
| `cargo test --workspace` | Ejecuta las pruebas |
| `cargo xtask check-deps` | Comprueba que ningún módulo rompe la arquitectura |
| `cargo run --release -p dbv-ui --example measure` | Mide la aplicación completa; tarda alrededor de un minuto |
| `cargo run --release -p spike-grid` | Abre la prueba de la tabla con un millón de filas |
| `cargo run --release -p spike-grid -- --bench` | Mide esa tabla; tarda alrededor de un minuto |

La contraseña se lee de la variable `DBV_PASSWORD`. Para un servidor local sin certificado, añade `?tls=disable` a la dirección.

## Estructura

- `crates/dbv-core`: contratos y reglas de negocio. No depende de ningún otro módulo.
- `crates/dbv-sql`, `dbv-transport`, `dbv-storage`, `dbv-driver-*`: implementaciones.
- `crates/dbv-app`: coordinador. `crates/dbv-ui`: interfaz y punto de arranque; es el único módulo que conoce GPUI.
- `spikes`: pruebas desechables de la fase 0. Sus resultados están en [docs/fase-0.md](docs/fase-0.md).

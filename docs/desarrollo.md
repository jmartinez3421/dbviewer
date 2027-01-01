# Desarrollo de Ferroquery

- [Arquitectura y hoja de ruta](https://claude.ai/artifact/53fena4RgqmncKmCb2DBQU)
- [Tecnología y plan de la fase 0](https://claude.ai/artifact/3QLXDEb3KmMJHKsHriYtYA)

## Requisitos

- [rustup](https://rustup.rs). La versión de Rust se instala sola a partir de `rust-toolchain.toml`.
- En macOS, las herramientas de línea de comandos de Xcode: `xcode-select --install`.

## Comandos

| Comando | Qué hace |
| --- | --- |
| `cargo run --release -p dbv-ui` | Abre la aplicación |
| `cargo run --release -p dbv-ui -- postgres://usuario@servidor/base` | Abre una consulta sin guardar la conexión, también con `mysql://`, `mongodb://` y `mongodb+srv://` |
| `cargo run --release -p dbv-ui -- mock` | Abre una consulta con un motor simulado, que entiende órdenes como `rows 1000000` |
| `cargo xtask package` | Crea el instalador para este Mac, en `target/package/Ferroquery.dmg`, y lo abre |
| `cargo xtask package --universal` | Crea el que se publica, para Apple Silicon e Intel |
| `cargo test --workspace` | Ejecuta las pruebas |
| `cargo test -p dbv-ui --test servers -- --ignored` | Exporta e importa contra un PostgreSQL y un MySQL locales |
| `cargo test -p dbv-driver-mongodb -- --ignored` | Prueba el conector contra dos MongoDB locales, como los que arranca `.github/workflows/ci.yml` |
| `cargo xtask check-deps` | Comprueba que ningún módulo rompe la arquitectura |
| `cargo run --release -p dbv-ui --example measure` | Mide la aplicación completa; tarda alrededor de un minuto |
| `cargo run --release -p spike-grid` | Abre la prueba de la tabla con un millón de filas |
| `cargo run --release -p spike-grid -- --bench` | Mide esa tabla; tarda alrededor de un minuto |

Al abrir una consulta con su dirección, la contraseña se lee de la variable `DBV_PASSWORD`. Para un servidor local sin certificado, añade `?tls=disable` a la dirección.

## Publicar una versión

1. Cambia la versión en `crates/dbv-ui/Cargo.toml` y en `Cargo.lock`.
2. Escribe las novedades en `docs/versiones/vX.Y.Z.md` y actualiza la sección de novedades del README.
3. Con todo en `main`, sube la etiqueta: `git tag vX.Y.Z && git push origin vX.Y.Z`.

`.github/workflows/release.yml` crea el instalador, comprueba que la aplicación se abre y la publica con el archivo adjunto. El botón del README descarga siempre la última versión. Cada publicación gasta varios minutos de macOS de GitHub Actions.

## Estructura

- `crates/dbv-core`: contratos y reglas de negocio. No depende de ningún otro módulo.
- `crates/dbv-sql`, `dbv-mql`, `dbv-transport`, `dbv-storage`, `dbv-driver-*`: implementaciones.
- `crates/dbv-app`: coordinador. `crates/dbv-ui`: interfaz y punto de arranque; es el único módulo que conoce GPUI.
- `spikes`: pruebas desechables de la fase 0. Sus resultados están en [fase-0.md](fase-0.md).
- Las barras, los avisos, las etiquetas y los paneles vacíos están en `crates/dbv-ui/src/style.rs`. Una pantalla nueva debe usarlos.

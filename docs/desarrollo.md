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
| `cargo run --release -p dbv-ui -- postgres://usuario@servidor/base` | Abre una consulta sin guardar la conexión, también con `mysql://`, `sqlserver://`, `mongodb://`, `mongodb+srv://`, `redis://` y `rediss://` |
| `cargo run --release -p dbv-ui -- mock` | Abre una consulta con un motor simulado, que entiende órdenes como `rows 1000000` |
| `cargo xtask package` | Crea el instalador para este Mac, en `target/package/Ferroquery.dmg`, y lo abre |
| `cargo xtask package --universal` | Crea el que se publica, para Apple Silicon e Intel |
| `cargo xtask sign` | Firma ese instalador; lo usa la publicación |
| `cargo xtask update-key` | Crea la clave de firma, la guarda en los secretos de GitHub y cambia la pública |
| `cargo test --workspace` | Ejecuta las pruebas |
| `cargo test -p dbv-ui --test servers -- --ignored` | Exporta e importa contra servidores locales de cada tecnología |
| `cargo test -p dbv-driver-sqlserver -- --ignored` | Prueba el conector contra el SQL Server local que arranca `.github/workflows/ci.yml`, o el del puerto `SQLSERVER_PORT` |
| `cargo test -p dbv-driver-mongodb -- --ignored` | Prueba el conector contra dos MongoDB locales, como los que arranca `.github/workflows/ci.yml` |
| `cargo test -p dbv-driver-redis -- --ignored` | Lo mismo con dos Redis, uno actual y uno antiguo, y el grupo de Sentinel que arranca `crates/dbv-driver-redis/tests/sentinel.sh` |
| `cargo xtask check-deps` | Comprueba que ningún módulo rompe la arquitectura |
| `cargo run --release -p dbv-ui --example measure` | Mide la aplicación completa; tarda alrededor de un minuto |
| `cargo run --release -p spike-grid` | Abre la prueba de la tabla con un millón de filas |
| `cargo run --release -p spike-grid -- --bench` | Mide esa tabla; tarda alrededor de un minuto |

Al abrir una consulta con su dirección, la contraseña se lee de la variable `DBV_PASSWORD`. Para un servidor local sin certificado, añade `?tls=disable` a la dirección.

## Publicar una versión

1. Cambia la versión en `crates/dbv-ui/Cargo.toml` y en `Cargo.lock`.
2. Escribe las novedades en `docs/versiones/vX.Y.Z.md` y actualiza la sección de novedades del README.
3. Con todo en `main`, sube la etiqueta: `git tag vX.Y.Z && git push origin vX.Y.Z`.

`.github/workflows/release.yml` crea el instalador, comprueba que la aplicación se abre, lo firma y lo publica. El botón del README descarga siempre la última versión. Cada publicación gasta varios minutos de macOS de GitHub Actions.

### Cómo se actualiza la aplicación

Cada versión lleva, junto al instalador, `ferroquery.update`: el número de versión, el tamaño y la huella del instalador, firmados con Ed25519. La aplicación lo descarga de la última versión publicada y solo instala lo que cuadra con esa firma y es posterior a la que tiene. Así, quien cambie los archivos de una publicación no puede colar otra aplicación.

- La clave privada solo está en el secreto `FERROQUERY_UPDATE_KEY` del repositorio. La pública está en `crates/dbv-ui/macos/update.pub`.
- Si se pierde o se filtra la privada, `cargo xtask update-key` crea otra. Las aplicaciones ya instaladas rechazarán las versiones firmadas con la nueva: habrá que instalar una a mano.
- El repositorio tiene que ser público, porque la aplicación descarga sin identificarse.
- Se llamaba `dbviewer`, y la 0.2.0 aún busca ahí. GitHub la redirige mientras no exista otro repositorio con ese nombre en la misma cuenta: no hay que crearlo.
- Al ejecutarla con `cargo run` no busca versiones.

## Estructura

- `crates/dbv-core`: contratos y reglas de negocio. No depende de ningún otro módulo.
- `crates/dbv-sql`, `dbv-mql`, `dbv-transport`, `dbv-storage`, `dbv-update`, `dbv-driver-*`: implementaciones.
- `crates/dbv-app`: coordinador. `crates/dbv-ui`: interfaz y punto de arranque; es el único módulo que conoce GPUI.
- `spikes`: pruebas desechables de la fase 0. Sus resultados están en [fase-0.md](fase-0.md).
- Las barras, los avisos, las etiquetas y los paneles vacíos están en `crates/dbv-ui/src/style.rs`. Una pantalla nueva debe usarlos.

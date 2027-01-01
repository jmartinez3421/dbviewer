# Ferroquery

Cliente de bases de datos nativo en Rust, primero para macOS. Está en construcción: ya guarda conexiones a PostgreSQL, MySQL y MongoDB, explora sus tablas, funciones, procedimientos y disparadores, edita sus filas y ejecuta consultas y scripts en varias pestañas, con un editor que entiende el SQL, formato, historial, favoritos, transacciones manuales, exportación a CSV, JSON y SQL, e importación de esos mismos formatos.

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
| `cargo xtask package` | Crea el instalador para este Mac |
| `cargo test --workspace` | Ejecuta las pruebas |
| `cargo test -p dbv-ui --test servers -- --ignored` | Exporta e importa contra un PostgreSQL y un MySQL locales |
| `cargo test -p dbv-driver-mongodb -- --ignored` | Prueba el conector contra dos MongoDB locales, como los que arranca `.github/workflows/ci.yml` |
| `cargo xtask check-deps` | Comprueba que ningún módulo rompe la arquitectura |
| `cargo run --release -p dbv-ui --example measure` | Mide la aplicación completa; tarda alrededor de un minuto |
| `cargo run --release -p spike-grid` | Abre la prueba de la tabla con un millón de filas |
| `cargo run --release -p spike-grid -- --bench` | Mide esa tabla; tarda alrededor de un minuto |

Al abrir una consulta con su dirección, la contraseña se lee de la variable `DBV_PASSWORD`. Para un servidor local sin certificado, añade `?tls=disable` a la dirección.

## Instalar en el Mac

1. Ejecuta `cargo xtask package` en la carpeta del repositorio. La primera vez tarda varios minutos. Al terminar se abre una ventana con Ferroquery y la carpeta Aplicaciones.
2. Arrastra Ferroquery a Aplicaciones y expulsa el disco «Ferroquery».

- Para actualizarla: `git pull`, ciérrala, repite los dos pasos y acepta reemplazarla. Las conexiones, las contraseñas y los favoritos se conservan.
- macOS puede pedir la contraseña del Mac la primera vez que una versión nueva lee cada contraseña guardada en el llavero. Con «Permitir siempre» no vuelve a pedirla hasta la siguiente versión.
- También puede pedir permiso para acceder a la red local si el servidor está en ella.
- El instalador, `target/package/Ferroquery.dmg`, es para el Mac que lo crea. No lleva la firma de una cuenta de desarrollador de Apple: si se descarga en otro, macOS lo bloquea.

## Editor SQL

- El editor distingue por colores tablas, columnas, alias y funciones, señala los errores y los nombres que no existen, y pone las comillas que necesitan los nombres con mayúsculas en lo que se escribe. Deshacer las quita. Los nombres se comprueban contra los objetos que ya ha leído la conexión.
- `ctrl-espacio` pide sugerencias, también la unión completa detrás de `join`. `cmd-.` ofrece arreglos en el cursor, como cambiar un `*` por sus columnas.
- `cmd-S` o el botón de la estrella guardan la consulta en los favoritos de esa conexión, con un nombre. Al abrir un favorito se abre una pestaña nueva, sin ejecutarla; si lo cambias, `cmd-S` propone el mismo nombre para sustituirlo.

## Aspecto

- El botón de la luna o el sol, arriba a la derecha en todas las pantallas, pasa del modo claro al oscuro. El de la paleta tiene los siete temas, y «Automático» sigue al sistema.
- Cada cosa tiene el mismo color en el árbol que en el editor: las tablas, las vistas y las claves.
- Las barras, los avisos, las etiquetas y los paneles vacíos están en `crates/dbv-ui/src/style.rs`. Una pantalla nueva debe usarlos.

## Datos guardados

La carpeta y el llavero conservan el nombre anterior de la aplicación, DBViewer, para no perder lo que ya estaba guardado.

- Las conexiones están en `~/Library/Application Support/DBViewer/dbviewer.sqlite`, con una copia al lado. No contienen contraseñas.
- Las contraseñas están en el llavero de macOS, con el nombre «DBViewer». Como la aplicación no lleva una firma de Apple, el sistema puede volver a pedir permiso con cada versión.
- El historial de consultas está en el mismo archivo que las conexiones, sin cifrar. Las sentencias que definen contraseñas, como `create role … password`, no se apuntan, pero sí cualquier otro dato que escribas en el SQL. Se puede desactivar al editar la conexión.
- El texto de las pestañas se guarda ahí mientras escribes, con la misma excepción para las contraseñas. Una pestaña cerrada se puede recuperar durante 7 días.
- Los favoritos también están ahí, sin cifrar. Una consulta que define una contraseña no se puede guardar como favorito. Al borrar una conexión se borran los suyos.
- Fuera de macOS las contraseñas no se guardan: hay que desmarcar la casilla y se piden al abrir.

## Filtrar objetos

El filtro del árbol busca tablas, vistas, funciones y procedimientos en toda la conexión abierta: lee en segundo plano los esquemas o bases de datos que falten. En los internos del motor, como `pg_catalog`, solo busca si los abres.

## Funciones, procedimientos y disparadores

- Las funciones y los procedimientos están en dos carpetas al final de cada esquema, o de cada base de datos en MySQL. Si no hay, la carpeta no aparece.
- Los disparadores están dentro de su tabla o vista, detrás de los índices.
- Doble clic, o el botón «Ver el DDL», abre en una pestaña el código que los crea. En PostgreSQL, el de las funciones de agregado todavía no.

## Editar filas

Una consulta sobre una sola tabla se puede editar si el resultado incluye su clave primaria, o una clave única sin nulos. Si no se puede, la aplicación dice por qué.

- Doble clic, `Intro` o `F2` editan la celda; `Tab` pasa a la siguiente y `Cmd+Z` deshace.
- Nada se escribe en la base hasta que pulsas «Revisar cambios», ves el SQL y lo aplicas. Ese SQL es exactamente el que se ejecuta.
- Se aplican todos los cambios o ninguno. Si alguien tocó una de las filas desde que se leyó, no se escribe nada y se señala cuál.
- En modo manual, los cambios quedan en tu transacción hasta que la confirmes.

## Importar y exportar

- «Exportar SQL» escribe sentencias `insert` para la tabla de la que salieron las filas. Si la consulta une varias, usan el nombre del archivo. Las columnas que calcula el servidor no se escriben.
- El botón de importar de cada tabla del árbol lee un CSV o un JSON (una lista de objetos, o uno por línea), en UTF-8. El separador y la correspondencia entre columnas se averiguan y se pueden cambiar. Se añaden todas las filas o ninguna, y si una falla se dice cuál.
- En un CSV, un valor vacío es un nulo y `""`, un texto vacío. Es lo mismo que escribe la exportación.
- Importar filas con su propio número no adelanta la secuencia de PostgreSQL: si después fallan los `insert` por clave repetida, hay que ajustarla con `setval`.
- El botón de al lado del filtro ejecuta un archivo SQL de hasta 256 MB, también los de `mysqldump` y los de `pg_dump --inserts`. Si el archivo maneja sus propias transacciones, o cambia la estructura en MySQL, un fallo no deshace lo anterior; se avisa antes de empezar.
- Importar usa su propia conexión: no ve las tablas temporales ni los cambios sin confirmar de las pestañas.

## MongoDB

- Al crear la conexión se puede pegar en «Servidor» una cadena `mongodb://` o `mongodb+srv://`, como la que da Atlas, y se rellena el resto. Por un túnel SSH solo se llega a un servidor concreto, no a un conjunto de réplicas entero.
- El editor entiende el lenguaje de la consola de MongoDB: `db.coleccion.find({…})`, `aggregate`, las órdenes que escriben, `show collections`, `use` y `db.runCommand({…})`. No ejecuta JavaScript: no hay variables, funciones ni bucles.
- MongoDB no declara los campos de una colección. Los del árbol y los de las sugerencias se deducen de una muestra de documentos, y el porcentaje dice en cuántos aparece cada uno.
- Cada campo de los primeros documentos es una columna. Lo que solo tienen los siguientes va en la última, «(otros campos)». Una celda en blanco es un campo que el documento no tiene; un nulo se ve como `NULL`.
- El inspector enseña los documentos y las listas como un árbol, que se abre y se cierra, o como texto.
- El modo manual necesita un conjunto de réplicas o un clúster: un servidor suelto no tiene transacciones.
- Los documentos todavía no se editan en la tabla ni se importan de un archivo.

## Estructura

- `crates/dbv-core`: contratos y reglas de negocio. No depende de ningún otro módulo.
- `crates/dbv-sql`, `dbv-mql`, `dbv-transport`, `dbv-storage`, `dbv-driver-*`: implementaciones.
- `crates/dbv-app`: coordinador. `crates/dbv-ui`: interfaz y punto de arranque; es el único módulo que conoce GPUI.
- `spikes`: pruebas desechables de la fase 0. Sus resultados están en [docs/fase-0.md](docs/fase-0.md).

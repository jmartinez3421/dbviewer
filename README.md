<div align="center">

<img src="docs/imagenes/icono.png" width="144" alt="Icono de Ferroquery: un cilindro de base de datos con una capa de oro">

# Ferroquery

**Tus bases de datos, en una aplicación nativa y rápida para Mac.**

Explora, consulta y edita PostgreSQL, MySQL, SQL Server, MongoDB y Redis desde la misma ventana.

<a href="https://github.com/jmartinez3421/ferroquery/releases/latest/download/Ferroquery.dmg"><img src="docs/imagenes/descargar.svg" width="240" alt="Descargar para Mac"></a>

Versión 0.5.1 · Apple Silicon e Intel · [Novedades](#novedades) · [Cómo abrirla la primera vez](#instalar)

<img src="docs/imagenes/principal.png" alt="Una consulta de Ferroquery en modo oscuro, con el árbol de tablas a la izquierda, el SQL arriba y las filas debajo">

</div>

## Lo que puedes hacer

### Escribir SQL con ayuda de verdad

<img src="docs/imagenes/sugerencias.png" alt="Sugerencias del editor detrás de join, con las uniones completas que salen de las claves ajenas">

- **Uniones completas.** Detrás de `join`, el editor propone la tabla y la condición a partir de las claves ajenas.
- **Errores a la vista.** Señala los fallos y los nombres que no existen, y `cmd-.` ofrece arreglos, como cambiar un `*` por sus columnas.
- **Comillas automáticas** en las tablas y columnas con mayúsculas.
- **Formato, plan de ejecución** y cancelación de la consulta en curso.
- **Ejecuta** la sentencia del cursor o el script entero.

### Editar los datos sin sustos

<img src="docs/imagenes/editar.png" alt="Tabla con dos celdas cambiadas, una fila marcada para borrar y el inspector con un valor JSON">

- **Cambia, añade y borra filas** directamente en la tabla.
- **Revisa antes de aplicar.** Ves el SQL exacto que se va a ejecutar, y se aplican todos los cambios o ninguno.
- **Avisa si alguien se adelantó.** Si otra persona tocó una de esas filas, no se escribe nada.
- **Inspector** para leer JSON, textos largos y datos binarios.

<details>
<summary>Ver la revisión de los cambios</summary>
<br>
<img src="docs/imagenes/revisar.png" alt="Las sentencias update y delete que se van a ejecutar, con el botón Aplicar">
</details>

### Trabajar con SQL Server

<img src="docs/imagenes/sqlserver.png" alt="Una consulta de SQL Server con sus esquemas y procedimientos en el árbol, el T-SQL con colores y las filas debajo">

- **Escribe T-SQL** con sus colores, sus funciones y sus corchetes, con lotes separados por `GO` y sin necesidad de puntos y comas.
- **Explora todas las bases de datos** del servidor, con sus esquemas, vistas, procedimientos y disparadores.
- **Edita, importa y exporta** igual que en las demás, también las columnas `identity`.

### Consultar MongoDB como en su consola

<img src="docs/imagenes/mongodb.png" alt="Una consulta find de MongoDB, con los campos de la colección en el árbol y los documentos en la tabla">

- **Escribe `find`, `aggregate`** y las demás órdenes de la consola de MongoDB.
- **Descubre los campos** de cada colección, con el porcentaje de documentos que los tienen.
- **Cambia los documentos en la tabla**, también los campos anidados, y revisa las órdenes antes de aplicarlas.
- **Importa JSON y CSV** a una colección. Entiende los archivos de `mongoexport` y conserva los tipos.
- **Pega tu cadena** `mongodb://` o `mongodb+srv://` y el formulario se rellena solo.

### Ordenar las claves de Redis

<img src="docs/imagenes/redis.png" alt="Las claves de Redis en carpetas a la izquierda y, a la derecha, la tabla con su tipo, su caducidad y su valor">

- **Explora las claves en carpetas**, con un icono para cada tipo.
- **Escribe cualquier orden**, con sugerencias de claves, campos y opciones.
- **Cambia los valores en la tabla**, también los de listas, conjuntos, hashes, streams y JSON, y revisa las órdenes antes de aplicarlas.
- **Escucha** lo que pasa con `SUBSCRIBE` y `MONITOR`.
- **Exporta e importa** claves de todos los tipos en JSON o CSV, con su caducidad.

### Tener todas tus conexiones a mano

<img src="docs/imagenes/conexiones.png" alt="Lista de conexiones guardadas, cada una con el logotipo de su tecnología, y una de ellas en rojo y marcada como producción">

- **Trae lo que tienes en DBeaver**: conexiones, contraseñas, túneles SSH y scripts, eligiendo qué importar.
- **Contraseñas en el llavero de macOS**, nunca en el archivo de conexiones.
- **TLS y túneles SSH**, con agente, clave privada o contraseña.
- **Un color para cada una**, el que elijas, también a la vista mientras trabajas en ella.
- **Conexiones de producción** bien marcadas, que piden confirmación antes de un `drop` o un `delete` sin `where`.

<details>
<summary>Ver la importación desde DBeaver</summary>
<br>
<img src="docs/imagenes/dbeaver.png" alt="Las conexiones encontradas en DBeaver, con casillas para elegir cuáles importar y los scripts de cada una">
</details>

### Elegir cómo se ve

<img src="docs/imagenes/temas.png" alt="La misma consulta en seis temas del editor, dos claros y cuatro oscuros">

Siete temas, claros y oscuros, que distinguen tablas, columnas, alias y funciones. También puede seguir al sistema.

### Y además

| | |
| --- | --- |
| **Explorador completo** | Tablas, vistas, columnas, claves, índices, funciones, procedimientos y disparadores, con su DDL |
| **Todas las bases de datos** | Las del servidor en el mismo árbol, y cada pestaña en la que elijas |
| **Filtro global** | Encuentra cualquier tabla de la conexión, aunque no hayas abierto su esquema |
| **Importar y exportar** | CSV, JSON y SQL, también los archivos de `mysqldump`, `pg_dump --inserts` y `mongoexport` |
| **Archivos SQL por conexión** | Carpetas y archivos `.sql` normales en tu Mac, que se ordenan arrastrando |
| **Favoritos e historial** | Guarda las consultas que repites y recupera las que ejecutaste |
| **Nada se pierde** | Las pestañas se guardan mientras escribes; una cerrada se recupera durante 7 días |
| **Transacciones** | Modo manual por pestaña, con confirmar y deshacer |
| **Rápida** | Hecha en Rust. La tabla se mueve con fluidez con [un millón de filas](docs/fase-0.md) |

El detalle de cada función está en el [manual](docs/manual.md).

## Instalar

1. **[Descarga Ferroquery.dmg](https://github.com/jmartinez3421/ferroquery/releases/latest/download/Ferroquery.dmg)**, ábrelo y arrastra Ferroquery a Aplicaciones.
2. **Ábrela.** macOS la bloqueará la primera vez, porque no lleva la firma de una cuenta de desarrollador de Apple. Cierra el aviso.
3. **Dale permiso** en Ajustes del Sistema > Privacidad y seguridad, con el botón «Abrir igualmente».

Cuando haya una versión nueva, Ferroquery te avisará y se actualizará sola si quieres. Desde la 0.1.0, que aún no lo hacía, descarga la nueva y reemplaza la anterior. Tus conexiones, contraseñas y favoritos se conservan.

## Novedades

### Próxima versión

- SQL Server: explorar, consultar, editar, importar y exportar.
- Importar de DBeaver también las conexiones de SQL Server, con sus contraseñas, túneles SSH y scripts.

### 0.5.1

- Importar de DBeaver también las conexiones de Redis, con sus contraseñas, túneles SSH y scripts.

### 0.5.0

- Redis: explorar las claves en carpetas, ejecutar cualquier orden, editar, importar y exportar.
- Redis Sentinel: la conexión va siempre al servidor principal, aunque cambie.
- Importar de DBeaver las conexiones de PostgreSQL y MySQL, con sus contraseñas, túneles SSH y scripts.
- Cada conexión lleva el logotipo de su tecnología y el color que elijas.
- PostgreSQL: cada archivo SQL recuerda su base de datos, y se puede cifrar solo si el servidor lo admite.

### 0.4.0

- Cada conexión tiene sus carpetas y archivos `.sql`, que se ordenan arrastrando.
- `cmd-S` guarda el archivo abierto; para guardar en favoritos, ahora es `cmd-mayús-S`.

### 0.3.0

- MongoDB: cambiar, añadir y borrar documentos en la tabla, revisando antes los cambios.
- MongoDB: importar documentos de un JSON o un CSV, y exportarlos sin perder sus tipos.
- PostgreSQL: ver y usar todas las bases de datos del servidor desde una sola conexión.

### 0.2.0

- Avisa de las versiones nuevas y las instala sin salir de la aplicación.

### 0.1.0 · 1 de enero de 2027

La primera versión instalable.

- Se llama Ferroquery y tiene icono propio.
- MongoDB: conectarse, explorar y consultar.
- Edición de filas, con revisión de los cambios.
- Editor SQL nuevo, con temas, errores y mejores sugerencias.
- Importación de archivos y exportación a SQL.
- Favoritos, y funciones, procedimientos y disparadores en el explorador.
- Modo oscuro y aspecto nuevo en toda la aplicación.

Todas las versiones están en [Releases](https://github.com/jmartinez3421/ferroquery/releases).

## Lo que todavía no hace

- Supabase funciona a través de PostgreSQL, pero falta probarlo con un proyecto real. Tampoco se ha probado con Atlas ni en un Mac con Intel.

## Para desarrolladores

Cómo compilarla, probarla y publicar una versión: [docs/desarrollo.md](docs/desarrollo.md).

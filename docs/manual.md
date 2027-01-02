# Manual de Ferroquery

El detalle de cada función y sus límites. Para una vista rápida, el [README](../README.md).

## Instalar y actualizar

1. Descarga [Ferroquery.dmg](https://github.com/jmartinez3421/ferroquery/releases/latest/download/Ferroquery.dmg), ábrelo y arrastra Ferroquery a Aplicaciones. Después expulsa el disco «Ferroquery».
2. Ábrela. macOS avisará de que no puede comprobar quién la ha hecho, porque no lleva la firma de una cuenta de desarrollador de Apple. Cierra el aviso.
3. Abre Ajustes del Sistema > Privacidad y seguridad, baja hasta Seguridad y pulsa «Abrir igualmente».

- **Avisa de las versiones nuevas** al pie de la ventana. Las busca al abrirse y una vez al día, y también con Ferroquery > Buscar actualizaciones…
- **«Actualizar»** descarga la versión nueva y comprueba que es auténtica y que funciona en tu Mac. Se instala con «Reiniciar ahora» o al salir. Si hay una transacción abierta o cambios sin aplicar, pregunta antes de reiniciar. Las conexiones, las contraseñas y los favoritos se conservan.
- **Desde la 0.1.0**, que aún no se actualizaba sola, ciérrala, repite los pasos de arriba y acepta reemplazarla. Sirve también si una actualización falla.
- Solo se actualiza si está en Aplicaciones o en otra carpeta que puedas cambiar, no desde el disco del instalador.
- Para buscar versiones solo se conecta a GitHub, sin enviar nada sobre ti ni tus conexiones.
- macOS puede pedir la contraseña del Mac la primera vez que una versión nueva lee cada contraseña guardada en el llavero. Con «Permitir siempre» no vuelve a pedirla hasta la siguiente versión.
- También puede pedir permiso para acceder a la red local si el servidor está en ella.

## Traer lo que hay en DBeaver

«Importar de DBeaver», encima de la lista de conexiones, busca sus datos en este Mac y enseña lo que hay para elegir qué se importa. DBeaver no cambia, y se puede repetir: las conexiones que ya tienes salen sin marcar.

- **Conexiones** de PostgreSQL, MySQL, MariaDB, SQL Server y Redis, con su usuario, el cifrado, el túnel SSH, el color y la marca de producción. Las de otros motores se nombran, pero no se importan.
- **Contraseñas**: las que DBeaver tenía guardadas pasan al llavero de macOS. Las demás se piden al abrir la conexión. Si el proyecto de DBeaver tiene su propia contraseña, no se pueden leer.
- **Scripts**: quedan en «Archivos», dentro de su conexión y con sus carpetas. Los de Redis pasan a terminar en `.redis`. En PostgreSQL, SQL Server y Redis, cada uno se abre en la base de datos en la que se usaba. Los que no son de ninguna conexión importada se guardan en `~/Ferroquery/Scripts de DBeaver`. Si ya hay otro archivo con ese nombre, no se sustituye: el nuevo lleva un número.
- **Lo que hay que revisar** se dice junto a cada conexión: certificados de cliente, proxys y varios saltos de SSH, que Ferroquery no admite, las cuentas de Windows y las instancias con nombre de SQL Server, y los servidores de Redis con Sentinel o Cluster.
- No se importan el historial de consultas, los marcadores, los diagramas ni las carpetas en las que DBeaver agrupa las conexiones.
- Si no encuentra los datos, «Buscar en otra carpeta» admite la carpeta `DBeaverData`, un espacio de trabajo o un proyecto.

## Distinguir las conexiones

Cada conexión lleva el logotipo de su tecnología en el color que elijas al crearla o editarla. Una vez abierta, ese color está en el punto que hay a la izquierda de su nombre. Mientras no elijas ninguno se usa el de la tecnología: azul en PostgreSQL, naranja en MySQL, morado en SQL Server, verde en MongoDB y rojo en Redis.

## Ver todas las bases de datos

- En MySQL, MongoDB y Redis, el árbol siempre enseña todas las bases de datos a las que llega el usuario.
- En PostgreSQL y SQL Server, marca «Mostrar todas las bases de datos del servidor» al crear o editar la conexión. Sin marcar, se ve solo la indicada. En SQL Server, si no indicas ninguna, se ven todas. Las plantillas, como `template1`, no aparecen, ni tampoco las que el usuario no puede abrir.
- Cada pestaña trabaja en una base de datos: se ve, y se cambia, junto a «Modo manual». Al abrir una tabla, la pestaña queda en la suya. Una pestaña nueva se abre en la misma que la activa, y el botón que aparece al pasar por una base de datos del árbol abre una en ella.
- Cambiar de base de datos es otra conexión: se pierden los resultados, las variables y las tablas temporales de la pestaña. Con una transacción abierta o cambios sin aplicar, antes hay que terminarlos.
- Un archivo SQL se ejecuta en la base de datos de la pestaña activa, que se indica antes de empezar.

## Filtrar objetos

El filtro del árbol busca tablas, vistas, funciones y procedimientos en toda la conexión abierta: lee en segundo plano los esquemas o bases de datos que falten. En PostgreSQL y SQL Server, las demás bases de datos solo se buscan si el árbol las enseña. En los internos del motor, como `pg_catalog`, solo busca si los abres.

## Funciones, procedimientos y disparadores

- Las funciones y los procedimientos están en dos carpetas al final de cada esquema, o de cada base de datos en MySQL. Si no hay, la carpeta no aparece.
- Los disparadores están dentro de su tabla o vista, detrás de los índices.
- Doble clic, o el botón «Ver el DDL», abre en una pestaña el código que los crea. En PostgreSQL, el de las funciones de agregado todavía no.

## Editor SQL

- El editor distingue por colores tablas, columnas, alias y funciones, señala los errores y los nombres que no existen, y pone las comillas que necesitan los nombres con mayúsculas en lo que se escribe. Deshacer las quita. Los nombres se comprueban contra los objetos que ya ha leído la conexión.
- `ctrl-espacio` pide sugerencias, también la unión completa detrás de `join`. `cmd-.` ofrece arreglos en el cursor, como cambiar un `*` por sus columnas.
- `cmd-mayús-S` o el botón de la estrella guardan la consulta en los favoritos de esa conexión, con un nombre. Al abrir un favorito se abre una pestaña nueva, sin ejecutarla; si lo cambias, `cmd-mayús-S` propone el mismo nombre para sustituirlo.

## Archivos de cada conexión

«Archivos», encima del árbol, enseña los archivos de consultas de la conexión. Son archivos normales en una carpeta del Mac, así que también se pueden abrir con otro programa o llevar a git.

- Cada conexión usa `~/Ferroquery/<nombre de la conexión>`, que se crea con el primer archivo. El botón «Usar otra carpeta» elige una que ya exista, como la de un proyecto; lo que hubiera en la anterior se queda donde estaba.
- Los dos primeros botones crean un archivo o una carpeta, dentro de la última que hayas abierto. Al pasar el ratón por una fila salen los de renombrar y mover a la papelera.
- Arrastrando una fila se cambia de orden o de carpeta: la raya dice dónde quedará, y una carpeta resaltada, que irá dentro. El orden solo lo recuerda Ferroquery, los archivos no cambian. Sin ordenar, van las carpetas primero y por nombre.
- Un clic abre el archivo en una pestaña, sin ejecutarlo. `cmd-S` lo guarda; en una pestaña que no es de un archivo, pregunta el nombre para crear uno. Un punto en la pestaña indica cambios sin guardar. Al salir de la aplicación no se pierden, y al cerrar la pestaña se pregunta.
- Si otro programa cambia un archivo abierto, se vuelve a leer. Si además tenía cambios sin guardar, se pregunta con cuál quedarse: nunca se sustituye sin avisar.
- Solo se ven los `.sql`, los `.js` y `.mongodb` en MongoDB o los `.redis` en Redis, y las carpetas. Lo que empieza por un punto no se enseña. El editor abre archivos de hasta 10 MB en UTF-8.
- En PostgreSQL y SQL Server, un archivo se vuelve a abrir en la base de datos en la que se usó por última vez.
- Los archivos se guardan tal como los escribes, también con las contraseñas que contengan. Al borrar una conexión, su carpeta se queda en el disco.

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

## SQL Server

- Está probado con SQL Server 2022 y 2025, y debería servir desde el 2016. Se entra con un usuario y una contraseña de SQL Server: las cuentas de Windows y las de Microsoft Entra no se admiten.
- Una instancia con nombre, como `servidor\SQLEXPRESS`, se abre por su puerto: escríbelo en la conexión, porque Ferroquery no lo busca.
- **Cifrado.** Los servidores que no tienen un certificado de una autoridad conocida, que son casi todos los locales, necesitan «Cifrar sin comprobar». Para comprobarlo, indica el archivo del certificado del propio servidor.
- **Lotes.** Una línea con solo `GO` separa un lote del siguiente. `GO 5`, para repetirlo, no se admite. Dentro de un lote, las sentencias separadas por puntos y comas se ejecutan de una en una, salvo desde un `declare`: las variables solo duran lo que su lote, así que lo que sigue va entero.
- Los nombres con espacios o que son palabras reservadas se escriben entre corchetes, y el editor los pone.
- El aviso antes de un `drop` o un `delete` sin `where` también mira las sentencias que van seguidas sin punto y coma. Las tablas temporales no cuentan.
- Al importar filas con su propio número en una columna `identity`, se conserva. Lo que exporta «Exportar SQL» también lo hace.

## MongoDB

- Al crear la conexión se puede pegar en «Servidor» una cadena `mongodb://` o `mongodb+srv://`, como la que da Atlas, y se rellena el resto. Por un túnel SSH solo se llega a un servidor concreto, no a un conjunto de réplicas entero.
- El editor entiende el lenguaje de la consola de MongoDB: `db.coleccion.find({…})`, `aggregate`, las órdenes que escriben, `show collections`, `use` y `db.runCommand({…})`. No ejecuta JavaScript: no hay variables, funciones ni bucles.
- MongoDB no declara los campos de una colección. Los del árbol y los de las sugerencias se deducen de una muestra de documentos, y el porcentaje dice en cuántos aparece cada uno.
- Cada campo de los primeros documentos es una columna. Lo que solo tienen los siguientes va en la última, «(otros campos)». Una celda en blanco es un campo que el documento no tiene; un nulo se ve como `NULL`.
- El inspector enseña los documentos y las listas como un árbol, que se abre y se cierra, o como texto.
- El modo manual necesita un conjunto de réplicas o un clúster: un servidor suelto no tiene transacciones.

### Editar documentos

Se pueden cambiar los documentos de un `find()` sobre una colección, si pide los campos tal como están guardados y el `_id`. Funciona como en [las tablas](#editar-filas), con estas diferencias:

- Lo que escribes se guarda con el tipo que tenía el campo: en un texto, todo es un texto; en un número o una fecha basta con `12` o `2026-01-31`. Para cambiar de tipo un campo que no es un texto, escribe el valor como en la consola: `"doce"` entre comillas, `ObjectId("…")`, `[1, 2]`.
- Una lista o un documento se editan enteros, pero solo se escribe la parte que cambia.
- Los campos sin columna, también los nuevos, se escriben en «(otros campos)», como `{ vip: true }`. Esa columna está siempre, aunque quede vacía.
- «Poner null» deja el campo a nulo y «Quitar campo» lo borra del documento. El `_id` de un documento guardado no se puede cambiar.
- En un conjunto de réplicas o un clúster se aplican todos los cambios o ninguno. Un servidor suelto no tiene transacciones: se aplican de uno en uno y, si alguno falla, los anteriores se quedan. Pasa lo mismo dentro de una transacción que ya tengas abierta. Se avisa antes de aplicar, y después se dice cuántos se hicieron.
- Las vistas y las series temporales no se editan.

### Importar documentos

- El botón de importar de cada colección lee un JSON (una lista de documentos, o uno por línea) o un CSV.
- En un JSON, los tipos que JSON no tiene se escriben como lo hacen `mongoexport` y Compass: `{"$oid": "…"}`, `{"$date": "…"}`. «Exportar JSON» los escribe igual, así que lo exportado se puede volver a importar.
- En un CSV, el tipo de cada columna se averigua por sus valores y se puede cambiar. Los códigos como `08001` se quedan como textos. Una columna `direccion.calle` va dentro del documento `direccion`, y un valor vacío es un campo que el documento no tiene.
- A los documentos sin `_id` se les pone uno. Si algo falla o cancelas, se quitan los que ya se hubieran añadido y se dice qué fila falló. Mientras tanto otros pueden verlos, y si se corta la conexión o cierras la aplicación a medias, se quedan.

## Redis

- Al crear la conexión se puede pegar en «Servidor» una dirección `redis://` o `rediss://`, y se rellena el resto. El usuario es opcional: si solo hay contraseña, se usa `default`.
- El árbol agrupa las claves en carpetas por sus dos puntos: `usuario:1` está en `usuario:`. El icono dice de qué tipo es cada una. Se leen hasta 200.000 claves, sin bloquear el servidor; si hay más, el árbol avisa y conviene buscarlas con `KEYS usuario:*`.
- El editor entiende las órdenes de Redis, una por línea, y sugiere órdenes, claves, campos y opciones. Las líneas que empiezan por `#` son comentarios.
- `KEYS` enseña cada clave con su tipo, los segundos que le quedan, su tamaño y su valor. Por dentro usa `SCAN`, así que no para el servidor.
- `SUBSCRIBE`, `PSUBSCRIBE` y `MONITOR` enseñan lo que va llegando hasta que pulsas el botón de parar. En los servidores anteriores a Redis 6.2, parar `MONITOR` cierra la conexión de la pestaña.
- Cada pestaña trabaja en una base de datos, que se cambia junto a «Modo manual»; por eso `SELECT` no se admite. El modo manual no está: para agrupar órdenes se escriben `MULTI` y `EXEC`.
- Con Redis Sentinel, marca «Buscar el servidor principal con Redis Sentinel», pon en «Servidor» los Sentinel separados por comas (`uno, dos:26380`; sin puerto, el 26379) y escribe el nombre del grupo. También se puede pegar una dirección `redis-sentinel://uno,dos/0#grupo`.
  - Cada conexión pregunta cuál es el principal. Si cambia, las pestañas abiertas pierden la conexión y al volver a conectar van al nuevo.
  - Si los Sentinel piden contraseña, tiene que ser la misma que la de Redis. El cifrado elegido vale para los dos.
  - El principal tiene que ser accesible desde tu equipo, o desde el túnel SSH, en la dirección que dan los Sentinel.
- En Redis Cluster solo se llega a las claves del servidor indicado.

### Editar claves

Se pueden cambiar en la tabla las filas de `KEYS` y el contenido de una clave, como el de `HGETALL usuario:1`. Funciona como en [las tablas](#editar-filas), con estas diferencias:

- En `KEYS` se cambian el nombre, la caducidad y el valor, y se añaden claves nuevas escribiendo su tipo.
- Cada cambio se escribe como `IF HGET usuario:1 nombre = "Ana" THEN HSET usuario:1 nombre "Eva"`. Esa forma es de Ferroquery: comprueba que el valor sigue siendo el que viste y lo cambia en una sola transacción. También la puedes usar en el editor.
- Los cambios se aplican de uno en uno: si alguno falla, los anteriores se quedan. Después se dice cuántos se hicieron.

### Importar claves

- El botón de importar de una base de datos lee lo que se exporta de `KEYS`, en JSON o CSV, con los tipos y las caducidades. El de una clave añade a lo que ya contiene.
- Una clave que ya existe no se cambia: la importación se para y dice en qué fila. Lo que se haya añadido antes se queda.

## Aspecto

- El botón de la luna o el sol, arriba a la derecha en todas las pantallas, pasa del modo claro al oscuro. El de la paleta tiene los siete temas, y «Automático» sigue al sistema.
- Cada cosa tiene el mismo color en el árbol que en el editor: las tablas, las vistas y las claves.

## Datos guardados

La carpeta y el llavero conservan el nombre anterior de la aplicación, DBViewer, para no perder lo que ya estaba guardado.

- Las conexiones están en `~/Library/Application Support/DBViewer/dbviewer.sqlite`, con una copia al lado. No contienen contraseñas.
- Las contraseñas están en el llavero de macOS, con el nombre «DBViewer». Como la aplicación no lleva una firma de Apple, el sistema puede volver a pedir permiso con cada versión.
- El historial de consultas está en el mismo archivo que las conexiones, sin cifrar. Las sentencias que definen contraseñas, como `create role … password`, no se apuntan, pero sí cualquier otro dato que escribas en el SQL. Se puede desactivar al editar la conexión.
- El texto de las pestañas se guarda ahí mientras escribes, con la misma excepción para las contraseñas. Una pestaña cerrada se puede recuperar durante 7 días.
- Los favoritos también están ahí, sin cifrar. Una consulta que define una contraseña no se puede guardar como favorito. Al borrar una conexión se borran los suyos.
- Fuera de macOS las contraseñas no se guardan: hay que desmarcar la casilla y se piden al abrir.
